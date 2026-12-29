//! Explicit, one-shot setup of an empty adapter. Never accept a replacement
//! identity, including after a crash. Only the operator can publish pins.
use super::*;
use std::{io::Write, os::unix::fs::OpenOptionsExt, sync::OnceLock};

const REQUEST: usize = 1952 + 1184 + 28;
const PINS: usize = 2 * 1952 + 64;

struct Setup {
    dir: PathBuf,
    helper: PathBuf,
    port: u16,
    discovery: Option<hub::Config>,
    active: OnceLock<Arc<Bridge>>,
    slots: Semaphore,
    state: Mutex<Exchange>,
}

struct Exchange {
    owner: String,
    phone: String,
    deadline: Option<Instant>,
    next: Instant,
    request: Option<Vec<u8>>,
    approval: Option<Vec<u8>>,
    finished: bool,
}

pub(super) fn valid(bytes: &[u8]) -> bool {
    bytes.len() == 64
        && bytes
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
}

pub(super) fn router(
    dir: &Path,
    helper: PathBuf,
    port: u16,
    discovery: Option<hub::Config>,
) -> io::Result<Router> {
    for file in ["started", "client.pub", "hub.pub", "token"] {
        if dir.join(file).try_exists()? {
            return Err(io::Error::other("invitation directory already used"));
        }
    }
    let setup = Setup {
        dir: dir.into(),
        helper,
        port,
        discovery,
        active: OnceLock::new(),
        slots: Semaphore::new(4),
        state: Mutex::new(Exchange::new(credential(&dir.join("owner"))?)),
    };
    Ok(Router::new()
        .fallback(handle_invite)
        .with_state(Arc::new(setup)))
}

impl Exchange {
    fn new(owner: String) -> Self {
        Self {
            owner,
            phone: String::new(),
            deadline: None,
            request: None,
            approval: None,
            finished: false,
            next: Instant::now(),
        }
    }
}

pub(super) fn write(dir: &Path, name: &str, data: &[u8]) -> io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(dir.join(name))?;
    file.write_all(data)?;
    file.sync_all()?;
    fs::File::open(dir)?.sync_all()
}

