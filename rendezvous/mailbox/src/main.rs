//! Single-pair adapter, optionally serving the responding hub. See WIRE.md.
mod hub;
mod invite;
mod lifecycle;
use aws_lc_rs::signature::{ML_DSA_65, UnparsedPublicKey};
use axum::{
    Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode as Status, Uri, header::*},
    response::{IntoResponse, Response},
};
use std::{
    env, fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    process::Command,
    sync::Semaphore,
    time::timeout,
};

const DOMAIN: &[u8] = b"orqella/register/2\0";
const HEAD: usize = DOMAIN.len() + 8 + 32;
const SIG: usize = 3309;
const MAX: usize = 16384;
const ZERO: [u8; 32] = [0; 32];
type Public = [u8; 1952];

struct Bridge {
    helper: PathBuf,
    port: u16,
    client: Public,
    hub: Public,
    bearer: String,
    origin: Option<HeaderValue>,
    slots: Semaphore,
    budget: Mutex<Instant>,
    discovery: Option<hub::Discovery>,
}

fn private_file(path: &Path, directory: bool) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    let correct_type = if directory {
        meta.is_dir()
    } else {
        meta.is_file()
    };
    if correct_type && meta.permissions().mode() & 0o077 == 0 {
        Ok(())
    } else {
        Err(io::Error::other("expected private directory or token file"))
    }
}

fn parse_origin(value: &str) -> Option<HeaderValue> {
    let uri: Uri = value.parse().ok()?;
    let authority = uri.authority()?.as_str();
    if value != format!("https://{authority}") || authority.contains('@') || uri.host()?.is_empty()
    {
        return None;
    }
    HeaderValue::from_str(value).ok()
}

fn credential(path: &Path) -> io::Result<String> {
    private_file(path, false)?;
    if !matches!(fs::symlink_metadata(path)?.len(), 64 | 65) {
        return Err(io::Error::other("invalid credential length"));
    }
    let text = fs::read_to_string(path)?;
    let token = text.strip_suffix('\n').unwrap_or(&text);
    if !invite::valid(token.as_bytes()) {
        return Err(io::Error::other("invalid credential file"));
    }
    Ok(format!("Bearer {token}"))
}

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args: Vec<_> = env::args().collect();
    if args.len() == 3 {
        let dir = Path::new(&args[2]);
        match args[1].as_str() {
            "init" => {
                lifecycle::init(dir)?;
                println!(
                    "Created private invitation directory. Transfer owner to the hub privately."
                );
                return Ok(());
            }
            "retire" => {
                lifecycle::retire(dir).await?;
                println!("Mailbox retired. Revoke the device on the hub separately.");
                return Ok(());
            }
            _ => {}
        }
    }
    let discovery = hub::options(&mut args)?;
    if !(4..=5).contains(&args.len()) {
        return Err(
            "usage: oq-mailbox init PAIR_DIR | retire PAIR_DIR | LISTEN_PORT NODE_PORT PAIR_DIR [WEB_ORIGIN|--invite] [--hub-origin HTTPS_ORIGIN [--offer-reader NODE_PORT]]".into(),
        );
    }
    let listen: u16 = args[1].parse()?;
    let port: u16 = args[2].parse()?;
    let dir = Path::new(&args[3]);
    let helper = env::current_exe()?.with_file_name("orqella-freenet");
    if port == 0 || port == listen || !helper.is_file() {
        return Err("invalid node port or missing companion".into());
    }
    let reader = discovery.as_ref().and_then(|config| config.reader);
    if reader == Some(port) || reader == Some(listen) {
        return Err("offer reader requires a distinct loopback node port".into());
    }
    let lease = lifecycle::Lease::acquire(dir)?;
    let app = if args.get(4).is_some_and(|s| s == "--invite") {
        invite::router(dir, helper, port, discovery)?
    } else {
        let origin = args
            .get(4)
            .map(|s| parse_origin(s).ok_or("invalid HTTPS origin"))
            .transpose()?;
        Router::new()
            .fallback(handle)
            .with_state(Arc::new(load(dir, helper, port, origin, discovery)?))
    };
    let listener = TcpListener::bind(("127.0.0.1", listen)).await?;
    let local = listener.local_addr()?;
    if local.port() == port || reader == Some(local.port()) {
        return Err("node and listener ports conflict".into());
    }
    println!("listening {local}");
    tokio::select! {
        result = async { axum::serve(listener, app).await } => result?,
        () = lease.until_retired() => eprintln!("Mailbox retired or directory unavailable; stopping."),
    }
    Ok(())
}

