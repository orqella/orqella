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

#[derive(Clone, Copy)]
pub enum MailboxCheck<'a> {
    Invitation,
    Hub,
    Client,
    Browser(&'a str),
}

/// Operator diagnostics use the same TLS and redirect policy as login. No
/// identity, bearer, invitation state or local daemon is needed.
pub async fn check_mailbox(origin: &str, check: MailboxCheck<'_>) -> Result<&'static str> {
    check_listeners(origin, check, None).await
}

pub async fn check_listeners(
    origin: &str,
    check: MailboxCheck<'_>,
    relay: Option<&str>,
) -> Result<&'static str> {
    invite::check_origin(origin)?;
    if let MailboxCheck::Browser(web) = check {
        invite::check_origin(web)?;
        ensure!(web != origin, "Use a separate origin for the pairing site.");
    }
    let relay = relay.map(PairRelay::endpoint).transpose()?;
    let client = discovery::client(5)?;
    let result = check_listener(&client, origin, check).await?;
    if let Some(endpoint) = relay {
        PairRelay::check_listener(endpoint).await?;
    }
    Ok(result)
}

async fn diagnostic(request: reqwest::RequestBuilder) -> Result<reqwest::Response> {
    let response = request.send().await.map_err(|e| {
        if e.is_timeout() {
            Failure("Mailbox check timed out. Check reachability and proxy timeouts.")
        } else if e.is_connect() {
            Failure("Mailbox connection failed. Check DNS, port, certificate and TLS 1.3 with X25519MLKEM768.")
        } else {
            Failure("Mailbox check failed. Check the HTTPS listener and proxy.")
        }
    })?;
    match response.status().as_u16() {
        300..=399 => bail!("Mailbox redirected the check. Configure the exact origin and paths."),
        429 => bail!("Mailbox busy. Wait before checking again."),
        500..=599 => bail!("Mailbox service error. Check the proxy and adapter."),
        _ => {}
    }
    let headers = response.headers();
    ensure!(
        !headers.contains_key("set-cookie")
            && !headers.contains_key("content-encoding")
            && headers
                .get_all("cache-control")
                .iter()
                .any(|h| h.to_str().is_ok_and(|s| {
                    s.split(',')
                        .any(|v| v.trim().eq_ignore_ascii_case("no-store"))
                })),
        "Expected no-store with no cookies or compression. Check the mailbox proxy."
    );
    Ok(response)
}

fn single(response: &reqwest::Response, name: &'static str, value: &str) -> bool {
    let mut values = response.headers().get_all(name).iter();
    values.next().is_some_and(|v| v == value) && values.next().is_none()
}

