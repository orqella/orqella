//! Exact-release updates. A remote write always uses a distinct route so an
//! older daemon cannot silently ignore the review and install "latest".
use super::*;
use crate::{config::PeerConfig, shells};

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Daemon,
    Shell,
}
use Kind::*;

impl Kind {
    fn path(self) -> &'static str {
        match self {
            Daemon => "update",
            Shell => "shell",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Review {
    review: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    node: String,
    review: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Fleet {
    targets: Vec<Target>,
}

fn response(value: Value) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}

fn skipped(reason: &str) -> Value {
    json!({"ok":true, "action":"skipped", "reason":reason})
}

fn failure(error: &str) -> Value {
    json!({"ok":false, "action":"failed", "error":error})
}

fn local_status(state: &AppState, kind: Kind, remote: bool) -> Response {
    if kind == Daemon {
        let mut value = update::status(&state.paths);
        if remote && let Some(fields) = value.as_object_mut() {
            fields.retain(|key, _| {
                matches!(
                    key.as_str(),
                    "status"
                        | "phase"
                        | "review"
                        | "version"
                        | "previous_version"
                        | "updated_at"
                        | "sha256"
                )
            });
        }
        if let Some(fields) = value.as_object_mut() {
            fields.insert("running_version".into(), json!(env!("CARGO_PKG_VERSION")));
            fields.insert("machine_id".into(), json!(state.config().machine_id));
        }
        return response(value);
    }
    let Ok(mut value) = shells::update_report(&state.paths, &state.config()) else {
        return (
            StatusCode::CONFLICT,
            "Cannot read shell registry; use shell reset on the destination.",
        )
            .into_response();
    };
    if remote {
        value["active"]["path"] = Value::Null;
        value["development_error"] = Value::Null;
        value["config"]["repository"] = Value::Null;
        if value["update"]["error"].is_string() {
            value["update"]["error"] = json!("Check failed; review on the destination machine.");
        }
    }
    response(value)
}

async fn local_check(state: &AppState, kind: Kind, remote: bool) -> Value {
    let config = state.config();
    let paths = state.paths.clone();
    let result = match kind {
        Shell => {
            let _guard = state.shell_lock.lock().await;
            shells::review_default(&shells::FeedClients::for_hub(state), &config, &paths).await
        }
        Daemon => tokio::task::spawn_blocking(move || update::check(&config, &paths))
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("update check worker failed"))),
    };
    match result {
        Ok(value) => value,
        Err(_) if remote => {
            failure("Check failed. Verify the trusted key and signed release on the destination.")
        }
        Err(error) => failure(&format!("{error:#}")),
    }
}

pub(super) fn update_target_block(value: &Value) -> Option<(&'static str, String)> {
    let source = value.get("result").unwrap_or(value);
    if value["ok"] != true || source["ok"] != true {
        return Some((
            "blocked",
            source["error"].as_str().unwrap_or("check failed").into(),
        ));
    }
    if source["available"] == false {
        return Some((
            "skipped",
            source["reason"]
                .as_str()
                .or_else(|| source["status"].as_str())
                .unwrap_or("up to date")
                .into(),
        ));
    }
    if source["available"] != true
        || source["signed"] != true
        || !source["review"].as_str().is_some_and(update::valid_digest)
    {
        return Some(("blocked", "signed release review unavailable".into()));
    }
    None
}

async fn local_apply(state: &AppState, kind: Kind, review: &str, remote: bool) -> Value {
    let result = match kind {
        Shell => {
            let _guard = state.shell_lock.lock().await;
            shells::update_default(
                &shells::FeedClients::for_hub(state),
                &state.config(),
                &state.paths,
                review,
            )
            .await
        }
        Daemon => {
            let _guard = state.update_lock.lock().await;
            if update::in_progress(&state.paths) {
                return skipped("update_in_progress");
            }
            let check = local_check(state, Daemon, remote).await;
            if let Some((_, reason)) = update_target_block(&check) {
                return skipped(&reason);
            }
            if check["review"] != review {
                return skipped("review_changed");
            }
            match update::spawn(&state.config(), &state.paths, std::process::id(), review) {
                Ok(()) => Ok(json!({"ok":true, "action":"accepted", "review":review})),
                Err(error) => {
                    update::mark_failed(&state.paths, &format!("{error:#}"));
                    Err(error)
                }
            }
        }
    };
    match result {
        Ok(value) => {
            if matches!(value["action"].as_str(), Some("accepted" | "installed")) {
                state.audit(match (kind, remote) {
                    (Shell, _) => "shell.update",
                    (Daemon, true) => "peer.update",
                    (Daemon, false) => "update.apply",
                }, json!({"remote":remote, "review":review, "product":value["shell"]["product"]["id"],
                    "version":value["shell"]["version"]}));
            }
            value
        }
        Err(_) if remote => failure("Update failed; review the destination's update status."),
        Err(error) => failure(&format!("{error:#}")),
    }
}