async fn handle_invite(State(setup): State<Arc<Setup>>, req: Request) -> Response {
    if (matches!(req.uri().path(), "/v1/offer" | "/v1/answer")
        || req.uri().path().starts_with("/v1/hub/"))
        && let Some(bridge) = setup.active.get()
    {
        return handle(State(bridge.clone()), req).await;
    }
    let mut response = exchange(&setup, req)
        .await
        .unwrap_or_else(IntoResponse::into_response);
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn exchange(setup: &Setup, req: Request) -> Result<Response, Status> {
    let path = req
        .uri()
        .path_and_query()
        .ok_or(Status::NOT_FOUND)?
        .as_str()
        .to_owned();
    let phone = match path.as_str() {
        "/v1/pair/request" | "/v1/pair/receive" => true,
        "/v1/pair/begin" | "/v1/pair/read" | "/v1/pair/finish" => false,
        _ => return Err(Status::NOT_FOUND),
    };
    let h = req.headers();
    if req.method() != Method::POST
        || h.contains_key(ORIGIN)
        || h.contains_key(COOKIE)
        || h.contains_key(CONTENT_ENCODING)
        || !single(h, CONTENT_TYPE).is_some_and(|v| v == "application/octet-stream")
    {
        return Err(Status::BAD_REQUEST);
    }
    let auth = single(h, AUTHORIZATION).ok_or(Status::UNAUTHORIZED)?;
    {
        let mut state = setup.state.lock().unwrap();
        let bearer = if phone { &state.phone } else { &state.owner };
        if bearer.is_empty() || !bool::from(auth.as_bytes().ct_eq(bearer.as_bytes())) {
            return Err(Status::UNAUTHORIZED);
        }
        let now = Instant::now();
        let next = now.max(state.next) + Duration::from_millis(125);
        if next > now + Duration::from_secs(2) {
            return Err(Status::TOO_MANY_REQUESTS);
        }
        state.next = next;
    }
    let _slot = setup
        .slots
        .try_acquire()
        .map_err(|_| Status::TOO_MANY_REQUESTS)?;
    let body = timeout(Duration::from_secs(2), to_bytes(req.into_body(), MAX))
        .await
        .map_err(|_| Status::REQUEST_TIMEOUT)?
        .map_err(|_| Status::PAYLOAD_TOO_LARGE)?;
    let mut state = setup.state.lock().unwrap();
    let now = Instant::now();
    if state.deadline.is_some_and(|end| end <= now) {
        return Err(Status::GONE);
    }
    let empty = Status::NO_CONTENT.into_response();
    match path.as_str() {
        "/v1/pair/begin" if state.deadline.is_none() && valid(&body) => {
            let phone = format!("Bearer {}", String::from_utf8_lossy(&body));
            if phone == state.owner {
                return Err(Status::BAD_REQUEST);
            }
            write(&setup.dir, "started", &[]).map_err(|_| Status::CONFLICT)?;
            state.phone = phone;
            state.deadline = Some(now + Duration::from_secs(300));
        }
        "/v1/pair/request"
            if state.request.is_none() && !state.finished && body.len() == REQUEST =>
        {
            state.request = Some(body.to_vec());
        }
        "/v1/pair/read" if body.is_empty() && !state.finished && state.deadline.is_some() => {
            return Ok(state
                .request
                .clone()
                .map_or(empty, IntoResponse::into_response));
        }
        "/v1/pair/finish"
            if state.request.is_some()
                && !state.finished
                && (PINS + 1088 + 56 + 65..=PINS + 1088 + 56 + 64 + 8192).contains(&body.len()) =>
        {
            state.finished = true;
            let (keys, encrypted) = body.split_at(PINS);
            let (token, keys) = keys.split_at(64);
            let (client, hub) = keys.split_at(1952);
            if !valid(token)
                || client == hub
                || [&state.phone, &state.owner]
                    .iter()
                    .any(|s| &s.as_bytes()[7..] == token)
            {
                return Err(Status::BAD_REQUEST);
            }
            let install = || -> io::Result<Bridge> {
                write(&setup.dir, "client.pub", client)?;
                write(&setup.dir, "hub.pub", hub)?;
                write(&setup.dir, "token", token)?;
                load(
                    &setup.dir,
                    setup.helper.clone(),
                    setup.port,
                    None,
                    setup.discovery.clone(),
                )
            };
            let bridge = install().map_err(|_| Status::INTERNAL_SERVER_ERROR)?;
            setup
                .active
                .set(Arc::new(bridge))
                .map_err(|_| Status::CONFLICT)?;
            state.approval = Some(encrypted.to_vec());
            state.request = None;
            state.owner.clear();
        }
        "/v1/pair/receive" if body.is_empty() => {
            if let Some(data) = state.approval.take() {
                state.phone.clear();
                return Ok(data.into_response());
            }
            if state.finished {
                return Err(Status::GONE);
            }
        }
        _ => return Err(Status::CONFLICT),
    }
    Ok(empty)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::DirBuilderExt;

    fn request(op: &str, role: &str, body: Vec<u8>) -> Request {
        Request::post(format!("/v1/pair/{op}"))
            .header(AUTHORIZATION, format!("Bearer {}", role.repeat(64)))
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(body.into())
            .unwrap()
    }

    fn fixture(dir: PathBuf) -> Setup {
        Setup {
            dir,
            helper: "unused".into(),
            port: 1234,
            discovery: None,
            active: OnceLock::new(),
            slots: Semaphore::new(4),
            state: Mutex::new(Exchange::new(format!("Bearer {}", "a".repeat(64)))),
        }
    }

    #[tokio::test]
    async fn one_request_one_pin_install_and_one_delivery() {
        let dir = env::temp_dir().join(format!("oq-invite-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let state = fixture(dir.clone());
        let begin = || request("begin", "a", vec![b'b'; 64]);
        let send = || request("request", "b", vec![0; REQUEST]);
        let finish = || {
            request(
                "finish",
                "a",
                [vec![b'c'; 64], vec![1; 1952], vec![2; 1952], vec![3; 5500]].concat(),
            )
        };
        assert_eq!(
            exchange(&state, send()).await.unwrap_err(),
            Status::UNAUTHORIZED
        );
        assert_eq!(
            exchange(&state, begin()).await.unwrap().status(),
            Status::NO_CONTENT
        );
        assert_eq!(
            exchange(&state, begin()).await.unwrap_err(),
            Status::CONFLICT
        );
        assert!(router(&dir, "unused".into(), 1234, None).is_err());
        assert!(exchange(&fixture(dir.clone()), begin()).await.is_err());
        assert_eq!(
            exchange(&state, finish()).await.unwrap_err(),
            Status::CONFLICT
        );
        assert!(state.active.get().is_none());
        assert!(
            exchange(&state, request("request", "a", vec![0; REQUEST]))
                .await
                .is_err()
        );
        assert!(
            exchange(&state, request("request", "b", vec![0; REQUEST + 1]))
                .await
                .is_err()
        );
        assert!(exchange(&state, send()).await.is_ok());
        assert!(exchange(&state, send()).await.is_err());
        assert!(
            exchange(&state, request("read", "b", vec![]))
                .await
                .is_err()
        );
        assert_eq!(
            exchange(&state, request("read", "a", vec![]))
                .await
                .unwrap()
                .status(),
            Status::OK
        );
        assert!(
            exchange(&state, request("finish", "b", vec![0; 9000]))
                .await
                .is_err()
        );
        assert!(exchange(&state, finish()).await.is_ok());
        assert!(exchange(&state, finish()).await.is_err());
        assert!(exchange(&state, send()).await.is_err());
        let bridge = state.active.get().unwrap();
        assert_eq!(bridge.client, [1; 1952]);
        assert_eq!(bridge.hub, [2; 1952]);
        assert_eq!(bridge.bearer, format!("Bearer {}", "c".repeat(64)));
        let receive = || request("receive", "b", vec![]);
        assert_eq!(
            exchange(&state, receive()).await.unwrap().status(),
            Status::OK
        );
        assert!(exchange(&state, receive()).await.is_err());
        assert!(load(&dir, "unused".into(), 1234, None, None).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn expires_and_rejects_browser_or_ambiguous_credentials() {
        let setup = fixture(PathBuf::new());
        setup.state.lock().unwrap().deadline = Some(Instant::now());
        let read = || request("read", "a", vec![]);
        assert_eq!(exchange(&setup, read()).await.unwrap_err(), Status::GONE);
        for header in [
            ORIGIN,
            COOKIE,
            CONTENT_ENCODING,
            AUTHORIZATION,
            CONTENT_TYPE,
        ] {
            let mut req = read();
            req.headers_mut()
                .append(header, HeaderValue::from_static("other"));
            assert!(matches!(
                exchange(&setup, req).await,
                Err(Status::BAD_REQUEST | Status::UNAUTHORIZED)
            ));
        }
    }
}
