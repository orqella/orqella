//! One ordered SCTP channel per authenticated tunnel. DTLS is the WebRTC envelope only.
use super::*;
use bytes::Bytes;
use rustls::{ClientConfig, RootCertStore, ServerConfig, pki_types::PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::oneshot;
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};
use tokio_util::compat::{Compat, TokioAsyncReadCompatExt};
use webrtc::{
    api::{APIBuilder, setting_engine::SettingEngine},
    data_channel::RTCDataChannel,
    ice_transport::ice_server::RTCIceServer,
    peer_connection::policy::ice_transport_policy::RTCIceTransportPolicy,
    peer_connection::{
        RTCPeerConnection, configuration::RTCConfiguration,
        peer_connection_state::RTCPeerConnectionState as State,
        sdp::session_description::RTCSessionDescription as Sdp,
    },
};

pub(super) type Secure = TlsStream<DuplexStream>;
const NAME: &str = "route.orqella.invalid";
const LABEL: &str = "orqella/yamux/1";
const AUTH: &[u8] = b"orqella/private-yamux/1\0";

pub(super) fn multiplex(io: Secure, mode: yamux::Mode) -> yamux::Connection<Compat<Secure>> {
    let mut config = yamux::Config::default();
    config
        .set_max_num_streams(64)
        .set_max_connection_receive_window(Some(32 * 1024 * 1024));
    yamux::Connection::new(io.compat(), config, mode)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Network {
    pub port: u16,
    #[serde(default)]
    pub ice_servers: Vec<RTCIceServer>,
    #[serde(default)]
    pub relay_only: bool,
}

fn valid_ice_url(raw: &str) -> bool {
    // The ICE parser supplies defaults and normalizes URLs. Check the original
    // authority as well, before using it for DNS, TLS or the settings response.
    if raw.len() > 512
        || !raw.is_ascii()
        || raw.contains(['/', '#', '\\', '@', '%'])
        || raw.bytes().any(|b| b.is_ascii_control() || b == b' ')
    {
        return false;
    }
    let Some((scheme, rest)) = raw.split_once(':') else {
        return false;
    };
    let (addr, query) = rest
        .split_once('?')
        .map_or((rest, None), |(a, q)| (a, Some(q)));
    if !matches!(
        (scheme, query),
        ("stun", None)
            | ("turn", None | Some("transport=udp" | "transport=tcp"))
            | ("turns", Some("transport=tcp"))
    ) {
        return false;
    }
    let Ok(parsed) = webrtc::ice::url::Url::parse_url(raw) else {
        return false;
    };
    let host = &parsed.host;
    if host.is_empty() || host.len() > 253 || parsed.port == 0 {
        return false;
    }
    let literal = host.parse::<std::net::IpAddr>();
    if literal.is_err() {
        let last = host.rsplit('.').next().unwrap_or_default();
        if last.bytes().all(|b| b.is_ascii_digit())
            || last
                .to_ascii_lowercase()
                .strip_prefix("0x")
                .is_some_and(|v| v.bytes().all(|b| b.is_ascii_hexdigit()))
            || !host.split('.').all(|label| {
                (1..=63).contains(&label.len())
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            return false;
        }
    }
    // Existing UDP configurations may omit the port (3478).
    let name = match addr.strip_suffix(&format!(":{}", parsed.port)) {
        Some(name) => name,
        None if !raw.ends_with("?transport=tcp") => addr,
        None => return false,
    };
    if let Ok(std::net::IpAddr::V6(ip)) = literal {
        // The ICE parser compresses IPv6 and lowercases hex digits.
        return name
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .and_then(|s| s.parse::<std::net::Ipv6Addr>().ok())
            == Some(ip);
    }
    name.eq_ignore_ascii_case(host)
}

/// This secret belongs to the hub alone. Never include it in a phone approval.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairRelay {
    pub(super) url: String,
    pub(super) password: String,
}

impl PairRelay {
    /// Check the operator's endpoint without a role password or TURN allocation.
    /// Only a locally supplied CLI destination may be probed.
    pub(super) async fn check_listener(endpoint: webrtc::ice::url::Url) -> Result<()> {
        let name = endpoint
            .host
            .clone()
            .try_into()
            .context("invalid relay name")?;
        let tls = TlsConnector::from(Arc::new(crate::update::hub_tls()?));
        timeout(Duration::from_secs(5), async {
            let stream = tokio::net::TcpStream::connect((endpoint.host.as_str(), endpoint.port))
                .await
                .map_err(|_| {
                    anyhow::anyhow!("Relay connection failed. Check DNS and the TCP port.")
                })?;
            tls.connect(name, stream).await.map_err(|_| {
                anyhow::anyhow!(
                    "Relay TLS failed. Check the certificate, TLS 1.3 and X25519MLKEM768."
                )
            })?;
            Ok(())
        })
        .await
        .context("Relay check timed out. Check the TCP listener and forwarding.")?
    }

    pub(super) fn endpoint(url: &str) -> Result<webrtc::ice::url::Url> {
        ensure!(
            url.starts_with("turns:") && valid_ice_url(url),
            "use turns:HOST:PORT?transport=tcp"
        );
        Ok(webrtc::ice::url::Url::parse_url(url)?)
    }

    pub fn from_file(url: String, path: &Path) -> Result<Self> {
        let password = super::private_credential(path)?;
        let relay = Self { url, password };
        relay.validate()?;
        Ok(relay)
    }

    pub(super) fn validate(&self) -> Result<()> {
        Self::endpoint(&self.url)?;
        ensure!(
            self.password.len() == 64
                && self
                    .password
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "use the separate password file for this role from oq-relay init"
        );
        Ok(())
    }

    pub(super) fn network(self, port: u16, role: &str) -> Result<Network> {
        self.validate()?;
        Ok(Network {
            port,
            relay_only: true,
            ice_servers: vec![RTCIceServer {
                urls: vec![self.url],
                username: role.into(),
                credential: self.password,
            }],
        })
    }
}

impl Network {
    pub fn load(paths: &Paths) -> Result<Self> {
        let path = paths.config_dir.join("private-network.json");
        let net: Self = if path.try_exists()? {
            read(&path)?
        } else {
            Self {
                port: 7509,
                ice_servers: Vec::new(),
                relay_only: false,
            }
        };
        net.validate()?;
        Ok(net)
    }

    pub fn validate(&self) -> Result<()> {
        let net = self;
        ensure!(
            net.port != 0 && (!net.relay_only || !net.ice_servers.is_empty()),
            "invalid private network settings"
        );
        let mut turn = false;
        for server in &net.ice_servers {
            ensure!(!server.urls.is_empty(), "empty ICE server list");
            for url in &server.urls {
                ensure!(
                    valid_ice_url(url),
                    "invalid STUN or TURN address or transport"
                );
                if !url.starts_with("stun:") {
                    turn = true;
                    ensure!(
                        !server.username.trim().is_empty()
                            && server.username.len() <= 256
                            && !server.credential.is_empty()
                            && server.credential.len() <= 512
                            && !server.username.contains(['\0', '\r', '\n'])
                            && !server.credential.contains(['\0', '\r', '\n']),
                        "invalid TURN credentials"
                    );
                }
            }
        }
        ensure!(
            !net.relay_only || turn,
            "relay-only mode needs a TURN server"
        );
        Ok(())
    }
}

#[derive(Debug)]
pub(super) struct RelayUnavailable;

impl std::fmt::Display for RelayUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "No usable relay. Check the TURN address, transport, certificate and credentials.",
        )
    }
}
impl std::error::Error for RelayUnavailable {}