async fn request_peer(
    state: &AppState,
    peer: &PeerConfig,
    kind: Kind,
    op: &str,
    review: Option<&str>,
) -> Result<Value> {
    if op != "status" {
        match capabilities::supports(state, peer, "updates.reviewed").await {
            Ok(true) => {}
            Ok(false) => return Ok(skipped("unsupported_peer")),
            Err(_) => return Ok(failure("Cannot verify update support on the destination.")),
        }
    }
    let lease = state.destination_lease(peer)?;
    let url = state.peer_url(peer).context("unavailable")?;
    let target = format!(
        "{}/api/v1/peer/{}/{op}",
        url.trim_end_matches('/'),
        kind.path()
    );
    let request = match review {
        None => state.client.get(target),
        Some(review) => state.client.post(target).json(&json!({"review":review})),
    };
    let timeout = match op {
        "status" => 10,
        "check" => 90,
        _ => 180,
    };
    let mut reply = peers::with_auth(request, peer)
        .timeout(Duration::from_secs(timeout))
        .send()
        .await?;
    if matches!(
        reply.status(),
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
    ) {
        return Ok(skipped("unsupported_peer"));
    }
    reply.error_for_status_ref()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = reply.chunk().await? {
        if bytes.len() + chunk.len() > 128 * 1024 {
            bail!("oversized peer update result");
        }
        bytes.extend_from_slice(&chunk);
    }
    if lease.is_some_and(|lease| !lease.valid()) {
        bail!("pairing revoked");
    }
    let value: Value = serde_json::from_slice(&bytes)?;
    if !value.is_object() {
        bail!("invalid update result");
    }
    Ok(value)
}

async fn read_peer(state: &AppState, peer: &PeerConfig, kind: Kind, op: &str) -> Value {
    let mut row = json!({"id":peer.id, "name":peer.name, "ok":false});
    match request_peer(state, peer, kind, op, None).await {
        Ok(value) if value["reason"] == "unsupported_peer" => {
            row["error"] = json!("unsupported_peer")
        }
        Ok(value) => {
            row["ok"] = json!(true);
            row[if kind == Daemon && op == "status" {
                "status"
            } else {
                "result"
            }] = value;
        }
        Err(_) => row["error"] = json!("Cannot reach the destination or verify its response."),
    }
    row
}

async fn read_peers(state: &AppState, kind: Kind, op: &str) -> Vec<Value> {
    let peers = state.machine_peers();
    let mut rows = Vec::with_capacity(peers.len());
    for batch in peers.chunks(4) {
        rows.extend(
            futures_util::future::join_all(
                batch.iter().map(|peer| read_peer(state, peer, kind, op)),
            )
            .await,
        );
    }
    rows
}

async fn check_node(state: &AppState, kind: Kind, node: &str) -> Response {
    if node == "local" {
        return response(local_check(state, kind, false).await);
    }
    let Some(peer) = state.resolve_peer(node) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    response(read_peer(state, &peer, kind, "check").await)
}

async fn apply_node(state: &AppState, kind: Kind, node: &str, review: &str) -> Value {
    let mut outcome = if !update::valid_digest(review) {
        skipped("review_required")
    } else if node == "local" {
        local_apply(state, kind, review, false).await
    } else if let Some(peer) = state.resolve_peer(node) {
        let mut result = match request_peer(state, &peer, kind, "reviewed", Some(review)).await {
            Ok(value)
                if matches!(value["action"].as_str(), Some("skipped" | "failed"))
                    || (value["ok"] == true
                        && value["review"] == review
                        && value["action"]
                            == if kind == Daemon {
                                "accepted"
                            } else {
                                "installed"
                            }) =>
            {
                value
            }
            _ => {
                json!({"ok":false,"action":"unconfirmed","error":"Check the destination status before trying again."})
            }
        };
        result["name"] = json!(peer.name);
        result
    } else {
        skipped("unknown_machine")
    };
    outcome["id"] = json!(node);
    outcome["node"] = json!(node);
    if outcome["ok"] == true && outcome["action"] != "skipped" {
        outcome["review"] = json!(review);
    }
    outcome
}

