//! The serving hub, not the currently displayed peer, resolves instances.
//! Only the trusted host sees node IDs and review receipts. A receipt is
//! evidence of a selection, never a credential or a substitute for a lease.
use super::*;
use crate::modules::manifest::{InstanceExport, Instances};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Member {
    pub node: String,
    pub name: String,
    pub peer: Option<crate::config::PeerConfig>,
    pub entry: Value,
    pub receipt: String,
    pub revision: String,
    contract: Instances,
}

impl Member {
    pub(super) fn review(&self) -> Value {
        json!({"node":self.node,"name":self.name,"version":self.entry["version"],
            "permissions":self.entry["granted_permissions"],"signer":self.entry["instance_signer"],
            "receipt":self.receipt,"revision":self.revision,"state":"online"})
    }

    // A long-running export must lose its caller when the *source* grant
    // disappears. The destination independently guards its own sidecar RPC.
    async fn withdrawn(&self, state: &Arc<AppState>, module: &str) {
        let Some(peer) = &self.peer else {
            let Some(installed) = state.modules.get(module) else {
                return;
            };
            if json!(installed.grant_id("")) != self.entry["instance_id"]
                || json!(installed.grant_ids()) != self.entry["grant_ids"]
            {
                return;
            }
            let grants = installed.grant_ids();
            let names = grants.keys().map(String::as_str).collect::<Vec<_>>();
            if let Ok(lease) = installed.lease(&names) {
                lease.revoked().await;
            }
            return;
        };
        let Ok(mut after) = serde_json::from_value(self.entry["access_revision"].clone()) else {
            return;
        };
        while launches::same_route(state, &self.node, peer) {
            let response = module_pages::node_access(
                State(state.clone()),
                Path(self.node.clone()),
                axum::extract::Query(module_pages::AccessQuery {
                    after,
                    expected_machine: Some(self.node.clone()),
                }),
            )
            .await;
            if !response.status().is_success() {
                return;
            }
            let Ok(bytes) = axum::body::to_bytes(response.into_body(), 256).await else {
                return;
            };
            let Some(next) = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|body| serde_json::from_value(body["revision"].clone()).ok())
            else {
                return;
            };
            if next != after {
                if !member(state, module, &self.node)
                    .await
                    .is_some_and(|m| m.revision == self.revision)
                {
                    return;
                }
                after = next;
            }
        }
    }
}

pub(super) async fn member(state: &Arc<AppState>, module: &str, node: &str) -> Option<Member> {
    util::validate_module_id(node).ok()?;
    let name = if node == "local" {
        local_name()
    } else {
        state
            .machine_views()
            .into_iter()
            .find(|m| m.id == node && m.online)?
            .name
    };
    // Full dashboards may navigate a paired LAN route after a live identity
    // check. A Home Screen review or activation still requires fleet proof.
    let (peer, entries) = if let Some(route) = state.resolve_peer(node)
        && node != "local"
        && !route.token.is_empty()
    {
        if launches::verified_machine(state, node).await.ok()? != node {
            return None;
        }
        let inventory = inventory(state.clone(), node, Some(node)).await?;
        if !launches::same_route(state, node, &route) {
            return None;
        }
        (Some(route), inventory)
    } else {
        board::source(state, node).await?
    };
    let mut entry = entries.into_iter().find(|e| e["id"] == module)?;
    if entry["enabled"] != true || entry["has_page"] != true {
        return None;
    }
    let contract: Instances = serde_json::from_value(entry["instances"].clone()).ok()?;
    let declared: Vec<String> = serde_json::from_value(entry["permissions"].clone()).ok()?;
    contract
        .validate(&declared, entry["backend"] == "sidecar")
        .ok()?;
    let machine = state.config().machine_id.clone();
    let continuity = if let Some(peer) = &peer {
        if peer.token.is_empty() {
            fleet_continuity(peer, &entry)?
        } else {
            let resume = entry["resume_id"].as_str()?;
            if resume.len() != 64 || !resume.bytes().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            format!("paired\0{}\0{}\0{resume}", peer.id, peer.url.as_deref()?)
        }
    } else {
        let installed = state.modules.get(module)?;
        if json!(installed.grant_id("")) != entry["instance_id"] {
            return None;
        }
        let id = machine.clone();
        let (resume, signer) = tokio::task::spawn_blocking(move || {
            (installed.resume_id(&id), installed.instance_signer())
        })
        .await
        .ok()?;
        entry["instance_signer"] = json!(signer);
        resume?
    };
    let permissions = board::checked_permissions(&entry)?;
    if permissions.iter().any(|p| !declared.iter().any(|d| d == p)) {
        return None;
    }
    let receipt = hex::encode(fingerprint(
        &json!([
            "instance-v1",
            machine,
            node,
            module,
            continuity,
            entry["instance_signer"],
            permissions,
            contract
        ])
        .to_string(),
    ));
    let revision = hex::encode(fingerprint(
        &json!([receipt, entry["instance_id"], entry["grant_ids"]]).to_string(),
    ));
    Some(Member {
        node: node.into(),
        name,
        peer,
        entry,
        receipt,
        revision,
        contract,
    })
}

