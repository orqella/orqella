//! Interactive hub CLI only. No QR secret or mailbox setup authority goes
//! through dashboard JavaScript, argv, URL parameters or the daemon.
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
    origin: String,
    owner: String,
    expires: u64,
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

fn check_origin(origin: &str) -> Result<()> {
    let url = reqwest::Url::parse(origin)?;
    ensure!(
        origin.len() <= 280
            && url.scheme() == "https"
            && origin == url.origin().ascii_serialization()
            && url.port() != Some(0)
            && url
                .domain()
                .is_some_and(|host| host.split('.').all(|s| (1..=63).contains(&s.len())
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
        let mut response = self
            .client
            .post(format!("{}/v1/pair/{path}", self.origin))
            .bearer_auth(&self.owner)
            .header("content-type", "application/octet-stream")
            .body(body)
            .send()
            .await?;
        if response.status() == 204 {
            return Ok(None);
        }
        ensure!(
            path == "read"
                && response.status() == 200
                && response
                    .headers()
                    .get("content-type")
                    .is_some_and(|h| h == "application/octet-stream"),
            "mailbox refused invitation operation"
        );
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(bytes.len() + chunk.len() <= REQUEST + 28);
            bytes.extend(chunk);
        }
        ensure!(bytes.len() == REQUEST + 28);
        Ok(Some(bytes))
    }

    pub async fn scan(origin: &str, file: &Path, name: &str) -> Result<Self> {
        ensure!(
            !name.trim().is_empty() && name.len() <= 80 && !name.contains(char::is_control),
            "invalid device name"
        );
        ensure!(
            std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
            "use a private interactive terminal"
        );
        check_origin(origin)?;
        let input = util::open_read_no_follow(file)?;
        ensure!(input.metadata()?.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                input.metadata()?.permissions().mode() & 0o077 == 0,
                "protect the setup credential file"
            );
        }
        let mut owner = String::new();
        input.take(66).read_to_string(&mut owner)?;
        if owner.ends_with('\n') {
            owner.pop();
        }
        ensure!(
            owner.len() == 64
                && owner
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "invalid setup credential"
        );
        let secret: [u8; 32] = rand::random();
        let expires = now()? + 300;
        let qr = format!("OQ1 {origin} {expires} {}", hex::encode(secret));
        let mut invite = Self {
            client: reqwest::Client::builder()
                .tls_backend_preconfigured(crate::update::hub_tls()?)
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .timeout(Duration::from_secs(8))
                .build()?,
            origin: origin.into(),
            owner,
            expires,
            secret,
            phone: fingerprint(qr.as_bytes()),
            request: vec![],
        };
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
        invite
            .post("begin", invite.phone.as_bytes().to_vec())
            .await?;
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
                result = invite.post("read", vec![]) => result?,
            };
            if let Some(mut data) = reply {
                let (iv, body) = data.split_at_mut(12);
                invite.request = gcm(&secret)?
                    .open_in_place(
                        aead::Nonce::try_assume_unique_for_key(iv)?,
                        aead::Aad::from(format!("request:{}", invite.phone).as_bytes()),
                        body,
                    )?
                    .to_vec();
                ensure!(invite.request.len() == REQUEST);
                kem::EncapsulationKey::new(&kem::ML_KEM_768, &invite.request[DEVICE..])?;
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
        ensure!(
            line.trim() == format!("APPROVE {}", &digest[56..]) && now()? < self.expires,
            "cancelled or expired"
        );
        Ok(serde_json::to_value(Request {
            key: hex::encode(&self.request[..DEVICE]),
            expires: self.expires,
        })?)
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

#[cfg(test)]
mod tests {
    use super::*;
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
