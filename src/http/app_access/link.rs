//! Home Screen link v2. A Serve origin carries framed responses, never a
//! navigable third-party application. Mobile and the system VPN are distinct
//! authenticated nodes. Only a native caller with a confirmed grant can enroll.
use super::*;
use crate::config::ProxyConfig;
use crate::tailnet::TailnetIdentity;
use aws_lc_rs::signature;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;

mod dispatch;
mod jar;
mod login;
#[cfg(test)]
mod tests;

const ROOT: &str = "/__orqella_link/";
const RELAY: &str = "x-orqella-relay";
const META: &str = "x-orqella-link";
const WINDOW: u64 = 60;

pub(super) struct DeviceProof {
    login: String,
    device: String,
    until: Instant,
}

pub(crate) struct Link {
    owner: [u8; 32],
    relay: [u8; 32],
    login: String,
    native: String,
    device: String,
    grant: String,
    binding: String,
    key: String,
    generation: uuid::Uuid,
    live: tokio::sync::watch::Sender<()>,
    assets: String,
    jar: jar::Jar,
    used: HashMap<uuid::Uuid, u64>,
}

#[derive(Clone)]
enum TargetKind {
    Module(Arc<pages::Page>),
    App(ProxyConfig, jar::Jar),
}

struct Route {
    target: TargetKind,
    lease: AccessLease,
    assets: String,
}

pub(super) fn app_binding(state: &AppState, app: &ProxyConfig) -> String {
    hex::encode(fingerprint(&format!(
        "{}\0{}",
        state.config().machine_id,
        json!(app)
    )))
}

pub(super) fn available(state: &AppState) -> bool {
    let c = state.config();
    c.tailnet.enabled && c.tailnet.browser_control && c.server.dashboard && !c.server.allow_remote
}

pub(super) fn advertise(state: &AppState, h: &HeaderMap, res: &mut Response, binding: &str) {
    if available(state) && request_is_https(h) && h.contains_key("tailscale-user-login") {
        res.headers_mut()
            .insert(META, binding.parse().expect("hex"));
    }
}

fn device(id: &TailnetIdentity) -> String {
    hex::encode(fingerprint(&format!(
        "{}\0{}",
        id.login_name.to_ascii_lowercase(),
        id.node_id
    )))
}

impl Link {
    fn principal(&self, state: &AppState, access: &Access) -> Option<[u8; 32]> {
        let grant = access.cookies.get(&self.grant)?;
        state.session_principal(state.session_grant(grant.authority.session()?)?.id())
    }

    pub(super) fn grant(&self) -> &str {
        &self.grant
    }

    fn resolve(&self, state: &AppState, access: &Access) -> Option<Route> {
        let (mut lease, target) = if let Some(page) = access.pages.live.get(&self.grant) {
            let (binding, lease) = page.link_target(state)?;
            if self.binding != binding {
                return None;
            }
            (lease, TargetKind::Module(page.clone()))
        } else {
            let g = access.cookies.get(&self.grant)?;
            let cfg = state.config();
            let app = cfg.proxy(&g.target.mount)?;
            if !g.confirmed
                || g.machine != cfg.machine_id
                || g.target.node != "local"
                || g.binding.as_ref() != Some(&self.binding)
                || app.host.as_deref() != Some(&g.target.host)
                || app_binding(state, app) != self.binding
            {
                return None;
            }
            (
                g.owner(state, &g.target)?,
                TargetKind::App(app.clone(), self.jar.clone()),
            )
        };
        let AccessLease::Session {
            id,
            home,
            pair: None,
            ..
        } = &mut lease
        else {
            return None;
        };
        *id = self.generation;
        *home = Some(self.live.subscribe());
        Some(Route {
            target,
            lease,
            assets: self.assets.clone(),
        })
    }

    fn permits(&self, id: &TailnetIdentity, headers: &HeaderMap) -> bool {
        self.login.eq_ignore_ascii_case(&id.login_name)
            && match headers.get(RELAY) {
                Some(v) => {
                    self.native == id.node_id
                        && v.to_str()
                            .is_ok_and(|s| constant_time_eq(&fingerprint(s), &self.relay))
                }
                None => self.device == device(id),
            }
    }
}