#[derive(Default)]
pub(super) struct Directory {
    pub members: Vec<Member>,
    changed: BTreeSet<String>,
}

impl Directory {
    // Only report the saved label and reason to the icon. A replacement's
    // identity, permissions and receipt belong in the full dashboard review.
    pub(super) fn unavailable(&self, node: &str, name: &str) -> Value {
        let mut row = json!({"node":node,"name":name,"state":"unavailable"});
        if self.changed.contains(node) {
            row["review_required"] = json!(true);
        }
        row
    }
}

pub(super) async fn directory(
    state: &Arc<AppState>,
    module: &str,
    ceiling: Option<&BTreeMap<String, String>>,
    home: bool,
) -> Directory {
    let nodes = std::iter::once("local".to_string())
        .chain(
            state
                .machine_views()
                .into_iter()
                .filter(|m| m.online && !m.local)
                .map(|m| m.id),
        )
        .filter(|id| ceiling.is_none_or(|set| set.contains_key(id)))
        .filter(|id| {
            !home || id == "local" || state.resolve_peer(id).is_some_and(|p| p.token.is_empty())
        });
    // Several batches of unreachable peers must not consume the host's
    // entire request timeout and discard healthy results.
    let pending = stream::iter(nodes)
        .map(|node| async move {
            tokio::time::timeout(Duration::from_secs(6), member(state, module, &node))
                .await
                .ok()
                .flatten()
        })
        .buffer_unordered(6)
        .filter_map(|m| async move {
            m.filter(|m| !home || m.peer.as_ref().is_none_or(|p| p.token.is_empty()))
        });
    tokio::pin!(pending);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    let mut result = Directory::default();
    while let Ok(Some(member)) = tokio::time::timeout_at(deadline, pending.next()).await {
        if ceiling.is_none_or(|set| set.get(&member.node) == Some(&member.receipt)) {
            result.members.push(member);
        } else {
            result.changed.insert(member.node);
        }
    }
    result
        .members
        .sort_by_key(|m| (m.node != "local", m.name.clone(), m.node.clone()));
    result
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::http) struct RequestBody {
    pub(super) node: String,
    pub(super) module: String,
    pub(super) instance: String,
    pub(super) grants: Value,
    action: String,
    target: Option<String>,
    revision: Option<String>,
    operation: Option<String>,
    input: Option<Value>,
}

impl RequestBody {
    fn source_matches(&self, source: &Member) -> bool {
        source.entry["instance_id"] == self.instance
            && source.entry["grant_ids"] == self.grants
            && match self.action.as_str() {
                "pick" | "open" => true,
                "list" => self.grants["instances.read"].is_string(),
                "query" | "action" => {
                    self.grants["instances.read"].is_string()
                        && self.grants[if self.action == "query" {
                            "instances.query"
                        } else {
                            "instances.act"
                        }]
                        .is_string()
                }
                _ => false,
            }
    }
}

pub(in crate::http) async fn handle(
    State(state): State<Arc<AppState>>,
    Json(req): Json<RequestBody>,
) -> Response {
    let Some(owner) = crate::pairing::current_access() else {
        return *denied();
    };
    tokio::select! {
        biased;
        _ = owner.revoked() => *denied(),
        response = run(&state, req, None, None) => response,
    }
}