fn check_candidates(sdp: &str, relay_only: bool) -> Result<()> {
    let mut found = false;
    for line in sdp.lines().filter_map(|l| l.strip_prefix("a=candidate:")) {
        let mut fields = line.split_ascii_whitespace();
        if relay_only && (fields.nth(6) != Some("typ") || fields.next() != Some("relay")) {
            return Err(RelayUnavailable.into());
        }
        found = true;
    }
    if relay_only && !found {
        return Err(RelayUnavailable.into());
    }
    ensure!(found, "no usable ICE candidates");
    Ok(())
}

pub(super) struct Peer {
    pc: Arc<RTCPeerConnection>,
    relay_only: bool,
    incoming_channel: Arc<std::sync::OnceLock<std::sync::Weak<RTCDataChannel>>>,
}
impl Drop for Peer {
    fn drop(&mut self) {
        let pc = self.pc.clone();
        let channel = self.incoming_channel.get().and_then(|dc| dc.upgrade());
        tokio::spawn(async move {
            // The hub can lose its TURN allocation before SCTP sends the
            // reset queued by pc.close(). Stop the channel first. Keep the
            // transport alive briefly for the reset, never the HTTP handlers.
            if let Some(dc) = channel
                && let Ok(Ok(())) = timeout(Duration::from_millis(250), dc.close()).await
            {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            let _ = pc.close().await;
        });
    }
}

impl Peer {
    pub async fn new(net: &Network) -> Result<Self> {
        let mut settings = SettingEngine::default();
        settings.detach_data_channels();
        if net
            .ice_servers
            .iter()
            .flat_map(|s| &s.urls)
            .any(|u| u.starts_with("turns:"))
        {
            settings.set_turn_tls_config(Some(Arc::new(crate::update::hub_tls()?)));
        }
        let api = APIBuilder::new().with_setting_engine(settings).build();
        let pc = api
            .new_peer_connection(RTCConfiguration {
                ice_servers: net.ice_servers.clone(),
                ice_transport_policy: if net.relay_only {
                    RTCIceTransportPolicy::Relay
                } else {
                    RTCIceTransportPolicy::All
                },
                ..Default::default()
            })
            .await?;
        Ok(Self {
            pc: Arc::new(pc),
            relay_only: net.relay_only,
            incoming_channel: Default::default(),
        })
    }