fn is_hex(s: &str, size: usize) -> bool {
    s.len() == size && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn icon(s: &str) -> bool {
    s.strip_prefix("http://oq-")
        .and_then(|s| s.strip_suffix(".localhost:39747"))
        .is_some_and(|s| is_hex(s, 32))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    origin: String,
    owner: String,
    #[serde(default)]
    key: String,
    #[serde(default)]
    binding: String,
    #[serde(default)]
    device: String,
    #[serde(default)]
    proof: String,
    #[serde(default)]
    relay: String,
    #[serde(default)]
    cookies: Vec<String>,
    #[serde(default)]
    replace: bool,
}

fn manage(
    state: &Arc<AppState>,
    id: &TailnetIdentity,
    req: Request<Body>,
    op: &str,
    record: Registration,
) -> Option<Response> {
    let Registration {
        origin,
        owner,
        key,
        binding,
        device,
        proof,
        relay,
        cookies,
        replace,
    } = record;
    if !icon(&origin) || !is_hex(&owner, 64) {
        return None;
    }
    let owner = fingerprint(&owner);
    let mut access = state.app_access.lock().expect("app grants");
    if let Some(old) = access.links.get(&origin)
        && (!constant_time_eq(&old.owner, &owner)
            || !old.login.eq_ignore_ascii_case(&id.login_name))
    {
        return None;
    }
    if op == "stop" {
        access.links.remove(&origin);
        login::forget(state, &origin, &owner, &id.login_name)?;
        return Some(StatusCode::NO_CONTENT.into_response());
    }
    if !is_hex(&key, 64)
        || !is_hex(&binding, 64)
        || !is_hex(&relay, 64)
        || (!device.is_empty() && !is_hex(&device, 64))
    {
        return None;
    }
    let grant = cookie_value(req.headers(), COOKIE)?.to_string();
    if !device.is_empty() {
        let verified = access.devices.remove(&proof)?;
        if !verified.login.eq_ignore_ascii_case(&id.login_name)
            || verified.until <= Instant::now()
            || verified.device != device
        {
            return None;
        }
    } else if !proof.is_empty() {
        return None;
    }
    let mut link = Link {
        owner,
        relay: fingerprint(&relay),
        login: id.login_name.clone(),
        native: id.node_id.clone(),
        device,
        grant,
        binding,
        key,
        generation: uuid::Uuid::new_v4(),
        live: tokio::sync::watch::channel(()).0,
        assets: random(),
        jar: jar::Jar::default(),
        used: HashMap::new(),
    };
    let route = link.resolve(state, &access)?;
    let editor =
        matches!(&route.target, TargetKind::App(app, _) if crate::setup::is_opencode_surface(app));
    if let Some(old) = access.links.get(&origin) {
        if old.binding != link.binding
            || !replace
                && (old.key != link.key
                    || !old.device.is_empty()
                        && !link.device.is_empty()
                        && old.device != link.device)
        {
            return None;
        }
        if !replace && let Some(previous) = old.resolve(state, &access) {
            if link.device.is_empty() && old.native == link.native {
                link.device = old.device.clone();
            }
            // A peer can restart without changing its route or continuity
            // digest. Keep document and stream leases only for the same
            // live module instance, never across such a restart.
            let same_target = match (&previous.target, &route.target) {
                (TargetKind::Module(a), TargetKind::Module(b)) => a.same_instance(b),
                (TargetKind::App(..), TargetKind::App(..)) => true,
                _ => false,
            };
            // A native reconnect may have unlocked a second dashboard session.
            // Leave the existing editor (including its streams, rotated login
            // and original expiry/revocation) on its still-valid parent.
            let same_editor = editor
                && old.native == link.native
                && old
                    .principal(state, &access)
                    .is_some_and(|p| Some(p) == link.principal(state, &access));
            if let (
                AccessLease::Session { live: before, .. },
                AccessLease::Session { live: after, .. },
            ) = (&previous.lease, &route.lease)
                && same_target
                && (before.same_channel(after) || same_editor)
            {
                let old = access.links.get_mut(&origin)?;
                old.native = link.native;
                old.relay = link.relay;
                old.device = link.device;
                return Some(
                    Json(json!({"assets":old.assets,"direct":!old.device.is_empty()}))
                        .into_response(),
                );
            }
        }
    }
    if access.links.len() >= 512 && !access.links.contains_key(&origin) {
        return None;
    }
    let mut response = json!({"assets":link.assets,"direct":!link.device.is_empty()});
    if replace && matches!(route.target, TargetKind::App(..)) {
        link.jar.seed(&cookies)?;
    }
    if editor {
        let resume = req
            .headers()
            .get("x-orqella-login")
            .is_some_and(|v| v == "opencode-v1");
        if replace {
            login::forget(state, &origin, &owner, &id.login_name)?;
        }
        if resume && let Some(pair) = login::session(&cookies) {
            let principal = link.principal(state, &access)?;
            if login::reviewed(state, &origin, &link, principal, pair, replace) {
                if !replace {
                    link.jar.seed(std::slice::from_ref(pair))?;
                }
                response["resume_login"] = json!(true);
            }
        }
    }
    let generation = link.generation;
    access.links.insert(origin.clone(), link);
    let weak = Arc::downgrade(state);
    tokio::spawn(async move {
        route.lease.revoked().await;
        if let Some(state) = weak.upgrade() {
            let mut access = state.app_access.lock().expect("app grants");
            if access
                .links
                .get(&origin)
                .is_some_and(|l| l.generation == generation)
            {
                access.links.remove(&origin);
            }
        }
    });
    Some(Json(response).into_response())
}

pub(in crate::http) fn reserved(path: &str) -> bool {
    path.starts_with(ROOT) || dispatch::resource(path).is_some()
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Operation {
    relay: bool,
    generation: uuid::Uuid,
    id: uuid::Uuid,
    time: u64,
    method: String,
    path: String,
    headers: HashMap<String, String>,
    hash: String,
    protocols: Vec<String>,
}

fn verify(
    link: &mut Link,
    origin: &str,
    raw: &str,
    method: &Method,
    hash: &str,
    relay: bool,
) -> Option<Operation> {
    let (encoded, proof) = raw.split_once('.')?;
    let (key, sig) = proof.split_once('.')?;
    if key.len() != 2603 || sig.len() != 4412 {
        return None;
    }
    let public = B64.decode(key).ok()?;
    if hex::encode(Sha256::digest(&public)) != link.key {
        return None;
    }
    let signed = format!("orqella-link-v2\n{origin}\n{encoded}");
    signature::UnparsedPublicKey::new(&signature::ML_DSA_65, public)
        .verify(signed.as_bytes(), &B64.decode(sig).ok()?)
        .ok()?;
    let op: Operation = serde_json::from_slice(&B64.decode(encoded).ok()?).ok()?;
    let clock = now();
    if op.generation != link.generation
        || op.time.abs_diff(clock) > WINDOW
        || (method == Method::GET) != (op.method == "WS")
        || op.hash != hash
        || op.relay != relay
    {
        return None;
    }
    link.used.retain(|_, expiry| *expiry >= clock);
    if link.used.len() >= 8192 || link.used.contains_key(&op.id) {
        return None;
    }
    link.used.insert(op.id, op.time + WINDOW);
    Some(op)
}

pub(in crate::http) async fn serve(
    state: Arc<AppState>,
    req: Request<Body>,
    router: Router,
) -> Response {
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .filter(|s| icon(s))
        .map(str::to_owned);
    let mut res = run(state, req, router)
        .await
        .unwrap_or_else(|| StatusCode::FORBIDDEN.into_response());
    let h = res.headers_mut();
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Some(origin) = origin {
        h.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            origin.parse().expect("icon"),
        );
        h.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static(META),
        );
    }
    res
}