fn load(
    dir: &Path,
    helper: PathBuf,
    port: u16,
    origin: Option<HeaderValue>,
    discovery: Option<hub::Config>,
) -> io::Result<Bridge> {
    let bearer = credential(&dir.join("token"))?;
    let key = |name| -> io::Result<Public> {
        let path = dir.join(name);
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_file() || meta.len() != 1952 {
            return Err(io::Error::other("invalid public key file"));
        }
        fs::read(path)?
            .try_into()
            .map_err(|_| io::Error::other("invalid public key"))
    };
    let client = key("client.pub")?;
    let hub = key("hub.pub")?;
    if client == hub {
        return Err(io::Error::other("expected distinct public keys"));
    }
    Ok(Bridge {
        helper,
        port,
        client,
        hub,
        bearer,
        origin,
        slots: Semaphore::new(2),
        budget: Mutex::new(Instant::now()),
        discovery: discovery.map(hub::Discovery::new),
    })
}

fn single(headers: &HeaderMap, name: HeaderName) -> Option<&HeaderValue> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?;
    values.next().is_none().then_some(first)
}

async fn handle(State(bridge): State<Arc<Bridge>>, request: Request) -> Response {
    if request.uri().path().starts_with("/v1/hub/") {
        let mut response = hub::dispatch(&bridge, request)
            .await
            .unwrap_or_else(IntoResponse::into_response);
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return response;
    }
    let headers = request.headers();
    let browser = headers.contains_key(ORIGIN);
    let allowed =
        browser && bridge.origin.is_some() && single(headers, ORIGIN) == bridge.origin.as_ref();
    let mut response = if browser && !allowed {
        Status::FORBIDDEN.into_response()
    } else {
        dispatch(&bridge, request, allowed)
            .await
            .unwrap_or_else(IntoResponse::into_response)
    };
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(VARY, HeaderValue::from_static("Origin"));
    if let Some(origin) = bridge.origin.as_ref().filter(|_| allowed) {
        headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
        headers.insert(
            ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("POST"),
        );
        headers.insert(
            ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("Authorization, Content-Type"),
        );
    }
    response
}