    pub fn incoming(&self) -> oneshot::Receiver<DuplexStream> {
        let (tx, rx) = oneshot::channel();
        let tx = std::sync::Mutex::new(Some(tx));
        let accepted = self.incoming_channel.clone();
        self.pc.on_data_channel(Box::new(move |dc| {
            let tx = tx.lock().expect("first channel").take();
            let accepted = accepted.clone();
            Box::pin(async move {
                let Some(tx) = tx.filter(|_| dc.label() == LABEL) else {
                    let _ = dc.close().await;
                    return;
                };
                let _ = accepted.set(Arc::downgrade(&dc));
                let channel = opened(dc);
                tokio::spawn(async move {
                    if let Ok(Ok(io)) = timeout(Duration::from_secs(10), channel).await {
                        let _ = tx.send(io);
                    }
                });
            })
        }));
        rx
    }

    pub async fn local(&self, offer: Option<String>) -> Result<String> {
        let desc = if let Some(offer) = offer {
            self.pc.set_remote_description(Sdp::offer(offer)?).await?;
            self.pc.create_answer(None).await?
        } else {
            self.pc.create_offer(None).await?
        };
        let mut ready = self.pc.gathering_complete_promise().await;
        self.pc.set_local_description(desc).await?;
        ready.recv().await;
        let sdp = self
            .pc
            .local_description()
            .await
            .context("no local description")?
            .sdp;
        check_candidates(&sdp, self.relay_only)?;
        Ok(sdp)
    }

    pub async fn answer(&self, sdp: String) -> Result<()> {
        self.pc.set_remote_description(Sdp::answer(sdp)?).await?;
        Ok(())
    }

    pub async fn open(&self) -> Result<oneshot::Receiver<DuplexStream>> {
        Ok(opened(self.pc.create_data_channel(LABEL, None).await?))
    }

