//! Shared invitation protocol. Only the administrator CLI reads an owner
//! file. Never return its contents to the dashboard or pass secrets in URLs.
use super::*;
use aws_lc_rs::{aead, kem};
use std::{
    io::IsTerminal,
    process::{Command, Stdio},
};

const DEVICE: usize = 1952;
const REQUEST: usize = DEVICE + 1184;

// Avoid leaving the QR in ordinary terminal scrollback. This still needs
// a private, unrecorded terminal and a trusted local encoder.
struct Screen;

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = std::io::stdout().write_all(b"\x1b[?1049l");
        let _ = std::io::stdout().flush();
    }
}

pub struct Invitation {
    client: reqwest::Client,
    pub(super) origin: String,
    pub(super) https_discovery: bool,
    pub(super) pair_relay: Option<PairRelay>,
    owner: String,
    pub(super) expires: u64,
    secret: [u8; 32],
    phone: String,
    request: Vec<u8>,
}

fn gcm(key: &[u8]) -> Result<aead::LessSafeKey> {
    Ok(aead::LessSafeKey::new(aead::UnboundKey::new(
        &aead::AES_256_GCM,
        key,
    )?))
}

fn seal(key: &[u8], aad: &[u8], mut data: Vec<u8>) -> Result<Vec<u8>> {
    let iv = rand::random::<[u8; 12]>();
    gcm(key)?.seal_in_place_append_tag(
        aead::Nonce::assume_unique_for_key(iv),
        aead::Aad::from(aad),
        &mut data,
    )?;
    Ok([iv.as_slice(), &data].concat())
}

pub(super) fn check_origin(origin: &str) -> Result<()> {
    let url = reqwest::Url::parse(origin)?;
    ensure!(
        origin.len() <= 280
            && url.scheme() == "https"
            && origin == url.origin().ascii_serialization()
            && url.port() != Some(0)
            && url.domain().is_some_and(|host| host.len() <= 253
                && host.split('.').all(|s| (1..=63).contains(&s.len())
                    && !s.starts_with('-')
                    && !s.ends_with('-')
                    && s.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))),
        "expected canonical HTTPS mailbox DNS origin without a path"
    );
    Ok(())
}

impl Invitation {
    async fn post(&self, path: &str, body: Vec<u8>) -> Result<Option<Vec<u8>>> {
        ensure!(now()? < self.expires, "invitation expired");
        let response = self
            .client
            .post(format!("{}/v1/pair/{path}", self.origin))
            .bearer_auth(&self.owner)
            .header("content-type", "application/octet-stream")
            .body(body)
            .send()
            .await?;
        if discovery::empty(&response) {
            return Ok(None);
        }
        ensure!(path == "read", "mailbox refused invitation operation");
        let bytes = discovery::binary(response, REQUEST + 28).await?;
        ensure!(bytes.len() == REQUEST + 28);
        Ok(Some(bytes))
    }

    pub fn setup(origin: &str, file: &Path) -> Result<Setup> {
        check_origin(origin)?;
        let setup = Setup {
            origin: origin.into(),
            owner: private_credential(file)?,
            https_discovery: false,
            pair_relay: None,
        };
        setup.validate()?;
        Ok(setup)
    }

    pub(super) fn prepare(setup: Setup) -> Result<(Self, String)> {
        setup.validate()?;
        let Setup {
            origin,
            owner,
            https_discovery,
            pair_relay,
        } = setup;
        let secret: [u8; 32] = rand::random();
        let expires = now()? + 300;
        let qr = format!("OQ1 {origin} {expires} {}", hex::encode(secret));
        let invite = Self {
            client: discovery::client(8)?,
            origin,
            https_discovery,
            pair_relay,
            owner,
            expires,
            secret,
            phone: fingerprint(qr.as_bytes()),
            request: vec![],
        };
        Ok((invite, qr))
    }