async fn check_listener(
    client: &reqwest::Client,
    origin: &str,
    check: MailboxCheck<'_>,
) -> Result<&'static str> {
    use MailboxCheck::*;
    let path = match check {
        Hub => "hub/challenge",
        Invitation => "pair/read",
        Client | Browser(_) => "answer",
    };
    let mut request = client
        .post(format!("{origin}/v1/{path}"))
        .header("content-type", "application/octet-stream")
        .body(Vec::new());
    if let Browser(site) = check {
        request = request.header("origin", site);
    }
    let response = diagnostic(request).await?;
    if matches!(check, Hub) {
        ensure!(
            discovery::binary(response, 32)
                .await
                .is_ok_and(|data| data.len() == 32),
            "Expected a hub challenge. Check --hub-origin, active pins and challenge forwarding."
        );
        return Ok("HTTPS hub challenge received.");
    }
    ensure!(
        response.status() == 401,
        "Expected a credential requirement at /v1/{path}. Check the mailbox mode and proxy."
    );
    if matches!(check, Invitation) {
        return Ok("HTTPS invitation read requires authorization.");
    }
    let Browser(web) = check else {
        return Ok("HTTPS answer poll requires authorization.");
    };
    ensure!(
        single(&response, "access-control-allow-origin", web)
            && !response
                .headers()
                .contains_key("access-control-allow-credentials"),
        "Expected the pairing site's exact origin on the answer response. Check CORS forwarding."
    );
    for path in ["offer", "answer"] {
        let options = |site: &str| {
            client
                .request(reqwest::Method::OPTIONS, format!("{origin}/v1/{path}"))
                .header("origin", site)
                .header("access-control-request-method", "POST")
                .header(
                    "access-control-request-headers",
                    "authorization,content-type",
                )
        };
        let response = diagnostic(options(web)).await?;
        let headers = response.headers();
        ensure!(
            discovery::empty(&response)
                && single(&response, "access-control-allow-origin", web)
                && single(&response, "access-control-allow-methods", "POST")
                && single(
                    &response,
                    "access-control-allow-headers",
                    "Authorization, Content-Type"
                )
                && !headers.contains_key("access-control-allow-credentials"),
            "Unexpected /v1/{path} preflight. Check WEB_ORIGIN and preserve the adapter's CORS headers."
        );
        let other = if web == "https://other.invalid" {
            "https://different.invalid"
        } else {
            "https://other.invalid"
        };
        for denied_site in ["null", other] {
            let denied = diagnostic(options(denied_site)).await?;
            ensure!(
                denied.status() == 403
                    && !denied.headers().contains_key("access-control-allow-origin"),
                "Expected /v1/{path} to refuse other origins. Check CORS forwarding."
            );
        }
    }
    Ok("HTTPS answer access and both browser preflights checked.")
}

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
            204 if discovery::empty(&response) => Ok(response),
            504 if offer && !response.headers().contains_key("content-encoding") => Ok(response),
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
        let uncertain = self.post(true, record).await?.status() == 504;
        let answer = self.read_answer(link, seq, offer.nonce);
        if uncertain {
            // The record can reach the hub even after the writer stops
            // waiting for its node. Only read the original selector. The
            // caller's negotiation deadline and cancellation still apply.
            timeout(Duration::from_secs(15), answer)
                .await
                .map_err(|_| PUBLICATION)?
        } else {
            answer.await
        }
    }

    async fn read_answer(&self, link: &Link, seq: u64, nonce: [u8; 32]) -> Result<signal::Signal> {
        let nonce = Some(nonce);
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
    async fn operator_check_never_sends_credentials_or_an_offer() -> Result<()> {
        use MailboxCheck::*;
        use axum::http::Method;
        const SITE: &str = "https://pair.example";
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        let app = Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                calls.fetch_add(1, Ordering::SeqCst);
                async move {
                    assert!(body.is_empty());
                    assert!(
                        !headers.contains_key("authorization") && !headers.contains_key("cookie")
                    );
                    let origin = headers.get("origin").and_then(|v| v.to_str().ok());
                    let mut response = match (method, uri.path(), origin) {
                        (Method::POST, "/v1/hub/challenge", None) => vec![1u8; 32].into_response(),
                        (Method::POST, "/v1/pair/read" | "/v1/answer", None) => {
                            StatusCode::UNAUTHORIZED.into_response()
                        }
                        (Method::POST, "/v1/answer", Some(SITE)) => (
                            StatusCode::UNAUTHORIZED,
                            [("access-control-allow-origin", SITE)],
                        )
                            .into_response(),
                        (Method::OPTIONS, "/v1/offer" | "/v1/answer", Some(SITE)) => {
                            assert_eq!(headers["access-control-request-method"], "POST");
                            assert_eq!(
                                headers["access-control-request-headers"],
                                "authorization,content-type"
                            );
                            (
                                StatusCode::NO_CONTENT,
                                [
                                    ("access-control-allow-origin", SITE),
                                    ("access-control-allow-methods", "POST"),
                                    (
                                        "access-control-allow-headers",
                                        "Authorization, Content-Type",
                                    ),
                                ],
                            )
                                .into_response()
                        }
                        (Method::OPTIONS, "/v1/offer" | "/v1/answer", Some(_)) => {
                            StatusCode::FORBIDDEN.into_response()
                        }
                        (Method::POST, "/v1/answer", Some(_)) => (
                            StatusCode::UNAUTHORIZED,
                            [("access-control-allow-origin", "*")],
                            "untrusted operator response",
                        )
                            .into_response(),
                        _ => panic!("unexpected mailbox request"),
                    };
                    response
                        .headers_mut()
                        .insert("cache-control", "no-store".parse().unwrap());
                    response
                }
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let task = tokio::spawn(axum::serve(listener, app).into_future());
        let client = discovery::client(2)?;
        for check in [Client, Invitation, Hub, Browser(SITE)] {
            check_listener(&client, &origin, check).await?;
        }
        assert_eq!(count.load(Ordering::SeqCst), 10);
        let failure = check_listener(&client, &origin, Browser("https://wrong.example"))
            .await
            .unwrap_err();
        assert!(failure.to_string().contains("exact origin"));
        assert!(!failure.to_string().contains("untrusted"));
        assert_eq!(count.load(Ordering::SeqCst), 11);
        task.abort();
        Ok(())
    }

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
    async fn timed_out_publication_only_polls_its_own_authenticated_answer() -> Result<()> {
        let client = Link::new([1; 32], public([2; 32])?, [3; 32])?;
        let hub = Link::new([2; 32], public([1; 32])?, [3; 32])?;
        for (i, mode) in [
            "late", "invalid", "502", "504", "denied", "encoded", "cancel",
        ]
        .into_iter()
        .enumerate()
        {
            let seq = i as u64 + 1;
            let nonce = rand::random();
            let offer = signal::Signal {
                nonce,
                expires: now()? + 60,
                sdp: "offer".into(),
                certificate: None,
            };
            let mut reply = signal::seal(
                &hub,
                seq,
                &signal::Signal {
                    nonce,
                    expires: now()? + 60,
                    sdp: "answer".into(),
                    certificate: Some("pin".into()),
                },
            )?;
            if mode == "invalid" {
                *reply.last_mut().unwrap() ^= 1;
            }
            let calls = Arc::new(AtomicUsize::new(0));
            let count = calls.clone();
            let router = Router::new().fallback(move |uri: Uri, bytes: Bytes| {
                let n = count.fetch_add(1, Ordering::SeqCst);
                let reply = reply.clone();
                async move {
                    if n == 0 {
                        assert_eq!(uri, "/v1/offer");
                        let mut response =
                            (StatusCode::GATEWAY_TIMEOUT, "untrusted").into_response();
                        if mode == "encoded" {
                            response
                                .headers_mut()
                                .insert("content-encoding", "gzip".parse().unwrap());
                        }
                        return response;
                    }
                    assert_eq!(uri, "/v1/answer");
                    assert_eq!(&bytes[..], &signal::selector(Some(nonce)));
                    match mode {
                        "late" if n == 1 => StatusCode::NO_CONTENT.into_response(),
                        "late" | "invalid" => reply.into_response(),
                        "502" => StatusCode::BAD_GATEWAY.into_response(),
                        "504" => StatusCode::GATEWAY_TIMEOUT.into_response(),
                        "denied" => StatusCode::FORBIDDEN.into_response(),
                        "cancel" => std::future::pending().await,
                        _ => panic!("unexpected read"),
                    }
                }
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let mailbox = Mailbox {
                origin: format!("http://{}", listener.local_addr()?),
                token: "fixture".into(),
                client: discovery::client(2)?,
            };
            let task = tokio::spawn(axum::serve(listener, router).into_future());
            let exchange = mailbox.exchange(&client, seq, offer);
            if mode == "cancel" {
                assert!(timeout(Duration::from_millis(500), exchange).await.is_err());
            } else if mode == "late" {
                assert_eq!(exchange.await?.sdp, "answer");
            } else {
                let err = exchange.await.err().unwrap();
                assert!(err.is::<Failure>());
                let expected = match mode {
                    "encoded" => PUBLICATION.0,
                    "invalid" => INVALID.0,
                    "denied" => "Mailbox access denied",
                    _ => ANSWER.0,
                };
                assert!(err.to_string().starts_with(expected));
            }
            let expected = match mode {
                "encoded" => 1,
                "late" => 3,
                _ => 2,
            };
            assert_eq!(calls.load(Ordering::SeqCst), expected, "{mode}");
            task.abort();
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
                        2 | 5 | 7 | 9 | 11 => StatusCode::NO_CONTENT.into_response(),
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
                    12 => StatusCode::BAD_GATEWAY.into_response(),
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
        let err = mailbox.exchange(&client, 11, offer()).await.err().unwrap();
        assert_eq!(err.to_string(), ANSWER.to_string());
        assert_eq!(calls.load(Ordering::SeqCst), 13);
        task.abort();
        Ok(())
    }
}
