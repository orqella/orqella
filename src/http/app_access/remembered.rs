//! Explicit destination approval and independently authenticated scoped renewal.
//! Trusted connection owners call these endpoints; work documents never get
//! renewal credentials or permission to create another remembered approval.
use super::*;
use crate::approvals::{
    self as durable, ApprovalStore, Owner, Receipt, Resource, Scope, Transport,
};
use crate::modules::store::InstalledModule;

mod resource;
use resource::{Destination, Snapshot};

const REVIEW_TTL: Duration = Duration::from_secs(120);

#[derive(Clone)]
pub(super) struct Review {
    until: Instant,
    session: AccessLease,
    action: uuid::Uuid,
    scope: Scope,
    label: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::http) struct ReviewRequest {
    machine: String,
    destination: Destination,
    device: uuid::Uuid,
    action: uuid::Uuid,
    label: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::http) struct CommitRequest {
    review: uuid::Uuid,
    credential: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::http) struct RenewRequest {
    receipt: Receipt,
    credential: String,
}

fn paused() -> Response {
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "approvals_unavailable",
        "Remembered access is unavailable. Check the hub's approval storage.",
    )
}

fn changed() -> Response {
    api_error(
        StatusCode::CONFLICT,
        "approval_changed",
        "The device, destination or reviewed access changed. Review it again.",
    )
}

fn denied() -> Response {
    api_error(
        StatusCode::FORBIDDEN,
        "approval_unavailable",
        "This approval cannot renew access.",
    )
}

fn local_principal() -> [u8; 32] {
    Sha256::digest(b"local-owner-v1").into()
}

fn local_request(state: &AppState, headers: &HeaderMap) -> bool {
    let config = state.config();
    !config.server.allow_remote
        && config.server.dashboard
        && !request_is_https(headers)
        && !headers.contains_key("tailscale-user-login")
        && !headers.contains_key("tailscale-funnel-request")
        && host_name(headers)
            .is_some_and(|host| is_loopback_host(host) || host == config.canonical_host())
}

async fn transport(state: &AppState, headers: &HeaderMap) -> Option<([u8; 32], Transport)> {
    if local_request(state, headers) {
        return Some((local_principal(), Transport::Local));
    }
    if !link::available(state)
        || !host_name(headers).is_some_and(|host| state.tailnet_host_allowed(host))
    {
        return None;
    }
    let identity = home::source(state, headers).await?;
    Some((
        AppState::serve_principal(&identity.login_name),
        Transport::Tailnet {
            node: identity.node_id,
        },
    ))
}

pub(super) async fn source_matches(
    state: &AppState,
    headers: &HeaderMap,
    owner: &Owner,
    renewal: bool,
) -> bool {
    let Some((principal, transport)) = transport(state, headers).await else {
        return false;
    };
    if principal != owner.principal || transport != owner.transport {
        return false;
    }
    // A local connection owner re-reads proof from the local daemon after a
    // restart. Work pages have only their scoped, host-only cookie.
    if renewal && matches!(transport, Transport::Local) {
        return headers.get("x-orqella-bootstrap").is_some_and(|value| {
            constant_time_eq(value.as_bytes(), state.bootstrap_token.as_bytes())
        });
    }
    true
}

fn session(state: &AppState, headers: &HeaderMap) -> Option<AccessLease> {
    pages::parent(state, headers, &state.config().machine_id).ok()
}

pub(super) async fn app_source_matches(
    state: &AppState,
    headers: &HeaderMap,
    owner: &Owner,
) -> bool {
    if app_route_for_state(state, headers).is_none() {
        return false;
    }
    match &owner.transport {
        Transport::Local => {
            let config = state.config();
            !config.server.allow_remote
                && config.server.dashboard
                && !request_is_https(headers)
                && !headers.contains_key("tailscale-user-login")
                && !headers.contains_key("tailscale-funnel-request")
                && owner.principal == local_principal()
        }
        Transport::Tailnet { node } => {
            if !link::available(state) {
                return false;
            }
            home::source(state, headers).await.is_some_and(|identity| {
                &identity.node_id == node
                    && AppState::serve_principal(&identity.login_name) == owner.principal
            })
        }
        Transport::Pair { .. } => false,
    }
}

async fn module_binding(
    state: &Arc<AppState>,
    machine: &str,
    id: &str,
) -> Option<(InstalledModule, String)> {
    if state.config().machine_id != machine || util::validate_module_id(id).is_err() {
        return None;
    }
    let module = state.modules.get(id)?;
    if !module.state.enabled || module.manifest.entry.is_none() {
        return None;
    }
    let store = state.modules.clone();
    let machine = machine.to_owned();
    tokio::task::spawn_blocking(move || {
        let binding = store.approval_id(&module, &machine)?;
        Some((module, binding))
    })
    .await
    .ok()
    .flatten()
}

fn store(state: &AppState) -> Option<&ApprovalStore> {
    state.approvals.as_ref()
}

pub(in crate::http) async fn identity(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let Some((_, transport)) = transport(&state, &headers).await else {
        return denied();
    };
    if matches!(transport, Transport::Local)
        && !headers.get("x-orqella-bootstrap").is_some_and(|value| {
            constant_time_eq(value.as_bytes(), state.bootstrap_token.as_bytes())
        })
    {
        return denied();
    }
    let Some(installation) = store(&state).and_then(|store| store.installation().ok()) else {
        return paused();
    };
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "machine": state.config().machine_id, "installation": installation })),
    )
        .into_response()
}