async fn apply_fleet(state: &AppState, kind: Kind, fleet: Fleet) -> Response {
    let mut ids = std::collections::HashSet::new();
    if fleet.targets.is_empty()
        || fleet.targets.len() > 256
        || fleet
            .targets
            .iter()
            .any(|t| t.node.is_empty() || !ids.insert(&t.node))
    {
        return (
            StatusCode::BAD_REQUEST,
            "expected 1–256 distinct reviewed machines",
        )
            .into_response();
    }
    // Queue a hub restart only after every included peer has answered.
    let mut peers = Vec::new();
    let mut local = None;
    for target in fleet.targets {
        if target.node == "local" {
            local = Some(target);
        } else {
            peers.push(target);
        }
    }
    let mut results = Vec::new();
    for batch in peers.chunks(4) {
        results.extend(
            futures_util::future::join_all(
                batch
                    .iter()
                    .map(|t| apply_node(state, kind, &t.node, &t.review)),
            )
            .await,
        );
    }
    let local = match local {
        Some(target) => apply_node(state, kind, "local", &target.review).await,
        None => Value::Null,
    };
    response(json!({"local":local, "peers":results}))
}

pub(super) async fn update_check(State(state): State<Arc<AppState>>) -> Response {
    let (local, peers) = tokio::join!(
        local_check(&state, Daemon, false),
        read_peers(&state, Daemon, "check")
    );
    response(json!({"local":local, "peers":peers}))
}

pub(super) async fn shell_check(State(state): State<Arc<AppState>>) -> Response {
    response(local_check(&state, Shell, false).await)
}

// Use explicit handlers so route discovery never has to infer the product
// from an untrusted path or request field.
pub(super) async fn update_check_node(
    State(s): State<Arc<AppState>>,
    Path(n): Path<String>,
) -> Response {
    check_node(&s, Daemon, &n).await
}
pub(super) async fn shell_check_node(
    State(s): State<Arc<AppState>>,
    Path(n): Path<String>,
) -> Response {
    check_node(&s, Shell, &n).await
}
pub(super) async fn update_apply(
    State(s): State<Arc<AppState>>,
    Json(batch): Json<Fleet>,
) -> Response {
    apply_fleet(&s, Daemon, batch).await
}
pub(super) async fn shell_apply(
    State(s): State<Arc<AppState>>,
    Json(batch): Json<Fleet>,
) -> Response {
    apply_fleet(&s, Shell, batch).await
}
pub(super) async fn update_apply_node(
    State(s): State<Arc<AppState>>,
    Path(n): Path<String>,
    Json(body): Json<Review>,
) -> Response {
    response(apply_node(&s, Daemon, &n, &body.review).await)
}
pub(super) async fn shell_apply_node(
    State(s): State<Arc<AppState>>,
    Path(n): Path<String>,
    Json(body): Json<Review>,
) -> Response {
    response(apply_node(&s, Shell, &n, &body.review).await)
}
pub(super) async fn update_status(State(s): State<Arc<AppState>>) -> Response {
    local_status(&s, Daemon, false)
}
pub(super) async fn shell_status(State(s): State<Arc<AppState>>) -> Response {
    local_status(&s, Shell, false)
}
pub(super) async fn update_peer_status(State(s): State<Arc<AppState>>) -> Response {
    response(json!(read_peers(&s, Daemon, "status").await))
}
pub(super) async fn shell_peer_status(State(s): State<Arc<AppState>>) -> Response {
    response(json!(read_peers(&s, Shell, "status").await))
}

async fn peer_action(
    state: &AppState,
    headers: &HeaderMap,
    kind: Kind,
    body: Option<Review>,
) -> Response {
    if !peer_authorized(state, headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    let Some(body) = body else {
        return response(local_check(state, kind, true).await);
    };
    if !update::valid_digest(&body.review) {
        return response(skipped("review_required"));
    }
    let mut value = local_apply(state, kind, &body.review, true).await;
    value["review"] = json!(body.review);
    response(value)
}

pub(super) async fn peer_update_check(
    State(s): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    peer_action(&s, &headers, Daemon, None).await
}
pub(super) async fn peer_shell_check(
    State(s): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    peer_action(&s, &headers, Shell, None).await
}
pub(super) async fn peer_update_apply(
    State(s): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<Review>,
) -> Response {
    peer_action(&s, &headers, Daemon, Some(body)).await
}
pub(super) async fn peer_shell_apply(
    State(s): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<Review>,
) -> Response {
    peer_action(&s, &headers, Shell, Some(body)).await
}
pub(super) async fn peer_update_status(
    State(s): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&s, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    local_status(&s, Daemon, true)
}
pub(super) async fn peer_shell_status(
    State(s): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if !peer_authorized(&s, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    local_status(&s, Shell, true)
}
