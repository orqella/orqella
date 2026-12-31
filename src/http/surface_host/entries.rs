//! Private module paths travel in single-use, session-owned memory envelopes.
//! The envelope is navigation data, never a module access grant.
use super::*;
use std::time::Instant;

const TTL: Duration = Duration::from_secs(30);

pub(in crate::http) struct Entry {
    until: Instant,
    session: String,
    target: Target,
    instance: Value,
    path: String,
}

#[derive(Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::http) struct Target {
    node: String,
    machine: String,
    module: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::http) struct Prepare {
    target: Target,
    path: String,
    expected: Option<Expected>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expected {
    instance: uuid::Uuid,
    grants: std::collections::BTreeMap<String, uuid::Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::http) struct Consume {
    target: Target,
    code: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::http) struct Recovery {
    target: Target,
    expected: Expected,
}

impl Recovery {
    pub(in crate::http) fn local_module(&self, machine: &str) -> Option<&str> {
        (self.target.node == "local" && self.target.machine == machine)
            .then_some(self.target.module.as_str())
    }
}

// Comparison identities, never authority. Draft contents never reach the daemon.
pub(in crate::http) async fn recovery(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(input): Json<Recovery>,
) -> Response {
    let Some(session) = cookie_value(&headers, "orqella_session") else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(lease) = state.session_grant(session) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    recovery_for(state, lease, input).await
}

// The scoped caller must first match the target to its authorized page/card.
pub(in crate::http) async fn recovery_for(
    state: Arc<AppState>,
    lease: crate::pairing::AccessLease,
    input: Recovery,
) -> Response {
    use sha2::{Digest, Sha256};
    let Some(owner) = recovery_identity(&state, &lease) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(current) = instance(&state, &input.target, false).await else {
        return module_pages::unverified_destination();
    };
    if current["instance"] != json!(input.expected.instance)
        || current["grants"] != json!(input.expected.grants)
    {
        return module_pages::unverified_destination();
    }
    let recovery = if input.target.node == "local" {
        let Some(module) = state.modules.get(&input.target.module) else {
            return module_pages::unverified_destination();
        };
        let machine = input.target.machine.clone();
        tokio::task::spawn_blocking(move || module.recovery_id(&machine))
            .await
            .ok()
            .flatten()
    } else {
        inventory_row(&state, &input.target, false)
            .await
            .and_then(|row| row["recovery_id"].as_str().map(str::to_owned))
    };
    let Some(recovery) = recovery else {
        return module_pages::unverified_destination();
    };
    if instance(&state, &input.target, false).await.as_ref() != Some(&current) {
        return module_pages::unverified_destination();
    }
    if !lease.valid() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let binding = hex::encode(Sha256::digest(
        json!([
            "orqella.view-recovery.installation.v1",
            owner,
            input.target.machine,
            input.target.module,
            recovery
        ])
        .to_string()
        .as_bytes(),
    ));
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "owner": owner, "binding": binding })),
    )
        .into_response()
}

async fn inventory_row(state: &Arc<AppState>, target: &Target, page_only: bool) -> Option<Value> {
    if util::validate_module_id(&target.module).is_err() {
        return None;
    }
    let response = module_pages::node_modules(
        State(state.clone()),
        Path(target.node.clone()),
        Query(module_pages::InventoryQuery {
            expected_machine: Some(target.machine.clone()),
        }),
    )
    .await;
    if response.status() != StatusCode::OK {
        return None;
    }
    let bytes = axum::body::to_bytes(response.into_body(), peers::JSON_LIMIT)
        .await
        .ok()?;
    let rows: Vec<Value> = serde_json::from_slice(&bytes).ok()?;
    let row = rows.iter().find(|row| {
        row["id"] == target.module
            && row["enabled"] == true
            && (row["has_page"] == true || !page_only && row["has_overview"] == true)
            && (target.node == "local" || row["node_scope"] != "hub")
    })?;
    uuid::Uuid::parse_str(row["instance_id"].as_str()?).ok()?;
    row["permission_revision"].as_str()?;
    Some(row.clone())
}

async fn instance(state: &Arc<AppState>, target: &Target, page_only: bool) -> Option<Value> {
    let row = inventory_row(state, target, page_only).await?;
    // Reopening after installation/code/grant changes requires a fresh launch.
    Some(json!({
        "instance": row["instance_id"], "resume": row["resume_id"],
        "version": row["version"], "permissions": row["permission_revision"],
        "grants": row["grant_ids"],
    }))
}

pub(in crate::http) async fn prepare(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(input): Json<Prepare>,
) -> Response {
    let Some(session) =
        cookie_value(&headers, "orqella_session").filter(|s| state.session_valid(s))
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if !input.path.starts_with('/')
        || input.path.len() > 8192
        || launches::checked_path(Some(&input.path)).is_err()
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Some(instance) = instance(&state, &input.target, true).await else {
        return module_pages::unverified_destination();
    };
    if input.expected.as_ref().is_some_and(|expected| {
        instance["instance"] != json!(expected.instance)
            || instance["grants"] != json!(expected.grants)
    }) {
        return module_pages::unverified_destination();
    }
    let mut access = state.app_access.lock().expect("app grants");
    access
        .module_entries
        .retain(|_, entry| entry.until > Instant::now() && state.session_valid(&entry.session));
    if !state.session_valid(session) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if access.module_entries.len() >= 1024 {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let code = uuid::Uuid::new_v4().simple().to_string();
    access.module_entries.insert(
        code.clone(),
        Entry {
            until: Instant::now() + TTL,
            session: session.into(),
            target: input.target,
            instance,
            path: input.path,
        },
    );
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "code": code, "expires_in_secs": TTL.as_secs() })),
    )
        .into_response()
}

pub(in crate::http) async fn consume(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(input): Json<Consume>,
) -> Response {
    let Some(session) =
        cookie_value(&headers, "orqella_session").filter(|s| state.session_valid(s))
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let entry = {
        let mut access = state.app_access.lock().expect("app grants");
        let Some(entry) = access.module_entries.get(&input.code) else {
            return module_pages::unverified_destination();
        };
        if entry.session != session {
            return StatusCode::FORBIDDEN.into_response();
        }
        access.module_entries.remove(&input.code).expect("entry")
    };
    if entry.until <= Instant::now() || entry.target != input.target {
        return module_pages::unverified_destination();
    }
    if instance(&state, &entry.target, true).await.as_ref() != Some(&entry.instance) {
        return module_pages::unverified_destination();
    }
    if !state.session_valid(session) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "path": entry.path, "binding": entry.instance })),
    )
        .into_response()
}