async fn dispatch(bridge: &Bridge, request: Request, browser: bool) -> Result<Response, Status> {
    let offer = match request.uri().path_and_query().map(|p| p.as_str()) {
        Some("/v1/offer") => true,
        Some("/v1/answer") => false,
        _ => return Err(Status::NOT_FOUND),
    };
    let headers = request.headers();
    if headers.contains_key(COOKIE) {
        return Err(Status::BAD_REQUEST);
    }
    if browser
        && request.method() == Method::OPTIONS
        && single(headers, ACCESS_CONTROL_REQUEST_METHOD).is_some_and(|m| m == "POST")
    {
        return Ok(Status::NO_CONTENT.into_response());
    }
    if request.method() != Method::POST {
        return Err(Status::METHOD_NOT_ALLOWED);
    }
    let auth = single(headers, AUTHORIZATION).ok_or(Status::UNAUTHORIZED)?;
    if !bool::from(auth.as_bytes().ct_eq(bridge.bearer.as_bytes())) {
        return Err(Status::UNAUTHORIZED);
    }
    if headers.contains_key(CONTENT_ENCODING)
        || !single(headers, CONTENT_TYPE).is_some_and(|v| v == "application/octet-stream")
    {
        return Err(Status::UNSUPPORTED_MEDIA_TYPE);
    }
    let _slot = bridge
        .slots
        .try_acquire()
        .map_err(|_| Status::TOO_MANY_REQUESTS)?;
    // At most 12 immediately, replenished at four requests per second.
    {
        let mut next = bridge.budget.lock().unwrap();
        let now = Instant::now();
        let reserved = now.max(*next) + Duration::from_millis(250);
        if reserved > now + Duration::from_secs(3) {
            return Err(Status::TOO_MANY_REQUESTS);
        }
        *next = reserved;
    }
    let body = timeout(
        Duration::from_secs(2),
        to_bytes(request.into_body(), if offer { MAX } else { 32 }),
    )
    .await
    .map_err(|_| Status::REQUEST_TIMEOUT)?
    .map_err(|_| Status::PAYLOAD_TOO_LARGE)?;
    let operation = if offer {
        verify(&bridge.client, &ZERO, &body)?;
        Operation::PublishOffer(&body)
    } else {
        if body.len() != 32 || body[..] == ZERO {
            return Err(Status::BAD_REQUEST);
        }
        Operation::Answer(&body)
    };
    let op = mailbox(bridge, operation);
    // A client's five-second answer deadline includes DNS, fresh TLS and
    // both network legs. Leave room for those even on a slow mobile link.
    // Only a read can report an elapsed poll as an empty miss.
    let wait = if offer {
        Duration::from_secs(9)
    } else {
        Duration::from_millis(1500)
    };
    match timeout(wait, op).await {
        Err(_) if offer => Err(Status::GATEWAY_TIMEOUT),
        Ok(Ok(None)) if offer => {
            if let Some(hub) = &bridge.discovery {
                hub.confirmed_offer(sequence(&body));
            }
            Ok(Status::NO_CONTENT.into_response())
        }
        Err(_) | Ok(Ok(None)) => Ok(Status::NO_CONTENT.into_response()),
        Ok(Err(_)) => Err(Status::BAD_GATEWAY),
        Ok(Ok(Some(record))) => Ok(record.into_response()),
    }
}

fn verify(key: &Public, selector: &[u8], record: &[u8]) -> Result<(), Status> {
    if !(HEAD + 28 + SIG..=MAX).contains(&record.len())
        || !record.starts_with(DOMAIN)
        || record[DOMAIN.len()..HEAD - 32] == [0; 8]
        || &record[HEAD - 32..HEAD] != selector
    {
        return Err(Status::BAD_REQUEST);
    }
    let (message, sig) = record.split_at(record.len() - SIG);
    UnparsedPublicKey::new(&ML_DSA_65, key)
        .verify(message, sig)
        .map_err(|_| Status::FORBIDDEN)
}

