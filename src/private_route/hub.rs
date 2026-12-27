use super::*;
use crate::{
    http::{self, AppState},
    pairing::PairingSource,
};
use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{HeaderMap, Request as HttpRequest, StatusCode},
    response::{IntoResponse, Response},
};
use hyper_util::rt::TokioIo;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    task::JoinSet,
};
use tokio_util::compat::FuturesAsyncReadCompatExt;
use tower::ServiceExt;

#[derive(Deserialize)]
pub(crate) struct Enrollment {
    request: Request,
    name: String,
}

#[derive(Serialize, Deserialize)]
struct Device {
    seed: [u8; 32],
    remote: String,
    secret: [u8; 32],
}

impl Device {
    // Only the hub holds this token. Bind the whole record to the pairing
    // journal so replacing a file never authorizes a different public key.
    fn token(&self) -> Result<String> {
        Ok(fingerprint(&serde_json::to_vec(self)?))
    }
}

pub(crate) async fn approve(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(input): Json<Enrollment>,
) -> Response {
    let admin = headers
        .get("x-orqella-admin-token")
        .map(|v| v.as_bytes())
        .unwrap_or_default();
    if admin.is_empty() || !http::constant_time_eq(admin, state.admin_token.as_bytes()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match enroll(&state, input) {
        Ok(approval) => ([("cache-control", "no-store")], Json(approval)).into_response(),
        Err(_) => (
            StatusCode::BAD_REQUEST,
            "Approval failed. Check the request, clock, helper, network settings and storage. \
             Use a fresh request for each device.",
        )
            .into_response(),
    }
}

fn enroll(state: &Arc<AppState>, input: Enrollment) -> Result<Approval> {
    let _guard = state.pairing_lock.lock().expect("pairing operation");
    let now = now()?;
    let request = input.request;
    ensure!(request.expires > now && request.expires <= now + 600);
    ensure!(
        !input.name.trim().is_empty()
            && input.name.len() <= 80
            && !input.name.contains(char::is_control)
    );
    let remote = hex::decode(&request.key)?;
    ensure!(remote.len() == signature::ML_DSA_65_SIGNING.public_key_len());
    let id = format!("rtc-{}", &fingerprint(&remote)[..32]);
    ensure!(!state.pairing.list().iter().any(|d| d.machine_id == id));
    let dir = root(&state.paths)?;
    let net = rtc::Network::load(&state.paths)?;
    signal::helper()?;
    let device = Device {
        seed: rand::random(),
        remote: request.key,
        secret: rand::random(),
    };
    let config = state.config();
    ensure!(config.server.dashboard, "dashboard disabled");
    let approval = Approval {
        device: fingerprint(&remote),
        key: hex::encode(public(device.seed)?),
        secret: device.secret,
        expires: now + 600,
        host: config.canonical_host().into(),
        port: config.server.port,
    };
    let source = PairingSource {
        machine_id: id.clone(),
        name: input.name,
        kind: "desktop".into(),
        url: None,
        transport: "webrtc".into(),
    };
    create(&dir.join(format!("{id}.seq")), &0u64)?;
    create(&dir.join(&id), &device)?;
    state
        .pairing
        .register_bound(&source, &device.token()?, "", |_| Ok(()))?;
    listen(state, &id, device, net)?;
    state.audit("private.approve", serde_json::json!({"machine_id":id}));
    Ok(approval)
}

pub(crate) fn resume(state: &Arc<AppState>) {
    for device in state
        .pairing
        .list()
        .into_iter()
        .filter(|d| d.transport == "webrtc" && !d.revoked)
    {
        let id = device.machine_id;
        let start = || -> Result<()> {
            signal::helper()?;
            ensure!(
                id.len() == 36
                    && id
                        .strip_prefix("rtc-")
                        .is_some_and(|v| v.bytes().all(|b| b.is_ascii_hexdigit()))
            );
            let record = read(&root(&state.paths)?.join(&id))?;
            listen(state, &id, record, rtc::Network::load(&state.paths)?)
        };
        if start().is_err() {
            tracing::warn!(
                "private route unavailable; check local device state and network settings"
            );
        }
    }
}

fn listen(state: &Arc<AppState>, id: &str, device: Device, net: rtc::Network) -> Result<()> {
    let lease = state
        .pairing
        .private_lease(&device.token()?)
        .filter(|p| p.private_route && p.machine_id == id)
        .context("pair withdrawn")?;
    let link = Arc::new(Link::new(
        device.seed,
        hex::decode(device.remote)?,
        device.secret,
    )?);
    let path = root(&state.paths)?.join(format!("{id}.seq"));
    let mut floor = read(&path)?;
    let state = state.clone();
    tokio::spawn(async move {
        let mut calls = JoinSet::new();
        let revoked = lease.clone().revoked();
        tokio::pin!(revoked);
        loop {
            tokio::select! {
                biased;
                _=&mut revoked=>break,
                _=calls.join_next(),if !calls.is_empty()=>{},
                (seq,offer)=signal::wait(&link,net.port,floor,None)=>{
                    if advance(&path,seq).is_err(){
                        tracing::warn!("private route suspended: could not save negotiation sequence");
                        break;
                    }
                    floor=seq;
                    // Only one native profile per enrollment. Replacement
                    // terminates old streams; no queued request is carried over.
                    calls.abort_all();
                    let state=state.clone();
                    let lease=lease.clone();
                    let link=link.clone();
                    let net=net.clone();
                    calls.spawn(async move {
                        if serve(state,lease,link,net,seq,offer).await.is_err(){
                            tracing::warn!("private negotiation ended without a usable route");
                        }
                    });
                }
            }
        }
    });
    Ok(())
}

async fn serve(
    state: Arc<AppState>,
    lease: PairLease,
    link: Arc<Link>,
    net: rtc::Network,
    seq: u64,
    offer: signal::Signal,
) -> Result<()> {
    let nonce = offer.nonce;
    let (pc, incoming, tls) = timeout(Duration::from_secs(30), async {
        let pc = rtc::Peer::new(&net).await?;
        let incoming = pc.incoming();
        let (tls, certificate) = rtc::server()?;
        let sdp = pc.local(Some(offer.sdp)).await?;
        ensure!(offer.expires > now()? && lease.valid());
        signal::send(
            &link,
            net.port,
            seq,
            signal::Signal {
                nonce,
                expires: now()? + 60,
                sdp,
                certificate: Some(certificate),
            },
        )
        .await?;
        Ok::<_, anyhow::Error>((pc, incoming, tls))
    })
    .await??;
    tracing::debug!("published private answer");
    let first = timeout(Duration::from_secs(40), incoming)
        .await?
        .context("ICE unavailable")?;
    let mut control = timeout(
        Duration::from_secs(10),
        rtc::accept(first, &tls, &link, nonce),
    )
    .await??;
    ensure!(lease.valid() && state.config().server.dashboard);
    control.write_u128(lease.id.as_u128()).await?;
    match timeout(Duration::from_secs(5), control.read_u8()).await?? {
        1 if lease.valid() => {
            let code = state.pairing.native_for(lease.clone()).code;
            control.write_u16(code.len().try_into()?).await?;
            control.write_all(code.as_bytes()).await?;
        }
        0 if lease.valid() => control.write_u16(0).await?,
        _ => bail!("invalid activation"),
    }
    control.flush().await?;
    let mut mux = rtc::multiplex(control, yamux::Mode::Server);
    let app = http::router(state.clone());
    let mut streams = JoinSet::new();
    loop {
        tokio::select! {
            _=streams.join_next(),if !streams.is_empty()=>{},
            _=tokio::time::sleep(Duration::from_secs(5))=>if pc.ended(){break;},
            next=std::future::poll_fn(|cx|mux.poll_next_inbound(cx))=>{
                let Some(Ok(stream))=next else {break};
                if streams.len()>=64 {continue;}
                let (app,state,lease)=(app.clone(),state.clone(),lease.clone());
                streams.spawn(async move {
                    let io=stream.compat();
                    let handler=hyper::service::service_fn(move |req| {
                        let state=state.clone();
                        let app=app.clone();
                        let lease=lease.clone();
                        async move {
                            let response=AUTHENTICATED.scope(lease.id,dispatch(state,app,lease,req)).await;
                            Ok::<_,std::convert::Infallible>(response)
                        }
                    });
                    let _=hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(io),handler).with_upgrades().await;
                });
            }
        }
    }
    Ok(())
}