pub(super) async fn run(
    state: &Arc<AppState>,
    req: RequestBody,
    ceiling: Option<&BTreeMap<String, String>>,
    names: Option<&BTreeMap<String, String>>,
) -> Response {
    // A stale module grant must never log the whole dashboard out.
    let forbidden = || StatusCode::FORBIDDEN.into_response();
    static REQUESTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(12);
    let Ok(_slot) = REQUESTS.try_acquire() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let allowed = |node: &str| ceiling.is_none_or(|set| set.contains_key(node));
    let checked = |m: &Member| ceiling.is_none_or(|set| set.get(&m.node) == Some(&m.receipt));
    if util::validate_module_id(&req.module).is_err() || !allowed(&req.node) {
        return forbidden();
    }
    let Some(source) = member(state, &req.module, &req.node)
        .await
        .filter(|m| checked(m) && req.source_matches(m))
    else {
        return forbidden();
    };
    if matches!(req.action.as_str(), "pick" | "list") {
        let directory = directory(state, &req.module, ceiling, ceiling.is_some()).await;
        let members = &directory.members;
        if !members
            .iter()
            .any(|m| m.node == req.node && m.revision == source.revision)
        {
            return forbidden();
        }
        let mut rows = members.iter().map(Member::review).collect::<Vec<_>>();
        if let Some(names) = names {
            for (node, name) in names {
                if !members.iter().any(|m| &m.node == node) {
                    rows.push(directory.unavailable(node, name));
                }
            }
        }
        return Json(json!({"members":rows})).into_response();
    }
    let Some(node) = req
        .target
        .as_deref()
        .filter(|node| allowed(node) && *node != req.node)
    else {
        return forbidden();
    };
    let Some(target) = member(state, &req.module, node)
        .await
        .filter(|m| checked(m) && Some(&m.revision) == req.revision.as_ref())
    else {
        return StatusCode::CONFLICT.into_response();
    };
    let current = || async {
        member(state, &req.module, &req.node)
            .await
            .is_some_and(|m| m.revision == source.revision)
    };
    if !current().await
        || target
            .peer
            .as_ref()
            .is_some_and(|p| !launches::same_route(state, node, p))
    {
        return StatusCode::CONFLICT.into_response();
    }
    if req.action == "open" {
        return Json(json!({"ok":true,"instance":target.entry["instance_id"],"grants":target.entry["grant_ids"]})).into_response();
    }
    // Neither a matching module id nor backend access implies data sharing.
    // Both installations must agree on the exact versioned operation schema.
    let Some(op) = target.contract.exports.iter().find(|op| {
        Some(&op.name) == req.operation.as_ref()
            && op.kind == req.action
            && source.contract.exports.contains(op)
    }) else {
        return forbidden();
    };
    let input = req.input.unwrap_or(json!({}));
    if !InstanceExport::accepts(&op.input, &input)
        || !target.entry["grant_ids"][format!("instances.export:{}", op.name)].is_string()
        || !target.entry["grant_ids"]["backend"].is_string()
    {
        return forbidden();
    }
    let Ok(body) = serde_json::from_value(json!({"method":"instances.export","params":{
        "name":op.name,"kind":op.kind,"input":input},"instance_id":target.entry["instance_id"],"grant_ids":target.entry["grant_ids"]}))
    else {
        return forbidden();
    };
    state.audit("instances.invoke", json!({"module":req.module,"from":req.node,"target":node,"operation":op.name,"kind":op.kind}));
    let call = module_pages::node_module_rpc(
        State(state.clone()),
        Path((node.into(), req.module.clone())),
        Json(body),
    );
    let response = tokio::select! {
        biased;
        _ = source.withdrawn(state, &req.module) => return forbidden(),
        _ = tokio::time::sleep(Duration::from_secs(12)) => return StatusCode::GATEWAY_TIMEOUT.into_response(),
        response = call => response,
    };
    let ok = response.status().is_success();
    let result = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    if let Some(reply) = result
        && ok
        && reply["ok"] == true
        && InstanceExport::accepts(&op.output, &reply["result"])
        && current().await
        && member(state, &req.module, node)
            .await
            .is_some_and(|m| m.revision == target.revision)
    {
        return Json(json!({"result":reply["result"]})).into_response();
    }
    StatusCode::BAD_GATEWAY.into_response()
}