async fn run(state: Arc<AppState>, mut req: Request<Body>, router: Router) -> Option<Response> {
    let h = req.headers();
    let authority = h.get(header::HOST)?.to_str().ok()?;
    if !available(&state)
        || !state.tailnet_origin_allowed(&format!("https://{authority}"))
        || req.uri().authority().is_some()
        || h.contains_key("service-worker")
        || h.contains_key("x-orqella-page-host")
        || h.get("sec-fetch-dest")
            .is_some_and(|v| v == "serviceworker")
    {
        return None;
    }
    let path = req.uri().path().to_owned();
    let op = path.strip_prefix(ROOT).unwrap_or("");
    if !op.is_empty() && req.uri().query().is_some() {
        return None;
    }
    let origin = h
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    if req.method() == Method::OPTIONS && op == "send" && icon(&origin) {
        return Some(
            (
                StatusCode::NO_CONTENT,
                [
                    (header::ACCESS_CONTROL_ALLOW_HEADERS, META),
                    (header::ACCESS_CONTROL_ALLOW_METHODS, "POST"),
                    (header::ACCESS_CONTROL_MAX_AGE, "600"),
                ],
            )
                .into_response(),
        );
    }
    let id = home::source(&state, h).await?;
    state.refresh_shell_sessions();
    if matches!(op, "register" | "device" | "stop") {
        if req.method() != Method::POST
            || h.contains_key(header::ORIGIN)
            || h.contains_key("sec-fetch-site")
            || h.contains_key(header::UPGRADE)
            || h.get(META)? != "native-v1"
        {
            return None;
        }
        if op == "device" {
            let mut access = state.app_access.lock().expect("app grants");
            let now = Instant::now();
            access.devices.retain(|_, d| d.until > now);
            if access.devices.len() >= 512 {
                return None;
            }
            let proof = random();
            let device = device(&id);
            access.devices.insert(
                proof.clone(),
                DeviceProof {
                    login: id.login_name,
                    device: device.clone(),
                    until: now + TTL,
                },
            );
            return Some(Json(json!({"device":device,"proof":proof})).into_response());
        }
        let body = axum::body::to_bytes(std::mem::take(req.body_mut()), 32768)
            .await
            .ok()?;
        return manage(&state, &id, req, op, serde_json::from_slice(&body).ok()?);
    }
    if let Some((asset, inner)) = dispatch::resource(&path) {
        let route = {
            let a = state.app_access.lock().expect("app grants");
            a.links
                .values()
                .find(|l| l.assets == asset && l.permits(&id, h))?
                .resolve(&state, &a)?
        };
        return dispatch::resource_response(req, router, route, inner).await;
    }
    if !icon(&origin) {
        return None;
    }
    let socket = op == "socket" && req.method() == Method::GET && h.contains_key(header::UPGRADE);
    if !socket && (req.method() != Method::POST || h.contains_key(header::UPGRADE)) {
        return None;
    }
    {
        let a = state.app_access.lock().expect("app grants");
        let link = a.links.get(&origin)?;
        if op == "probe"
            && link.device.is_empty()
            && !h.contains_key(RELAY)
            && link.login.eq_ignore_ascii_case(&id.login_name)
        {
            link.resolve(&state, &a)?;
            return Some(StatusCode::CONFLICT.into_response());
        }
        if !link.permits(&id, h) {
            return None;
        }
        if op == "probe" {
            link.resolve(&state, &a)?;
            return Some(
                Json(json!({"generation":link.generation,"time":now(),"binding":link.binding}))
                    .into_response(),
            );
        }
    }
    let raw = if socket {
        h.get(header::SEC_WEBSOCKET_PROTOCOL)?
            .to_str()
            .ok()?
            .split(',')
            .next()?
            .strip_prefix("oq.")?
    } else if op == "send" {
        h.get(META)?.to_str().ok()?
    } else {
        return None;
    };
    if raw.len() > 24 * 1024 {
        return None;
    }
    let raw = raw.to_owned();
    let body = axum::body::to_bytes(std::mem::take(req.body_mut()), MAX_REQUEST_BYTES)
        .await
        .ok()?;
    let hash = B64.encode(Sha256::digest(&body));
    let (route, operation) = {
        let mut a = state.app_access.lock().expect("app grants");
        let l = a.links.get_mut(&origin)?;
        if !l.permits(&id, req.headers()) {
            return None;
        }
        let operation = verify(
            l,
            &origin,
            &raw,
            req.method(),
            &hash,
            req.headers().contains_key(RELAY),
        )?;
        (a.links.get(&origin)?.resolve(&state, &a)?, operation)
    };
    *req.body_mut() = Body::from(body);
    dispatch::send(state, router, req, route, operation).await
}
