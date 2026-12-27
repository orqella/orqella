//! A client may explicitly use a single HTTPS mailbox for one gateway run.
//! Never serialize the bearer, follow a redirect or retry a publication.
use super::*;

pub(super) struct Mailbox {
    origin: String,
    token: String,
    client: reqwest::Client,
}

// Only fixed local diagnostics can cross the CLI boundary.
#[derive(Debug, Clone, Copy)]
pub(super) struct Failure(&'static str);

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Failure {}

const PUBLICATION: Failure = Failure(
    "Mailbox publication unconfirmed. Check the HTTPS origin, certificate and operator node before a fresh login.",
);
const ANSWER: Failure =
    Failure("Mailbox answer unavailable. Check the operator node and hub discovery settings.");
const INVALID: Failure = Failure("Invalid mailbox answer. Check the pairing, pins and clocks.");

impl Mailbox {
    pub(super) fn load(origin: &str, path: &Path, net: &rtc::Network) -> Result<Self> {
        invite::check_origin(origin)?;
        let token = private_credential(path)?;
        ensure!(
            token.len() == 64
                && token
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "invalid mailbox credential"
        );
        ensure!(
            net.ice_servers.iter().all(|r| r.credential != token),
            "use separate mailbox and relay credentials"
        );
        Ok(Self {
            origin: origin.into(),
            token,
            client: discovery::client(12)?,
        })
    }

    async fn post(&self, offer: bool, body: Vec<u8>) -> Result<reqwest::Response, Failure> {
        let (path, seconds, failure) = if offer {
            ("offer", 12, PUBLICATION)
        } else {
            ("answer", 5, ANSWER)
        };
        let response = self
            .client
            .post(format!("{}/v1/{path}", self.origin))
            .bearer_auth(&self.token)
            .header("content-type", "application/octet-stream")
            .timeout(Duration::from_secs(seconds))
            .body(body)
            .send()
            .await
            .map_err(|_| failure)?;
        match response.status().as_u16() {
            401 => Err(Failure(
                "Mailbox credential rejected. Check the current token for this pair.",
            )),
            403 => Err(Failure(
                "Mailbox access denied. Check the pair and operator pins.",
            )),
            429 => Err(Failure("Mailbox busy. Wait before starting a new login.")),
            204 if !response.headers().contains_key("content-encoding") => Ok(response),
            200 if !offer => Ok(response),
            _ => Err(failure),
        }
    }

    pub(super) async fn exchange(
        &self,
        link: &Link,
        seq: u64,
        offer: signal::Signal,
    ) -> Result<signal::Signal> {
        let record = signal::seal(link, seq, &offer)?;
        self.post(true, record).await?;
        let nonce = Some(offer.nonce);
        let selector = signal::selector(nonce);
        let mut delay = 250;
        loop {
            let response = self.post(false, selector.to_vec()).await?;
            if response.status() == 204 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                delay = (delay * 2).min(1000);
                continue;
            }
            let bytes = discovery::binary(response, 16384)
                .await
                .map_err(|_| INVALID)?;
            let (_, answer) = signal::open(link, &bytes, seq - 1, nonce).map_err(|_| INVALID)?;
            return Ok(answer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        body::Bytes,
        http::{HeaderMap, StatusCode, Uri},
        response::IntoResponse,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn requires_exact_origin_private_token_and_distinct_relay_secret() -> Result<()> {
        let home = tempfile::tempdir()?;
        let path = home.path().join("token");
        let origin = "https://mail.example";
        let net = rtc::Network::load(&Paths::from_root(home.path())?)?;
        let token = "a0".repeat(32);
        util::write_atomic(&path, format!("{token}\n").as_bytes())?;
        assert_eq!(Mailbox::load(origin, &path, &net)?.token, token);
        for bad in [
            "http://mail.example",
            "https://mail.example/",
            "https://user@mail.example",
        ] {
            assert!(Mailbox::load(bad, &path, &net).is_err());
        }
        let relay = PairRelay::from_file("turns:relay.example:443?transport=tcp".into(), &path)?;
        assert!(Mailbox::load(origin, &path, &relay.network(net.port, "client")?).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            let alias = home.path().join("alias");
            symlink(&path, &alias)?;
            assert!(Mailbox::load(origin, &alias, &net).is_err());
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640))?;
            assert!(Mailbox::load(origin, &path, &net).is_err());
        }
        for bad in [
            token.to_uppercase(),
            format!("{token}\n\n"),
            token[..62].into(),
        ] {
            util::write_atomic(&path, bad.as_bytes())?;
            assert!(Mailbox::load(origin, &path, &net).is_err());
        }
        Ok(())
    }

    #[tokio::test]
    async fn publishes_once_and_accepts_only_a_fresh_bounded_answer() -> Result<()> {
        let client = Link::new([1; 32], public([2; 32])?, [3; 32])?;
        let hub = Arc::new(Link::new([2; 32], public([1; 32])?, [3; 32])?);
        let nonce = [4; 32];
        let offer = || signal::Signal {
            nonce,
            expires: now().unwrap() + 60,
            sdp: "offer".into(),
            certificate: None,
        };
        let reply = signal::seal(
            &hub,
            7,
            &signal::Signal {
                certificate: Some("pin".into()),
                sdp: "answer".into(),
                ..offer()
            },
        )?;
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let router = Router::new().fallback(move |uri: Uri, headers: HeaderMap, bytes: Bytes| {
            let i = count.fetch_add(1, Ordering::SeqCst);
            let hub = hub.clone();
            let reply = reply.clone();
            async move {
                assert_eq!(headers["authorization"], "Bearer fixture");
                assert_eq!(headers["content-type"], "application/octet-stream");
                assert!(!headers.contains_key("cookie"));
                if uri == "/v1/offer" {
                    let (_, signal) = signal::open(&hub, &bytes, 6, None).unwrap();
                    assert_eq!(signal.sdp, "offer");
                    return match i {
                        0 => (
                            StatusCode::TEMPORARY_REDIRECT,
                            [("location", "/unexpected")],
                        )
                            .into_response(),
                        1 => (StatusCode::UNAUTHORIZED, "untrusted diagnosis").into_response(),
                        2 | 5 | 7 | 9 => StatusCode::NO_CONTENT.into_response(),
                        _ => panic!("unexpected publication"),
                    };
                }
                assert_eq!(uri, "/v1/answer");
                assert_eq!(&bytes[..], &signal::selector(Some(nonce)));
                match i {
                    3 => StatusCode::NO_CONTENT.into_response(),
                    4 | 6 => reply.into_response(),
                    8 => vec![0u8; 16385].into_response(),
                    10 => ([("content-encoding", "gzip")], reply).into_response(),
                    _ => panic!("unexpected answer request"),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        // Bypass only origin validation for this in-process HTTP test double.
        let mailbox = Mailbox {
            origin: format!("http://{}", listener.local_addr()?),
            token: "fixture".into(),
            client: discovery::client(2)?,
        };
        let task = tokio::spawn(axum::serve(listener, router).into_future());
        for expected in ["publication unconfirmed", "credential rejected"] {
            let err = mailbox.exchange(&client, 7, offer()).await.err().unwrap();
            assert!(err.is::<Failure>() && err.to_string().contains(expected));
            assert!(!err.to_string().contains("untrusted"));
        }
        assert_eq!(mailbox.exchange(&client, 7, offer()).await?.sdp, "answer");
        for seq in 8..=10 {
            let err = mailbox.exchange(&client, seq, offer()).await.err().unwrap();
            assert_eq!(err.to_string(), INVALID.to_string());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 11);
        task.abort();
        Ok(())
    }
}
