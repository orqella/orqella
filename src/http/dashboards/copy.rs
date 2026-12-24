//! One reviewed destination per request. Never fall back to broadcast sync.
use super::*;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Preview,
    Create { review: Review },
    Replace { review: Review },
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Review {
    destination: String,
    revision: u64,
    matching: Vec<String>,
    omitted: Vec<String>,
    cards: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::http) struct Request {
    node: String,
    revision: u64,
    template: bool,
    action: Action,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::http) struct Packet {
    snapshot: FleetSnapshot,
    template: bool,
    action: Action,
}

pub(in crate::http) async fn send(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(request): Json<Request>,
) -> Response {
    let Some(peer) = state
        .machine_peers()
        .into_iter()
        .find(|p| p.id == request.node)
    else {
        return (StatusCode::NOT_FOUND, "Computer no longer available").into_response();
    };
    let Some(url) = state.peer_url(&peer) else {
        return (StatusCode::BAD_GATEWAY, "Computer offline").into_response();
    };
    if !matches!(
        capabilities::supports(&state, &peer, "dashboards.copy.review").await,
        Ok(true)
    ) {
        return (
            StatusCode::BAD_GATEWAY,
            "Cannot verify copy support. Check access and update both computers.",
        )
            .into_response();
    }
    let Ok(destination) = launches::verified_machine(&state, &peer.id).await else {
        return (StatusCode::CONFLICT, "Cannot verify destination").into_response();
    };
    if destination == state.config().machine_id || (!request.template && destination != peer.id) {
        return (
            StatusCode::CONFLICT,
            "Check the destination identity and machine assignments",
        )
            .into_response();
    }
    if let Action::Create { review } | Action::Replace { review } = &request.action
        && destination != review.destination
    {
        return (StatusCode::CONFLICT, "Destination changed. Review again.").into_response();
    }
    let mut dropped = Vec::new();
    let snapshot = {
        let _guard = state.dashboards_lock.lock().await;
        let Ok(Some(mut doc)) = read_document(&state) else {
            return (StatusCode::CONFLICT, "Cannot read source boards").into_response();
        };
        let Some(board) = doc
            .dashboards
            .iter()
            .find(|b| b.id == id && doc.revision == request.revision)
        else {
            return (StatusCode::CONFLICT, "Source changed. Review again.").into_response();
        };
        let mut layouts = doc.layouts.remove(&id).unwrap_or_default();
        for profile in LAYOUT_PROFILES {
            layouts.entry(profile.into()).or_insert_with(|| json!({}));
        }
        let mut dashboard = DashboardSyncPayload {
            id: id.clone(),
            name: board.name.clone(),
            visible: board.visible.clone(),
            layouts,
        };
        if board.automatic_cards() {
            for key in default_visibility(&state).into_keys() {
                dashboard.visible.entry(key).or_insert(true);
            }
        }
        if request.template {
            for (key, shown) in &dashboard.visible {
                if *shown && key.split_once(':').is_some_and(|(node, _)| node != peer.id) {
                    dropped.push(key.clone());
                }
            }
            dashboard = dashboard.for_target(&peer.id);
        } else if let Err(error) = dashboard.qualify(&state.config().machine_id) {
            return (StatusCode::BAD_REQUEST, error).into_response();
        }
        FleetSnapshot {
            destination,
            dashboard,
            icon: board.home_icon().map(str::to_owned),
        }
    };
    if !launches::same_route(&state, &peer.id, &peer) {
        return (StatusCode::CONFLICT, "Destination changed. Review again.").into_response();
    }
    let preview = matches!(request.action, Action::Preview);
    let packet = Packet {
        snapshot,
        template: request.template,
        action: request.action,
    };
    let req = state
        .client
        .post(format!(
            "{}/api/v1/peer/dashboards/copy",
            url.trim_end_matches('/')
        ))
        .json(&packet)
        .timeout(Duration::from_secs(DASHBOARD_SYNC_TIMEOUT_SECS));
    let uncertain = || {
        (
            StatusCode::BAD_GATEWAY,
            if preview {
                "Preview unavailable"
            } else {
                "Copy unconfirmed. Check the destination before trying again."
            },
        )
            .into_response()
    };
    let Ok(mut response) = crate::peers::with_auth(req, &peer).send().await else {
        return uncertain();
    };
    if response.status() == StatusCode::CONFLICT {
        return (StatusCode::CONFLICT, "Destination changed or cannot keep both boards. Check available space and review again.").into_response();
    }
    if !response.status().is_success() {
        return uncertain();
    }
    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(None) => break,
            Ok(Some(chunk)) if bytes.len() + chunk.len() <= 1024 * 1024 => {
                bytes.extend_from_slice(&chunk)
            }
            _ => return uncertain(),
        }
    }
    let Ok(mut result) = serde_json::from_slice::<Value>(&bytes) else {
        return uncertain();
    };
    if result["destination"] != packet.snapshot.destination || result["preview"] != preview {
        return uncertain();
    }
    if !preview {
        state.audit("dashboards.copy", json!({"dashboard":id,"node":peer.id}));
    }
    // Other machines' card names belong only in the source UI.
    result["dropped"] = json!(dropped);
    Json(result).into_response()
}