async fn dispatch(
    state: Arc<AppState>,
    app: Router,
    lease: PairLease,
    req: HttpRequest<hyper::body::Incoming>,
) -> Response {
    let mut req = req.map(Body::new);
    if !lease.valid()
        || !state.config().server.dashboard
        || req.uri().authority().is_some()
        || req.method() == axum::http::Method::CONNECT
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    for key in [
        "x-orqella-admin-token",
        "x-orqella-bootstrap",
        "x-orqella-peer-token",
        "x-orqella-page-host",
        "x-orqella-home",
        "forwarded",
        "x-forwarded-for",
        "x-forwarded-proto",
        "x-forwarded-host",
    ] {
        req.headers_mut().remove(key);
    }
    if req
        .headers()
        .keys()
        .any(|key| key.as_str().starts_with("tailscale-"))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some((mount, node)) = http::app_route_for_state(&state, req.headers()) {
        let prefix = node.map(|node| format!("/n/{node}")).unwrap_or_default();
        let Ok(uri) = format!("{prefix}/p/{mount}{}", req.uri()).parse() else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        *req.uri_mut() = uri;
    } else {
        let config = state.config();
        let expected = format!("{}:{}", config.canonical_host(), config.server.port);
        let path = req.uri().path();
        if req
            .headers()
            .get("host")
            .is_none_or(|v| v != expected.as_str())
            || path.starts_with("/api/v1/peer/")
            || path.starts_with("/api/v1/private/")
            || matches!(
                path,
                "/api/v1/pairing/claim"
                    | "/api/v1/pairing/native/start"
                    | "/__orqella/tailnet-session"
                    | "/__orqella/local"
                    | "/__orqella/probe"
                    | "/__orqella/bootstrap"
                    | "/mcp"
            )
        {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    app.oneshot(req).await.expect("infallible router")
}