    pub fn ended(&self) -> bool {
        matches!(self.pc.connection_state(), State::Closed | State::Failed)
    }
    pub async fn route(&self) -> &'static str {
        use webrtc::ice_transport::ice_candidate_type::RTCIceCandidateType::Relay;
        match self
            .pc
            .sctp()
            .transport()
            .ice_transport()
            .get_selected_candidate_pair()
            .await
        {
            Some(p) if p.local.typ == Relay || p.remote.typ == Relay => "TURN",
            Some(_) => "direct",
            None => "unknown",
        }
    }
}

// Bound both the message size and the send queue. Dropping the bridge wakes
// the TLS owner, which drops Peer. Only Peer closes the SCTP channel: detach()
// gives us a shared reference and a second concurrent reset races teardown.
fn opened(dc: Arc<RTCDataChannel>) -> oneshot::Receiver<DuplexStream> {
    let (tx, rx) = oneshot::channel();
    let weak = Arc::downgrade(&dc);
    dc.on_open(Box::new(move || {
        Box::pin(async move {
            let Some(dc) = weak.upgrade() else { return };
            let Ok(channel) = dc.detach().await else {
                return;
            };
            let (io, mut bridge) = tokio::io::duplex(64 * 1024);
            if tx.send(io).is_err() {
                return;
            }
            tokio::spawn(async move {
                let (mut read, mut write) = tokio::io::split(&mut bridge);
                let incoming = async {
                    let mut buf = vec![0; 16384];
                    while let Ok(n) = channel.read(&mut buf).await {
                        if n == 0 || write.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                };
                let outgoing = async {
                    let mut buf = vec![0; 16384];
                    while let Ok(n) = read.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        while channel.buffered_amount() > 256 * 1024 {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                        if channel
                            .write(&Bytes::copy_from_slice(&buf[..n]))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                };
                tokio::select! { _=incoming=>{}, _=outgoing=>{} }
            });
        })
    }));
    rx
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(crate::tls_provider())
}

pub(super) fn server() -> Result<(TlsAcceptor, String)> {
    let generated = rcgen::generate_simple_self_signed(vec![NAME.to_owned()])?;
    let cert = generated.cert.der().clone();
    let key = PrivatePkcs8KeyDer::from(generated.signing_key.serialize_der());
    let config = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], key.into())?;
    Ok((TlsAcceptor::from(Arc::new(config)), hex::encode(cert)))
}

pub(super) fn client(cert: String) -> Result<TlsConnector> {
    let mut roots = RootCertStore::empty();
    roots.add(hex::decode(cert)?.into())?;
    let config = ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(config)))
}

pub(super) async fn connect(
    io: DuplexStream,
    tls: &TlsConnector,
    link: &Link,
    nonce: [u8; 32],
) -> Result<Secure> {
    let mut stream = Secure::Client(tls.connect(NAME.try_into()?, io).await?);
    authenticate(&mut stream, link, nonce, 0).await?;
    Ok(stream)
}

pub(super) async fn accept(
    io: DuplexStream,
    tls: &TlsAcceptor,
    link: &Link,
    nonce: [u8; 32],
) -> Result<Secure> {
    let mut stream = Secure::Server(tls.accept(io).await?);
    authenticate(&mut stream, link, nonce, 1).await?;
    Ok(stream)
}