// Use an ordinary independent board so the previous version is visible in
// the destination's UI, with both layouts, without transferring icon grants.
fn duplicate(
    doc: &mut DashboardDocument,
    id: &str,
    defaults: &BTreeMap<String, bool>,
) -> Option<String> {
    let mut old = doc.dashboards.iter().find(|d| d.id == id)?.clone();
    if old.automatic_cards() {
        for key in defaults.keys() {
            old.visible.entry(key.clone()).or_insert(true);
        }
    }
    old.extra.remove("fixedCards");
    old.id = format!("copy-{}", uuid::Uuid::new_v4());
    old.name = copy_name(doc, &old.name);
    if let Some(layouts) = doc.layouts.get(id).cloned() {
        doc.layouts.insert(old.id.clone(), layouts);
    }
    if let Some(revisions) = doc.layout_revisions.get(id).cloned() {
        doc.layout_revisions.insert(old.id.clone(), revisions);
    }
    let name = old.name.clone();
    doc.dashboards.push(old);
    Some(name)
}

fn copy_name(doc: &DashboardDocument, name: &str) -> String {
    let prefix: String = name.chars().take(MAX_NAME_LEN - 12).collect();
    (1..)
        .map(|i| format!("{prefix} (copy {i})"))
        .find(|name| {
            !doc.dashboards
                .iter()
                .any(|d| d.name.to_lowercase() == name.to_lowercase())
        })
        .expect("bounded board count")
}

fn prepare(
    doc: &mut DashboardDocument,
    mut packet: Packet,
    installed: &HashSet<String>,
    defaults: &BTreeMap<String, bool>,
) -> std::result::Result<Value, String> {
    let destination = packet.snapshot.destination.clone();
    if !packet.template {
        packet.snapshot.localize()?;
    }
    let mut board = packet.snapshot.dashboard;
    if board.id.trim() != board.id || board.name.trim() != board.name {
        return Err("Invalid board".into());
    }
    let matches: Vec<_> = doc
        .dashboards
        .iter()
        .filter(|d| d.id == board.id || d.name.to_lowercase() == board.name.to_lowercase())
        .collect();
    let matching = matches.iter().map(|d| d.name.clone()).collect::<Vec<_>>();
    let replaced = matches.first().map(|d| d.id.clone());
    let revision = doc.revision;
    let mut saved = None;
    let preview = matches!(packet.action, Action::Preview);
    if let Some(id) = replaced {
        if matches!(packet.action, Action::Replace { .. }) {
            if matching.len() != 1 {
                return Err("Ambiguous replacement".into());
            }
            saved = duplicate(doc, &id, defaults);
        } else {
            board.name = copy_name(doc, &board.name);
            board.id = format!("copy-{}", uuid::Uuid::new_v4());
        }
    } else if matches!(packet.action, Action::Replace { .. }) {
        return Err("Missing replacement".into());
    }
    let outcome = merge_dashboard(doc, board, packet.template.then_some(installed))?;
    let entry = doc
        .dashboards
        .iter_mut()
        .find(|d| d.id == outcome.id)
        .expect("merged board");
    // A reviewed template contains exactly the cards in the preview.
    if entry.id == DEFAULT_DASHBOARD_ID {
        entry.extra.insert("fixedCards".into(), json!(true));
    }
    if !packet.template {
        if let Some(icon) = packet.snapshot.icon {
            entry.extra.insert("homeIcon".into(), json!(icon));
        } else {
            entry.extra.remove("homeIcon");
        }
    }
    let review = Review {
        destination: destination.clone(),
        revision,
        matching,
        omitted: outcome.omitted,
        cards: outcome
            .visible
            .into_iter()
            .filter_map(|(k, v)| v.then_some(k))
            .collect(),
    };
    if let Action::Create { review: expected } | Action::Replace { review: expected } =
        packet.action
        && review != expected
    {
        return Err("Review changed".into());
    }
    Ok(
        json!({"destination":destination, "preview":preview, "review":review, "name":outcome.name, "saved":saved}),
    )
}

pub(in crate::http) async fn receive(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(packet): Json<Packet>,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if packet.snapshot.destination != state.config().machine_id {
        return StatusCode::CONFLICT.into_response();
    }
    let _guard = state.dashboards_lock.lock().await;
    let Ok(existing) = read_document(&state) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let mut doc = existing.unwrap_or_else(|| default_document(&state));
    let installed = state
        .modules
        .installed()
        .into_iter()
        .map(|m| m.manifest.id)
        .collect();
    let preview = matches!(packet.action, Action::Preview);
    let Ok(result) = prepare(&mut doc, packet, &installed, &default_visibility(&state)) else {
        return StatusCode::CONFLICT.into_response();
    };
    if !preview {
        if write_document(&state, &doc).is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        state.audit("peer.dashboards.copy", json!({"revision":doc.revision}));
    }
    Json(result).into_response()
}
