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
                let relay = url.starts_with("turn:");
                ensure!(
                    (relay || url.starts_with("stun:"))
                        && webrtc::ice::url::Url::parse_url(url)
                            .is_ok_and(|u| !u.host.is_empty() && u.port != 0)
                        && !url.contains(['/', '#', '\\'])
                        && !url.contains('@')
                        && !url.contains(char::is_whitespace)
                        && url
                            .split_once('?')
                            .is_none_or(|(_, q)| q == "transport=udp"),
                    "expected STUN or TURN over UDP without embedded credentials"
                );
                if relay {
                    turn = true;
                    ensure!(
                        !server.username.is_empty() && !server.credential.is_empty(),
                        "missing TURN credentials"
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

pub(super) struct Peer(pub Arc<RTCPeerConnection>);
impl Drop for Peer {
    fn drop(&mut self) {
        let pc = self.0.clone();
        tokio::spawn(async move {
            let _ = pc.close().await;
        });
    }
}

impl Peer {
    pub async fn new(net: &Network) -> Result<Self> {
        let mut settings = SettingEngine::default();
        settings.detach_data_channels();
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
        Ok(Self(Arc::new(pc)))
    }

    pub fn incoming(&self) -> oneshot::Receiver<DuplexStream> {
        let (tx, rx) = oneshot::channel();
        let tx = std::sync::Mutex::new(Some(tx));
        self.0.on_data_channel(Box::new(move |dc| {
            let tx = tx.lock().expect("first channel").take();
            Box::pin(async move {
                let Some(tx) = tx.filter(|_| dc.label() == LABEL) else {
                    let _ = dc.close().await;
                    return;
                };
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
            self.0.set_remote_description(Sdp::offer(offer)?).await?;
            self.0.create_answer(None).await?
        } else {
            self.0.create_offer(None).await?
        };
        let mut ready = self.0.gathering_complete_promise().await;
        self.0.set_local_description(desc).await?;
        ready.recv().await;
        let sdp = self
            .0
            .local_description()
            .await
            .context("no local description")?
            .sdp;
        ensure!(sdp.contains("a=candidate:"), "no usable ICE candidates");
        Ok(sdp)
    }

    pub async fn answer(&self, sdp: String) -> Result<()> {
        self.0.set_remote_description(Sdp::answer(sdp)?).await?;
        Ok(())
    }

    pub async fn open(&self) -> Result<oneshot::Receiver<DuplexStream>> {
        Ok(opened(self.0.create_data_channel(LABEL, None).await?))
    }

    pub fn ended(&self) -> bool {
        matches!(self.0.connection_state(), State::Closed | State::Failed)
    }
    pub async fn route(&self) -> &'static str {
        use webrtc::ice_transport::ice_candidate_type::RTCIceCandidateType::Relay;
        match self
            .0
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
            ("turn:relay.invalid:3478?transport=tcp", false),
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
            assert_eq!(Network::load(&paths).is_ok(), valid);
        }
        Ok(())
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