async fn authenticate(io: &mut Secure, link: &Link, nonce: [u8; 32], role: u8) -> Result<()> {
    let binding = match &*io {
        Secure::Client(s) => s
            .get_ref()
            .1
            .export_keying_material([0; 32], AUTH, Some(&nonce))?,
        Secure::Server(s) => s
            .get_ref()
            .1
            .export_keying_material([0; 32], AUTH, Some(&nonce))?,
    };
    let message = |side: u8| [AUTH, &[side], &binding].concat();
    io.write_all(&link.sign(&message(role))?).await?;
    io.flush().await?;
    let mut sig = vec![0; SIG];
    io.read_exact(&mut sig).await?;
    link.verify(&message(1 - role), &sig)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_default_servers_and_no_silent_relay_downgrade() -> Result<()> {
        let home = tempfile::tempdir()?;
        let paths = Paths::from_root(home.path())?;
        let default = Network::load(&paths)?;
        assert_eq!(default.port, 7509);
        assert!(default.ice_servers.is_empty() && !default.relay_only);
        std::fs::create_dir_all(&paths.config_dir)?;
        let file = paths.config_dir.join("private-network.json");
        for (url, valid) in [
            ("stun:relay.invalid:3478", false),
            ("turns:relay.invalid:5349", false),
            ("turn:relay.invalid:3478?transport=tcp", true),
            ("turns:relay.invalid:5349?transport=tcp", true),
            ("turns:relay.invalid:5349?transport=udp", false),
            ("turn:relay.invalid?transport=tcp", false),
            (
                "turns:relay.invalid:5349?transport=tcp&transport=udp",
                false,
            ),
            ("turn:relay.invalid:3478?transport=tcp#fragment", false),
            ("turn:relay.invalid:3478/path?transport=tcp", false),
            ("turn:relay.invalid:3478?transport=%74cp", false),
            ("turn:relay.invalid:03478?transport=tcp", false),
            ("turn:127.1:3478?transport=tcp", false),
            ("turn:0x7f000001:3478?transport=tcp", false),
            ("turn:[::1]:3478?transport=tcp", true),
            (
                "turn:[2001:0DB8:0000:0000:0000:0000:0000:0001]:3478?transport=tcp",
                true,
            ),
            ("turn:[2001:0DB8::1]", true),
            ("turn:[::1]:03478", false),
            ("turn:[::1]:", false),
            ("turn:ReLaY.Example:3478", true),
            ("turn:bad..example:3478", false),
            ("turn:127.0.0.1:3478?transport=tcp", true),
            ("turn:relay.invalid", true),
            ("turn:user@relay.invalid:3478", false),
            ("turn://relay.invalid:3478", false),
            ("turn:relay.invalid:0", false),
            ("turn:relay.invalid:3478?transport=udp", true),
        ] {
            std::fs::write(
                &file,
                serde_json::to_vec(&serde_json::json!({
                    "port":7509,"relay_only":true,
                    "ice_servers":[{"urls":[url],"username":"fixture","credential":"fixture"}]
                }))?,
            )?;
            assert_eq!(Network::load(&paths).is_ok(), valid, "{url}");
        }
        Ok(())
    }
    #[test]
    fn relay_only_checks_every_outgoing_candidate_before_publication() {
        let relay = "a=candidate:1 1 udp 1 192.0.2.1 1234 typ relay raddr 0.0.0.0 rport 0\r\n";
        let host = "a=candidate:2 1 udp 1 192.0.2.2 5678 typ host\r\n";
        assert!(check_candidates(relay, true).is_ok());
        assert!(check_candidates(host, false).is_ok());
        for sdp in ["", "a=candidate:malformed", host, &format!("{relay}{host}")] {
            let err = check_candidates(sdp, true).unwrap_err();
            assert!(err.is::<RelayUnavailable>());
            assert!(!err.is::<super::super::selection::Unreachable>());
        }
    }
    #[tokio::test]
    async fn both_peers_must_prove_identity_on_the_same_connection() -> Result<()> {
        let a = Link::new([1; 32], public([2; 32])?, [3; 32])?;
        let b = Link::new([2; 32], public([1; 32])?, [3; 32])?;
        for same in [true, false] {
            let (tls, cert) = server()?;
            let connector = client(cert)?;
            let (one, two) = tokio::io::duplex(65536);
            let (client, hub) = tokio::join!(
                connect(one, &connector, &a, [1; 32]),
                accept(two, &tls, &b, [if same { 1 } else { 2 }; 32])
            );
            assert_eq!((client.is_ok(), hub.is_ok()), (same, same));
        }
        Ok(())
    }
}