    pub(super) async fn begin(&self) -> Result<()> {
        self.post("begin", self.phone.as_bytes().to_vec()).await?;
        Ok(())
    }

    pub(super) async fn receive(&mut self) -> Result<Option<String>> {
        ensure!(self.request.is_empty());
        let Some(mut data) = self.post("read", vec![]).await? else {
            return Ok(None);
        };
        let (iv, body) = data.split_at_mut(12);
        self.request = gcm(&self.secret)?
            .open_in_place(
                aead::Nonce::try_assume_unique_for_key(iv)?,
                aead::Aad::from(format!("request:{}", self.phone).as_bytes()),
                body,
            )?
            .to_vec();
        ensure!(self.request.len() == REQUEST && now()? < self.expires);
        kem::EncapsulationKey::new(&kem::ML_KEM_768, &self.request[DEVICE..])?;
        Ok(Some(fingerprint(&self.request)))
    }

    pub async fn scan(setup: Setup, name: &str) -> Result<Self> {
        ensure!(
            !name.trim().is_empty() && name.len() <= 80 && !name.contains(char::is_control),
            "invalid device name"
        );
        ensure!(
            std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
            "use a private interactive terminal"
        );
        let (mut invite, qr) = Self::prepare(setup)?;
        let mut encoder = Command::new("qrencode")
            .args(["-t", "ANSIUTF8", "-l", "M"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("install qrencode locally")?;
        encoder
            .stdin
            .take()
            .context("missing encoder input")?
            .write_all(qr.as_bytes())?;
        let output = encoder.wait_with_output()?;
        ensure!(
            output.status.success() && !output.stdout.is_empty(),
            "could not render QR code"
        );
        invite.begin().await?;
        std::io::stdout().write_all(b"\x1b[?1049h\x1b[2J\x1b[H")?;
        let _screen = Screen;
        println!(
            "Scan in Orqella Mobile → Private network within five minutes. Keep this screen private."
        );
        std::io::stdout().write_all(&output.stdout)?;
        std::io::stdout().flush()?;
        loop {
            let reply = tokio::select! {
                _ = tokio::signal::ctrl_c() => bail!("invitation cancelled"),
                result = invite.receive() => result?,
            };
            if reply.is_some() {
                return Ok(invite);
            }
            tokio::select! {
                _ = tokio::signal::ctrl_c() => bail!("invitation cancelled"),
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
        }
    }

    pub async fn confirm(&self, name: &str) -> Result<serde_json::Value> {
        let remaining = self.expires.saturating_sub(now()?);
        ensure!(remaining > 0, "invitation expired");
        let digest = fingerprint(&self.request);
        println!(
            "Compare the entire request fingerprint with your phone:\n{digest}\nGrant {name:?} full dashboard access? Type APPROVE followed by a space and the last 8 characters from the phone only if they match."
        );
        let (tx, rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            let _ = tx.send(std::io::stdin().read_line(&mut line).map(|_| line));
        });
        let line = tokio::select! {
            _=tokio::signal::ctrl_c()=>bail!("invitation cancelled"),
            _=tokio::time::sleep(Duration::from_secs(remaining))=>bail!("invitation expired"),
            line=rx=>line??,
        };
        Ok(serde_json::to_value(
            self.checked_request(&digest, line.trim())?,
        )?)
    }

    pub(super) fn checked_request(&self, digest: &str, typed: &str) -> Result<Request> {
        ensure!(
            self.request.len() == REQUEST
                && fingerprint(&self.request) == digest
                && typed == format!("APPROVE {}", &digest[56..])
                && now()? < self.expires,
            "cancelled or expired"
        );
        Ok(Request {
            key: hex::encode(&self.request[..DEVICE]),
            expires: self.expires,
        })
    }

    pub async fn publish(self, value: serde_json::Value) -> Result<String> {
        let mut approval: Approval = serde_json::from_value(value)?;
        let device = &self.request[..DEVICE];
        ensure!(fingerprint(device) == approval.device);
        approval.expires = self.expires.min(approval.expires);
        let hub = hex::decode(&approval.key)?;
        ensure!(hub.len() == DEVICE && hub != device);
        let data = serde_json::to_vec(&approval)?;
        let token = hex::encode(rand::random::<[u8; 32]>());
        let (ct, shared) =
            kem::EncapsulationKey::new(&kem::ML_KEM_768, &self.request[DEVICE..])?.encapsulate()?;
        let aad = format!("approval:{}:{}", self.phone, fingerprint(&self.request));
        let inner = seal(
            shared.as_ref(),
            aad.as_bytes(),
            [token.as_bytes(), &data].concat(),
        )?;
        let encrypted = seal(&self.secret, aad.as_bytes(), [ct.as_ref(), &inner].concat())?;
        self.post(
            "finish",
            [token.as_bytes(), device, &hub, &encrypted].concat(),
        )
        .await?;
        Ok(fingerprint(&data))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Setup {
    pub(super) origin: String,
    owner: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub https_discovery: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pair_relay: Option<PairRelay>,
}

impl Setup {
    /// Optional CLI preflight. Validate both protected inputs before any
    /// network activity. Never send either secret or consume the invitation.
    pub async fn check_listeners(&self) -> Result<()> {
        self.validate()?;
        mailbox::check_listeners(
            &self.origin,
            MailboxCheck::Invitation,
            self.pair_relay.as_ref().map(|r| r.url.as_str()),
        )
        .await?;
        Ok(())
    }

    pub(super) fn validate(&self) -> Result<()> {
        check_origin(&self.origin)?;
        if let Some(relay) = &self.pair_relay {
            relay.validate()?;
            ensure!(relay.password != self.owner, "use separate credentials");
        }
        ensure!(
            self.owner.len() == 64
                && self
                    .owner
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "invalid setup credential"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejects_encoded_acknowledgements_and_ambiguous_invitation_records() -> Result<()> {
        use axum::{Router, http::StatusCode, response::IntoResponse};
        let router = Router::new()
            .route(
                "/v1/pair/begin",
                axum::routing::post(|| async {
                    (StatusCode::NO_CONTENT, [("content-encoding", "gzip")])
                }),
            )
            .route(
                "/v1/pair/read",
                axum::routing::post(|| async {
                    let mut response = vec![1u8; REQUEST + 28].into_response();
                    response
                        .headers_mut()
                        .append("content-type", "text/plain".parse().unwrap());
                    response
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let (mut invitation, _) = Invitation::prepare(Setup {
            origin: "https://mail.example".into(),
            owner: "a".repeat(64),
            https_discovery: false,
            pair_relay: None,
        })?;
        invitation.origin = format!("http://{}", listener.local_addr()?);
        let task = tokio::spawn(axum::serve(listener, router).into_future());
        assert!(invitation.begin().await.is_err());
        assert!(invitation.post("read", vec![]).await.is_err());
        task.abort();
        Ok(())
    }

    #[test]
    fn preflight_rejects_reused_setup_password_before_contact() {
        let setup = Setup {
            origin: "https://mail.invalid".into(),
            owner: "a".repeat(64),
            https_discovery: true,
            pair_relay: Some(PairRelay {
                url: "turns:relay.invalid:5349?transport=tcp".into(),
                password: "a".repeat(64),
            }),
        };
        assert_eq!(
            setup.validate().unwrap_err().to_string(),
            "use separate credentials"
        );
    }

    #[test]
    fn only_exact_mailbox_origins() {
        assert!(check_origin("https://mail.example:9444").is_ok());
        for s in [
            "http://mail.example",
            "https://MAIL.example",
            "https://mail.example/",
            "https://mail.example:443",
            "https://mail.example:0",
            "https://user@mail.example",
            "https://mail.example?x",
            "https://127.0.0.1",
            "https://mail..example",
        ] {
            assert!(check_origin(s).is_err());
        }
    }
}