pub(in crate::http) async fn review(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<ReviewRequest>,
) -> Response {
    let Some(session) = session(&state, &headers) else {
        return denied();
    };
    if store(&state).is_none() {
        return paused();
    }
    if body.device.is_nil()
        || body.action.is_nil()
        || body.label.len() > 200
        || body.label.chars().any(char::is_control)
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Some((principal, transport)) = transport(&state, &headers).await else {
        return denied();
    };
    if state.session_principal(session.id()) != Some(principal) {
        return denied();
    }
    let Some(snapshot) = Snapshot::load(&state, &body.machine, &body.destination, true).await
    else {
        return changed();
    };
    if !session.valid() || !snapshot.unchanged(&state).await {
        return denied();
    }
    let scope = Scope {
        owner: Owner {
            principal,
            device: body.device,
            transport,
        },
        target: durable::Target {
            machine: body.machine,
            transport: Transport::Local,
        },
        resource: snapshot.resource(),
    };
    let mut access = state.app_access.lock().expect("app grants");
    access
        .reviews
        .retain(|_, review| review.until > Instant::now() && review.session.valid());
    if access.reviews.len() >= 128 {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let id = uuid::Uuid::new_v4();
    let response = json!({
        "review": id, "action": body.action, "device": body.device,
        "machine": scope.target.machine, "destination": body.destination,
        "resource": snapshot.presentation(),
        "expires_in_secs": REVIEW_TTL.as_secs(),
    });
    access.reviews.insert(
        id,
        Review {
            until: Instant::now() + REVIEW_TTL,
            session,
            action: body.action,
            scope,
            label: body.label,
        },
    );
    ([(header::CACHE_CONTROL, "no-store")], Json(response)).into_response()
}

pub(in crate::http) async fn commit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<CommitRequest>,
) -> Response {
    let Some(session) = session(&state, &headers) else {
        return denied();
    };
    let review = state
        .app_access
        .lock()
        .expect("app grants")
        .reviews
        .get(&body.review)
        .cloned();
    let Some(review) = review.filter(|r| {
        r.until > Instant::now() && r.session.id() == session.id() && r.session.valid()
    }) else {
        return changed();
    };
    if !source_matches(&state, &headers, &review.scope.owner, false).await {
        return denied();
    }
    let Some(snapshot) = Snapshot::load(
        &state,
        &review.scope.target.machine,
        &Destination::from(&review.scope.resource),
        false,
    )
    .await
    else {
        return changed();
    };
    if snapshot.resource() != review.scope.resource || !snapshot.unchanged(&state).await {
        return changed();
    }
    let owned = state.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<Receipt> {
        if !review.session.valid() || review.until <= Instant::now() {
            bail!("review expired")
        }
        let store = store(&owned).context("approval storage unavailable")?;
        store.remember(review.action, review.scope, review.label, &body.credential)
    })
    .await;
    match result {
        Ok(Ok(receipt)) => {
            state.audit(
                "approval.remember",
                json!({ "id": receipt.id, "action": receipt.action }),
            );
            (
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({ "receipt": receipt })),
            )
                .into_response()
        }
        _ => paused(),
    }
}

pub(in crate::http) async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let Some(session) = session(&state, &headers) else {
        return denied();
    };
    let Some(principal) = state.session_principal(session.id()) else {
        return denied();
    };
    let Some(store) = store(&state) else {
        return paused();
    };
    match store.list() {
        Ok(records) => ([(header::CACHE_CONTROL, "no-store")], Json(json!({
            "approvals": records.into_iter().filter(|r| r.scope.owner.principal == principal).collect::<Vec<_>>(),
        }))).into_response(),
        Err(_) => paused(),
    }
}

pub(in crate::http) async fn revoke(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(receipt): Json<Receipt>,
) -> Response {
    let Some(session) = session(&state, &headers) else {
        return denied();
    };
    let Some(principal) = state.session_principal(session.id()) else {
        return denied();
    };
    let Some(store) = store(&state) else {
        return paused();
    };
    let record = match store.get(receipt) {
        Ok(Some(record)) => record,
        Ok(None) => return denied(),
        Err(_) => return paused(),
    };
    if record.scope.owner.principal != principal {
        return denied();
    }
    let owned = state.clone();
    let result = tokio::task::spawn_blocking(move || {
        if !session.valid() {
            bail!("session expired")
        }
        store_for_revoke(&owned, receipt)
    })
    .await;
    match result {
        Ok(Ok(true)) => {
            state.audit("approval.revoke", json!({ "id": receipt.id }));
            Json(json!({ "ok": true })).into_response()
        }
        _ => paused(),
    }
}

fn store_for_revoke(state: &AppState, receipt: Receipt) -> Result<bool> {
    store(state)
        .context("approval storage unavailable")?
        .revoke(receipt)
}

pub(in crate::http) async fn renew(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<RenewRequest>,
) -> Response {
    let Some(store) = store(&state) else {
        return paused();
    };
    if body.credential.len() != 43 {
        return denied();
    }
    let record = match store.get(body.receipt) {
        Ok(Some(record)) if record.revoked_at.is_none() => record,
        Ok(_) => return denied(),
        Err(_) => return paused(),
    };
    if !source_matches(&state, &headers, &record.scope.owner, true).await {
        return denied();
    }
    if !matches!(record.scope.target.transport, Transport::Local) {
        return changed();
    }
    let Some(snapshot) = Snapshot::load(
        &state,
        &record.scope.target.machine,
        &Destination::from(&record.scope.resource),
        false,
    )
    .await
    else {
        return changed();
    };
    let mut current = record.scope;
    current.resource = snapshot.resource();
    match store.renew(body.receipt, &body.credential, &current) {
        Ok(Some(approval)) => snapshot.offer(&state, approval).await,
        Ok(None) => denied(),
        Err(_) => paused(),
    }
}

#[cfg(test)]
mod tests;