enum Operation<'a> {
    PublishOffer(&'a [u8]),
    PublishAnswer(&'a [u8], &'a [u8]),
    Answer(&'a [u8]),
    Offer { port: u16, floor: u64 },
}

async fn mailbox(bridge: &Bridge, operation: Operation<'_>) -> io::Result<Option<Vec<u8>>> {
    // Only a zero-selector GET can use a different node. No plaintext,
    // bearer, challenge or proof is passed to either helper.
    let (port, key, selector, state, after): (_, _, &[u8], &[u8], _) = match operation {
        Operation::PublishOffer(record) => (bridge.port, &bridge.client, &ZERO, record, None),
        Operation::PublishAnswer(selector, record) => {
            (bridge.port, &bridge.hub, selector, record, None)
        }
        Operation::Answer(selector) => (bridge.port, &bridge.hub, selector, &[], None),
        Operation::Offer { port, floor } => (port, &bridge.client, &ZERO, &[], Some(floor)),
    };
    let mut child = Command::new(&bridge.helper)
        .env_clear()
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    input.write_all(b"OQR2").await?;
    input.write_u16(port).await?;
    input.write_all(key).await?;
    input.write_all(selector).await?;
    input.write_all(state).await?;
    drop(input);
    let mut out = child.stdout.take().unwrap();
    let mut size = usize::from(out.read_u16().await?);
    let invalid = || io::Error::other("invalid companion output");
    if !state.is_empty() || size == usize::from(u16::MAX) {
        let expected = if state.is_empty() {
            usize::from(u16::MAX)
        } else {
            0
        };
        if size != expected || out.read(&mut [0]).await? != 0 || !child.wait().await?.success() {
            return Err(invalid());
        }
        return Ok(None);
    }
    loop {
        if !(1..=MAX).contains(&size) {
            return Err(invalid());
        }
        let mut record = vec![0; size];
        out.read_exact(&mut record).await?;
        verify(key, selector, &record).map_err(|_| invalid())?;
        if after.is_none_or(|floor| sequence(&record) > floor) {
            let _ = child.kill().await;
            return Ok(Some(record));
        }
        // A hub can keep the subscription open for the next offer.
        size = usize::from(out.read_u16().await?);
    }
}

fn sequence(verified: &[u8]) -> u64 {
    u64::from_be_bytes(verified[DOMAIN.len()..DOMAIN.len() + 8].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::signature::{KeyPair, ML_DSA_65_SIGNING, PqdsaKeyPair};

    #[test]
    fn accepts_only_explicit_https_origins() {
        assert!(parse_origin("https://client.example:9443").is_some());
        for origin in [
            "*",
            "null",
            "http://client.example",
            "https://client.example/",
            "https://client.example?a",
            "https://name@client.example",
        ] {
            assert!(parse_origin(origin).is_none());
        }
    }

    #[test]
    fn deny_ambiguous_headers() {
        let mut headers = HeaderMap::new();
        for name in [ORIGIN, AUTHORIZATION, CONTENT_TYPE] {
            headers.append(name.clone(), HeaderValue::from_static("one"));
            assert!(single(&headers, name.clone()).is_some());
            headers.append(name.clone(), HeaderValue::from_static("two"));
            assert!(single(&headers, name).is_none());
        }
    }

    #[tokio::test]
    async fn client_paths_reject_ambient_cookies_before_authorization() {
        let bridge = Bridge {
            helper: PathBuf::new(),
            port: 7509,
            client: [1; 1952],
            hub: [2; 1952],
            bearer: "Bearer fixture".into(),
            origin: parse_origin("https://client.example"),
            slots: Semaphore::new(2),
            budget: Mutex::new(Instant::now()),
            discovery: None,
        };
        for path in ["/v1/offer", "/v1/answer"] {
            for method in [Method::POST, Method::OPTIONS] {
                let req = axum::http::Request::builder()
                    .uri(path)
                    .method(method)
                    .header(COOKIE, "ambient=1")
                    .header(ACCESS_CONTROL_REQUEST_METHOD, "POST")
                    .body(axum::body::Body::empty())
                    .unwrap();
                assert_eq!(
                    dispatch(&bridge, req, true).await.unwrap_err(),
                    Status::BAD_REQUEST
                );
            }
        }
    }

    #[test]
    fn require_pinned_key_and_positive_sequence_even_at_size_limits() {
        let signer = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &[1; 32]).unwrap();
        let other = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &[2; 32]).unwrap();
        let key = signer.public_key().as_ref().try_into().unwrap();
        let wrong = other.public_key().as_ref().try_into().unwrap();
        for n in [HEAD + 28 + SIG, MAX] {
            let mut record = vec![0; n];
            record[..DOMAIN.len()].copy_from_slice(DOMAIN);
            assert_eq!(verify(key, &ZERO, &record), Err(Status::BAD_REQUEST));
            record[DOMAIN.len() + 7] = 1;
            let (message, sig) = record.split_at_mut(n - SIG);
            signer.sign(message, sig).unwrap();
            assert!(verify(key, &ZERO, &record).is_ok());
            assert_eq!(verify(wrong, &ZERO, &record), Err(Status::FORBIDDEN));
            record.push(0);
            assert!(verify(key, &ZERO, &record).is_err());
        }
    }
}
