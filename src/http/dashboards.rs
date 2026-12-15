use super::*;
use std::collections::{BTreeMap, HashSet};

const MAX_DASHBOARDS: usize = 50;
const MAX_NAME_LEN: usize = 60;
const MAX_ID_LEN: usize = 80;
const MAX_VISIBLE_ENTRIES: usize = 512;
const MAX_VISIBLE_KEY_LEN: usize = 200;
const MAX_LAYOUT_BYTES: usize = 128 * 1024;
const MAX_LAYOUT_ENTRIES: usize = 4096;
const MAX_LAYOUT_KEY_LEN: usize = 200;
const MAX_LAYOUT_COLUMNS: u64 = 48;
const MAX_DOCUMENT_BYTES: usize = 8 * 1024 * 1024;
const MAX_PINS: usize = 512;
const MAX_PIN_KEY_LEN: usize = 240;
const LAYOUT_PROFILES: [&str; 2] = ["desktop", "mobile"];
/// Fresh daemons seed one ordinary, deletable dashboard. The client treats
/// this id as the auto-show dashboard for overview cards, so newly installed
/// modules with `overview_default = true` appear without a manual pick.
const DEFAULT_DASHBOARD_ID: &str = "dashboard-default";
const DEFAULT_DASHBOARD_NAME: &str = "Dashboard";

/// A custom dashboard shared by every client connected to this daemon.
///
/// Card visibility is daemon-owned. Geometry lives in `layouts`, split into
/// independent desktop and mobile profiles so devices resolve separately.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct SharedDashboard {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub visible: BTreeMap<String, bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DashboardDocument {
    #[serde(default = "document_version")]
    version: u32,
    #[serde(default)]
    revision: u64,
    #[serde(default)]
    dashboards: Vec<SharedDashboard>,
    /// Dashboard id -> profile (`desktop` or `mobile`) -> layout document.
    #[serde(default)]
    layouts: BTreeMap<String, BTreeMap<String, Value>>,
    #[serde(default, rename = "layoutRevisions")]
    layout_revisions: BTreeMap<String, BTreeMap<String, u64>>,
    #[serde(default, rename = "layoutsInitialized")]
    layouts_initialized: bool,
    /// Ecosystem launcher pins keyed by `node-id\0module-id`, with a
    /// millisecond timestamp. This lives in the dashboard document because it
    /// is the shell's shared UI preference store; the dedicated pins API keeps
    /// it out of the dashboard payload.
    #[serde(default)]
    pins: BTreeMap<String, u64>,
    #[serde(default)]
    recent: Vec<Destination>,
}

impl Default for DashboardDocument {
    fn default() -> Self {
        Self {
            version: document_version(),
            revision: 0,
            dashboards: Vec::new(),
            layouts: BTreeMap::new(),
            layout_revisions: BTreeMap::new(),
            layouts_initialized: false,
            pins: BTreeMap::new(),
            recent: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
pub(super) struct DashboardUpdate {
    revision: Option<u64>,
    dashboards: Vec<SharedDashboard>,
}

#[derive(Deserialize)]
pub(super) struct LayoutUpdate {
    revision: Option<u64>,
    layout: Value,
}

#[derive(Deserialize)]
pub(super) struct PinsUpdate {
    changes: Option<BTreeMap<String, Option<u64>>>,
}

fn upgrade_required() -> Response {
    (
        StatusCode::PRECONDITION_REQUIRED,
        Json(json!({
            "error": "Update the Orqella shell before editing shared dashboards or pins."
        })),
    )
        .into_response()
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
struct Destination {
    kind: String,
    id: String,
    node: String,
    #[serde(default)]
    at: i64,
}

impl Destination {
    fn valid(&self) -> bool {
        let identifier = |value: &str| {
            !value.is_empty()
                && value.len() <= 128
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        };
        identifier(&self.node)
            && identifier(&self.id)
            && match self.kind.as_str() {
                "module" => util::validate_module_id(&self.id).is_ok(),
                "dashboard" => self.id.len() <= MAX_ID_LEN,
                "build" => uuid::Uuid::parse_str(&self.id).is_ok(),
                _ => false,
            }
    }
}

pub(crate) fn validate_store(bytes: &[u8]) -> Result<()> {
    let document: DashboardDocument = serde_json::from_slice(bytes)?;
    normalize(document.dashboards).map_err(anyhow::Error::msg)?;
    normalize_pins(document.pins).map_err(anyhow::Error::msg)?;
    for profiles in document.layouts.values() {
        for (profile, layout) in profiles {
            validate_layout(profile, layout).map_err(anyhow::Error::msg)?;
        }
    }
    if document.recent.len() > 20 || !document.recent.iter().all(Destination::valid) {
        bail!("invalid recent destinations");
    }
    Ok(())
}

pub(super) fn product_routes() -> Router<Arc<AppState>> {
    Router::new().route(
        "/api/v1/recents",
        get(recents).post(record_recent).delete(clear_recent),
    )
}

const DASHBOARD_SYNC_TIMEOUT_SECS: u64 = 15;

/// One dashboard definition and its layouts sent to another machine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct DashboardSyncPayload {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub visible: BTreeMap<String, bool>,
    #[serde(default)]
    pub layouts: BTreeMap<String, Value>,
}

#[derive(Debug, Serialize)]
struct DashboardSyncOutcome {
    id: String,
    name: String,
    visible: BTreeMap<String, bool>,
    layouts: BTreeMap<String, Value>,
    omitted: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    replaced: Option<String>,
}

/// Dashboard visibility keys use bare module IDs on the local machine and
/// `node:module` for cards on peers. Synced dashboards apply to every machine's
/// own local modules, so strip remote prefixes while preferring the local key
/// when both exist.
fn canonical_visibility(visible: &BTreeMap<String, bool>) -> BTreeMap<String, bool> {
    let mut canonical = BTreeMap::new();
    let mut prefixed = Vec::new();
    let mut local = Vec::new();
    for (key, shown) in visible {
        if let Some((_, module)) = key.rsplit_once(':') {
            prefixed.push((module, *shown));
        } else {
            local.push((key.as_str(), *shown));
        }
    }
    for (module, shown) in prefixed {
        if util::validate_module_id(module).is_err() {
            continue;
        }
        canonical
            .entry(module.to_string())
            .and_modify(|current| *current |= shown)
            .or_insert(shown);
    }
    for (module, shown) in local {
        if util::validate_module_id(module).is_ok() {
            canonical.insert(module.to_string(), shown);
        }
    }
    canonical
}

fn collect_layout_ids(layout: &Value, ids: &mut HashSet<String>) {
    let Some(object) = layout.as_object() else {
        return;
    };
    for key in ["order", "fullWidth"] {
        if let Some(entries) = object.get(key).and_then(Value::as_array) {
            for entry in entries {
                if let Some(id) = entry.as_str() {
                    ids.insert(id.to_string());
                }
            }
        }
    }
    for key in ["sizes", "positions"] {
        if let Some(entries) = object.get(key).and_then(Value::as_object) {
            ids.extend(entries.keys().cloned());
        }
    }
}

fn filter_layout(
    profile: &str,
    layout: &Value,
    installed: &HashSet<String>,
) -> std::result::Result<Value, String> {
    let Some(object) = layout.as_object() else {
        return Err("layout must be an object".into());
    };
    let mut filtered = serde_json::Map::new();
    for (key, value) in object {
        match key.as_str() {
            "order" | "fullWidth" => {
                if let Some(entries) = value.as_array() {
                    let mut seen = HashSet::new();
                    let kept = entries
                        .iter()
                        .filter_map(|entry| {
                            let id = entry.as_str()?;
                            (installed.contains(id) && seen.insert(id)).then(|| entry.clone())
                        })
                        .collect();
                    filtered.insert(key.clone(), Value::Array(kept));
                } else {
                    filtered.insert(key.clone(), value.clone());
                }
            }
            "sizes" | "positions" => {
                if let Some(entries) = value.as_object() {
                    let kept = entries
                        .iter()
                        .filter(|(id, _)| installed.contains(id.as_str()))
                        .map(|(id, value)| (id.clone(), value.clone()))
                        .collect();
                    filtered.insert(key.clone(), Value::Object(kept));
                } else {
                    filtered.insert(key.clone(), value.clone());
                }
            }
            _ => {
                filtered.insert(key.clone(), value.clone());
            }
        }
    }
    let filtered = Value::Object(filtered);
    validate_layout(profile, &filtered)?;
    Ok(filtered)
}

/// Apply one synced dashboard to a machine's document. Modules missing from the
/// target are omitted from visibility and both layout profiles. Other target
/// dashboards are preserved; an existing dashboard with the same id or name is
/// replaced so repeated syncs stay idempotent.
fn apply_synced_dashboard(
    document: &mut DashboardDocument,
    payload: DashboardSyncPayload,
    installed: &HashSet<String>,
) -> std::result::Result<DashboardSyncOutcome, String> {
    let DashboardSyncPayload {
        id,
        name,
        visible,
        layouts,
    } = payload;
    let incoming = normalize(vec![SharedDashboard { id, name, visible }])?
        .into_iter()
        .next()
        .expect("one dashboard");
    for (profile, layout) in &layouts {
        validate_layout(profile, layout)?;
    }

    let incoming_visible = canonical_visibility(&incoming.visible);
    let mut omitted = HashSet::new();
    let mut visible = BTreeMap::new();
    for (module, shown) in incoming_visible {
        if installed.contains(&module) {
            visible.insert(module, shown);
        } else {
            omitted.insert(module);
        }
    }
    let mut filtered_layouts = BTreeMap::new();
    for (profile, layout) in layouts {
        let mut referenced = HashSet::new();
        collect_layout_ids(&layout, &mut referenced);
        omitted.extend(referenced.into_iter().filter(|id| !installed.contains(id)));
        filtered_layouts.insert(
            profile.clone(),
            filter_layout(&profile, &layout, installed)?,
        );
    }

    let id = incoming.id;
    let name = incoming.name;
    let name_key = name.to_lowercase();
    let mut dashboards = Vec::with_capacity(document.dashboards.len() + 1);
    let mut removed_ids = Vec::new();
    let mut inserted = false;
    for existing in &document.dashboards {
        if existing.id == id || existing.name.to_lowercase() == name_key {
            if existing.id != id {
                removed_ids.push(existing.id.clone());
            }
            if !inserted {
                dashboards.push(SharedDashboard {
                    id: id.clone(),
                    name: name.clone(),
                    visible: visible.clone(),
                });
                inserted = true;
            }
        } else {
            dashboards.push(existing.clone());
        }
    }
    if !inserted {
        if dashboards.len() >= MAX_DASHBOARDS {
            return Err(format!(
                "at most {MAX_DASHBOARDS} custom dashboards are supported"
            ));
        }
        dashboards.push(SharedDashboard {
            id: id.clone(),
            name: name.clone(),
            visible: visible.clone(),
        });
    }
    let dashboards = normalize(dashboards)?;
    let replaced = removed_ids.first().cloned();

    let next_revision = document.revision.saturating_add(1);
    document.layouts.remove(&id);
    document.layout_revisions.remove(&id);
    if !filtered_layouts.is_empty() {
        let revisions = filtered_layouts
            .keys()
            .map(|profile| (profile.clone(), next_revision))
            .collect();
        document
            .layouts
            .insert(id.clone(), filtered_layouts.clone());
        document.layout_revisions.insert(id.clone(), revisions);
    }
    document.layouts_initialized = true;
    for old in removed_ids {
        document.layouts.remove(&old);
        document.layout_revisions.remove(&old);
        document
            .recent
            .retain(|item| item.kind != "dashboard" || item.id != old);
    }
    document.dashboards = dashboards;
    document.version = document_version();
    document.revision = next_revision;

    let mut omitted: Vec<String> = omitted.into_iter().collect();
    omitted.sort();
    Ok(DashboardSyncOutcome {
        id,
        name,
        visible,
        layouts: filtered_layouts,
        omitted,
        replaced,
    })
}

async fn recents(State(state): State<Arc<AppState>>) -> Response {
    let _guard = state.dashboards_lock.lock().await;
    match read_document(&state) {
        Ok(doc) => Json(json!({"recent": doc.unwrap_or_default().recent})).into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}

async fn clear_recent(State(state): State<Arc<AppState>>) -> Response {
    save_recent(&state, None).await
}

async fn record_recent(
    State(state): State<Arc<AppState>>,
    Json(mut item): Json<Destination>,
) -> Response {
    if !item.valid() {
        return (StatusCode::BAD_REQUEST, "invalid destination").into_response();
    }
    item.at = chrono::Utc::now().timestamp_millis();
    save_recent(&state, Some(item)).await
}

async fn save_recent(state: &AppState, item: Option<Destination>) -> Response {
    let _guard = state.dashboards_lock.lock().await;
    let mut doc = match read_document(state) {
        Ok(doc) => doc.unwrap_or_else(|| default_document(state)),
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
        }
    };
    if let Some(item) = item {
        doc.recent
            .retain(|d| d.kind != item.kind || d.id != item.id || d.node != item.node);
        doc.recent.insert(0, item);
        doc.recent.truncate(20);
    } else {
        doc.recent.clear();
    }
    if let Err(error) = write_document(state, &doc) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error).into_response();
    }
    Json(json!({"recent": doc.recent})).into_response()
}

fn document_version() -> u32 {
    3
}

fn store_path(state: &AppState) -> std::path::PathBuf {
    state.paths.data_dir.join("dashboards.json")
}

fn read_document(state: &AppState) -> Result<Option<DashboardDocument>> {
    let path = store_path(state);
    if !path.exists() {
        return Ok(None);
    }
    let _ = util::restrict_file(&path);
    let raw = std::fs::read_to_string(&path)
        .with_context(|| format!("could not read {}", path.display()))?;
    let document = serde_json::from_str(&raw)
        .with_context(|| format!("invalid dashboard store {}", path.display()))?;
    Ok(Some(document))
}

fn write_document(
    state: &AppState,
    document: &DashboardDocument,
) -> std::result::Result<(), String> {
    let raw = serde_json::to_vec_pretty(document).map_err(|error| error.to_string())?;
    if raw.len() > MAX_DOCUMENT_BYTES {
        return Err("dashboard store is too large".into());
    }
    util::write_atomic(&store_path(state), &raw).map_err(|error| format!("{error:#}"))
}

fn document_json(document: &DashboardDocument, initialized: bool) -> Value {
    // Only expose geometry for dashboards that still exist. Older documents
    // may contain a layout for the retired protected Overview dashboard.
    let ids: HashSet<&str> = document
        .dashboards
        .iter()
        .map(|dashboard| dashboard.id.as_str())
        .collect();
    let layouts: BTreeMap<&str, &BTreeMap<String, Value>> = document
        .layouts
        .iter()
        .filter(|(id, _)| ids.contains(id.as_str()))
        .map(|(id, layout)| (id.as_str(), layout))
        .collect();
    json!({
        "version": document.version,
        "revision": document.revision,
        "initialized": initialized,
        "dashboards": document.dashboards,
        "layouts": layouts,
        "layoutRevisions": document.layout_revisions,
        "layoutsInitialized": document.layouts_initialized,
    })
}

/// Seed the dashboard document for a daemon that has never written one.
///
/// Existing daemons with an empty (but present) document keep it empty: that
/// is how an explicit deletion of the default dashboard is remembered.
fn default_document(state: &AppState) -> DashboardDocument {
    let mut visible = BTreeMap::new();
    for module in state.modules.installed() {
        let summary = module.manifest.summary();
        if module.state.enabled && summary.has_overview && summary.overview_default {
            visible.insert(summary.id, true);
        }
    }
    let mut document = DashboardDocument::default();
    document.dashboards.push(SharedDashboard {
        id: DEFAULT_DASHBOARD_ID.to_string(),
        name: DEFAULT_DASHBOARD_NAME.to_string(),
        visible,
    });
    document
}

fn validate_visible(visible: &BTreeMap<String, bool>) -> std::result::Result<(), String> {
    if visible.len() > MAX_VISIBLE_ENTRIES {
        return Err("too many card visibility entries".into());
    }
    if visible
        .keys()
        .any(|key| key.is_empty() || key.chars().count() > MAX_VISIBLE_KEY_LEN)
    {
        return Err("invalid card visibility key".into());
    }
    Ok(())
}

fn normalize(
    mut dashboards: Vec<SharedDashboard>,
) -> std::result::Result<Vec<SharedDashboard>, String> {
    if dashboards.len() > MAX_DASHBOARDS {
        return Err(format!(
            "at most {MAX_DASHBOARDS} custom dashboards are supported"
        ));
    }
    let mut ids = HashSet::new();
    let mut names = HashSet::new();
    for dashboard in &mut dashboards {
        dashboard.id = dashboard.id.trim().to_string();
        dashboard.name = dashboard.name.trim().to_string();
        if dashboard.id.is_empty()
            || dashboard.id.chars().count() > MAX_ID_LEN
            || !dashboard
                .id
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        {
            return Err(
                "dashboard ids may contain only letters, numbers, dashes, underscores, and dots"
                    .into(),
            );
        }
        if !ids.insert(dashboard.id.clone()) {
            return Err(format!("duplicate dashboard id `{}`", dashboard.id));
        }
        if dashboard.name.is_empty() || dashboard.name.chars().count() > MAX_NAME_LEN {
            return Err(format!(
                "dashboard names must be 1–{MAX_NAME_LEN} characters"
            ));
        }
        let name_key = dashboard.name.to_lowercase();
        if !names.insert(name_key) {
            return Err(format!("duplicate dashboard name `{}`", dashboard.name));
        }
        validate_visible(&dashboard.visible)?;
    }
    Ok(dashboards)
}

fn validate_layout(profile: &str, layout: &Value) -> std::result::Result<(), String> {
    if !LAYOUT_PROFILES.contains(&profile) {
        return Err("layout profile must be desktop or mobile".into());
    }
    let Some(object) = layout.as_object() else {
        return Err("layout must be an object".into());
    };
    let size = serde_json::to_vec(layout)
        .map_err(|error| error.to_string())?
        .len();
    if size > MAX_LAYOUT_BYTES {
        return Err("layout is too large".into());
    }
    if let Some(columns) = object.get("columns") {
        let Some(columns) = columns.as_u64() else {
            return Err("layout columns must be a positive integer".into());
        };
        if columns == 0 || columns > MAX_LAYOUT_COLUMNS {
            return Err(format!(
                "layout columns must be between 1 and {MAX_LAYOUT_COLUMNS}"
            ));
        }
    }
    for key in ["order", "fullWidth"] {
        let Some(value) = object.get(key) else {
            continue;
        };
        let Some(entries) = value.as_array() else {
            return Err(format!("layout {key} must be an array"));
        };
        if entries.len() > MAX_LAYOUT_ENTRIES {
            return Err(format!("layout {key} has too many entries"));
        }
        if entries.iter().any(|entry| {
            entry
                .as_str()
                .is_none_or(|value| value.is_empty() || value.chars().count() > MAX_LAYOUT_KEY_LEN)
        }) {
            return Err(format!("layout {key} contains an invalid card id"));
        }
    }
    for key in ["sizes", "positions"] {
        let Some(value) = object.get(key) else {
            continue;
        };
        let Some(entries) = value.as_object() else {
            return Err(format!("layout {key} must be an object"));
        };
        if entries.len() > MAX_LAYOUT_ENTRIES {
            return Err(format!("layout {key} has too many entries"));
        }
        if entries
            .keys()
            .any(|id| id.is_empty() || id.chars().count() > MAX_LAYOUT_KEY_LEN)
        {
            return Err(format!("layout {key} contains an invalid card id"));
        }
    }
    Ok(())
}

fn normalize_pins(
    pins: BTreeMap<String, u64>,
) -> std::result::Result<BTreeMap<String, u64>, String> {
    if pins.len() > MAX_PINS {
        return Err(format!("at most {MAX_PINS} pinned modules are supported"));
    }
    for (key, at) in &pins {
        if key.is_empty() || key.chars().count() > MAX_PIN_KEY_LEN {
            return Err("invalid pinned module key".into());
        }
        let Some((node, module)) = key.split_once('\u{0}') else {
            return Err("invalid pinned module key".into());
        };
        if node.is_empty() || module.is_empty() || module.contains('\u{0}') {
            return Err("invalid pinned module key".into());
        }
        if node.chars().any(char::is_control) || module.chars().any(char::is_control) {
            return Err("invalid pinned module key".into());
        }
        if *at == 0 {
            return Err("pinned module timestamps must be positive".into());
        }
    }
    Ok(pins)
}

pub(super) async fn list_pins(State(state): State<Arc<AppState>>) -> Response {
    let _guard = state.dashboards_lock.lock().await;
    match read_document(&state) {
        Ok(Some(document)) => Json(json!({ "pins": document.pins, "patch": true })).into_response(),
        Ok(None) => Json(json!({ "pins": {}, "patch": true })).into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")).into_response(),
    }
}

pub(super) async fn save_pins(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PinsUpdate>,
) -> Response {
    let Some(changes) = body.changes else {
        return upgrade_required();
    };
    let _guard = state.dashboards_lock.lock().await;
    let mut document = match read_document(&state) {
        Ok(Some(document)) => document,
        Ok(None) => default_document(&state),
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")).into_response();
        }
    };
    for (key, value) in changes {
        if let Some(at) = value {
            document.pins.insert(key, at);
        } else {
            document.pins.remove(&key);
        }
    }
    document.pins = match normalize_pins(document.pins) {
        Ok(pins) => pins,
        Err(error) => return (StatusCode::BAD_REQUEST, error).into_response(),
    };
    document.version = document_version();
    // Pin updates are not dashboard changes; leave the shared revision alone
    // so dashboard clients do not refetch on every favorite toggle.
    if let Err(error) = write_document(&state, &document) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error).into_response();
    }
    state.audit("ecosystem.pins", json!({ "count": document.pins.len() }));
    Json(json!({ "pins": document.pins })).into_response()
}

pub(super) async fn list_dashboards(State(state): State<Arc<AppState>>) -> Response {
    let _guard = state.dashboards_lock.lock().await;
    match read_document(&state) {
        Ok(Some(document)) => Json(document_json(&document, true)).into_response(),
        Ok(None) => {
            let document = default_document(&state);
            if let Err(error) = write_document(&state, &document) {
                return (StatusCode::INTERNAL_SERVER_ERROR, error).into_response();
            }
            Json(document_json(&document, true)).into_response()
        }
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")).into_response(),
    }
}

pub(super) async fn save_dashboards(
    State(state): State<Arc<AppState>>,
    Json(body): Json<DashboardUpdate>,
) -> Response {
    let _guard = state.dashboards_lock.lock().await;
    let dashboards = match normalize(body.dashboards) {
        Ok(dashboards) => dashboards,
        Err(error) => return (StatusCode::BAD_REQUEST, error).into_response(),
    };
    let mut document = match read_document(&state) {
        Ok(Some(document)) => document,
        Ok(None) => DashboardDocument::default(),
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")).into_response();
        }
    };
    let Some(revision) = body.revision else {
        return upgrade_required();
    };
    if revision != document.revision {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "Dashboards changed on another device. Refresh and merge your edits."
            })),
        )
            .into_response();
    }
    let keep: HashSet<&str> = dashboards
        .iter()
        .map(|dashboard| dashboard.id.as_str())
        .collect();
    document.layouts.retain(|id, _| keep.contains(id.as_str()));
    document
        .layout_revisions
        .retain(|id, _| keep.contains(id.as_str()));
    document
        .recent
        .retain(|item| item.kind != "dashboard" || keep.contains(item.id.as_str()));
    document.version = document_version();
    document.dashboards = dashboards;
    document.revision = document.revision.saturating_add(1);
    if let Err(error) = write_document(&state, &document) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error).into_response();
    }
    state.audit(
        "dashboards.save",
        json!({ "count": document.dashboards.len() }),
    );
    Json(document_json(&document, true)).into_response()
}

/// Save one layout profile for one dashboard.
///
/// Separate writes keep a phone reorder from clobbering the desktop layout even
/// when both clients save around the same time.
pub(super) async fn save_layout(
    State(state): State<Arc<AppState>>,
    Path((id, profile)): Path<(String, String)>,
    Json(body): Json<LayoutUpdate>,
) -> Response {
    if let Err(error) = validate_layout(&profile, &body.layout) {
        return (StatusCode::BAD_REQUEST, error).into_response();
    }
    if id.is_empty() || id.chars().count() > MAX_ID_LEN {
        return (StatusCode::BAD_REQUEST, "invalid dashboard id".to_string()).into_response();
    }
    let _guard = state.dashboards_lock.lock().await;
    let mut document = match read_document(&state) {
        Ok(Some(document)) => document,
        Ok(None) => DashboardDocument::default(),
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")).into_response();
        }
    };
    if !document
        .dashboards
        .iter()
        .any(|dashboard| dashboard.id == id)
    {
        return (StatusCode::NOT_FOUND, "dashboard not found").into_response();
    }
    let Some(revision) = body.revision else {
        return upgrade_required();
    };
    let current = document
        .layout_revisions
        .entry(id.clone())
        .or_default()
        .entry(profile.clone())
        .or_default();
    if revision != *current {
        // A lost response or a last-chance pagehide send may retry a saved write.
        if document.layouts.get(&id).and_then(|p| p.get(&profile)) == Some(&body.layout) {
            return Json(document_json(&document, true)).into_response();
        }
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "This layout changed on another device. Review your pending layout."
            })),
        )
            .into_response();
    }
    *current = document.revision.saturating_add(1);
    document
        .layouts
        .entry(id.clone())
        .or_default()
        .insert(profile.clone(), body.layout);
    document.layouts_initialized = true;
    document.version = document_version();
    document.revision = document.revision.saturating_add(1);
    if let Err(error) = write_document(&state, &document) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error).into_response();
    }
    state.audit(
        "dashboards.layout",
        json!({ "dashboard": id, "profile": profile }),
    );
    Json(document_json(&document, true)).into_response()
}

pub(super) async fn sync_dashboard(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    if id.is_empty() || id.chars().count() > MAX_ID_LEN {
        return (StatusCode::BAD_REQUEST, "invalid dashboard id").into_response();
    }
    let payload = {
        let _guard = state.dashboards_lock.lock().await;
        let document = match read_document(&state) {
            Ok(Some(document)) => document,
            Ok(None) => {
                return (StatusCode::NOT_FOUND, "dashboard not found").into_response();
            }
            Err(error) => {
                return (StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")).into_response();
            }
        };
        let Some(dashboard) = document
            .dashboards
            .iter()
            .find(|dashboard| dashboard.id == id)
            .cloned()
        else {
            return (StatusCode::NOT_FOUND, "dashboard not found").into_response();
        };
        let mut layouts = document.layouts.get(&id).cloned().unwrap_or_default();
        // Always send both profiles so a target resets a stale cached profile to
        // the default when the source has never saved that profile.
        for profile in LAYOUT_PROFILES {
            layouts
                .entry(profile.to_string())
                .or_insert_with(|| json!({}));
        }
        DashboardSyncPayload {
            id: dashboard.id,
            name: dashboard.name,
            visible: canonical_visibility(&dashboard.visible),
            layouts,
        }
    };
    let local = json!({
        "id": "local",
        "name": local_name(),
        "ok": true,
        "omitted": [],
    });
    let peers = state.machine_peers();
    let results = futures_util::future::join_all(
        peers
            .iter()
            .map(|peer| sync_peer_dashboard(&state, peer, &payload)),
    )
    .await;
    let failed = results
        .iter()
        .filter(|result| result.get("ok").and_then(Value::as_bool) != Some(true))
        .count();
    state.audit(
        "dashboards.sync",
        json!({ "dashboard": id, "machines": peers.len(), "failed": failed }),
    );
    Json(json!({ "local": local, "peers": results })).into_response()
}

async fn sync_peer_dashboard(
    state: &AppState,
    peer: &crate::config::PeerConfig,
    payload: &DashboardSyncPayload,
) -> Value {
    let Some(url) = state.peer_url(peer) else {
        return json!({
            "id": peer.id,
            "name": peer.name,
            "ok": false,
            "error": "peer has no reachable URL",
        });
    };
    let target = format!("{}/api/v1/peer/dashboards/sync", url.trim_end_matches('/'));
    let request = crate::peers::with_auth(state.client.post(target).json(payload), peer)
        .timeout(Duration::from_secs(DASHBOARD_SYNC_TIMEOUT_SECS));
    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => {
            return json!({
                "id": peer.id,
                "name": peer.name,
                "ok": false,
                "error": format!("could not reach {}: {error}", peer.name),
            });
        }
    };
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if status == StatusCode::NOT_FOUND {
        return json!({
            "id": peer.id,
            "name": peer.name,
            "ok": false,
            "error": format!(
                "{} does not support dashboard sync yet; update Orqella on that machine",
                peer.name
            ),
        });
    }
    if !status.is_success() {
        let error = if text.trim().is_empty() {
            format!("{} returned HTTP {status}", peer.name)
        } else {
            format!("{}: {text}", peer.name)
        };
        return json!({
            "id": peer.id,
            "name": peer.name,
            "ok": false,
            "error": error,
        });
    }
    match serde_json::from_str::<Value>(&text) {
        Ok(value) => json!({
            "id": peer.id,
            "name": peer.name,
            "ok": value.get("ok").and_then(Value::as_bool).unwrap_or(true),
            "omitted": value.get("omitted").cloned().unwrap_or_else(|| json!([])),
            "dashboard": value.get("dashboard").cloned().unwrap_or(Value::Null),
            "error": value.get("error").cloned().unwrap_or(Value::Null),
        }),
        Err(error) => json!({
            "id": peer.id,
            "name": peer.name,
            "ok": false,
            "error": format!(
                "{} returned an invalid dashboard sync response: {error}",
                peer.name
            ),
        }),
    }
}

pub(super) async fn peer_sync_dashboard(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(payload): Json<DashboardSyncPayload>,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, "invalid peer token").into_response();
    }
    let installed: HashSet<String> = state
        .modules
        .installed()
        .into_iter()
        .map(|module| module.manifest.id)
        .collect();
    let _guard = state.dashboards_lock.lock().await;
    let mut document = match read_document(&state) {
        Ok(Some(document)) => document,
        Ok(None) => DashboardDocument::default(),
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")).into_response();
        }
    };
    let outcome = match apply_synced_dashboard(&mut document, payload, &installed) {
        Ok(outcome) => outcome,
        Err(error) => return (StatusCode::BAD_REQUEST, error).into_response(),
    };
    if let Err(error) = write_document(&state, &document) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error).into_response();
    }
    state.audit(
        "peer.dashboards.sync",
        json!({
            "dashboard": outcome.id,
            "omitted": outcome.omitted,
            "replaced": outcome.replaced,
        }),
    );
    Json(json!({
        "ok": true,
        "dashboard": {
            "id": outcome.id,
            "name": outcome.name,
            "visible": outcome.visible,
        },
        "layouts": outcome.layouts,
        "omitted": outcome.omitted,
        "replaced": outcome.replaced,
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pin(node: &str, module: &str, at: u64) -> (String, u64) {
        (format!("{node}\u{0}{module}"), at)
    }

    #[test]
    fn normalize_pins_accepts_node_module_keys() {
        let pins = BTreeMap::from([pin("local", "system", 1), pin("remote", "feed", 2)]);
        assert_eq!(normalize_pins(pins.clone()).unwrap(), pins);
    }

    #[test]
    fn normalize_pins_rejects_invalid_keys_and_timestamps() {
        for (key, at) in [
            ("missing-separator".to_string(), 1),
            ("\u{0}module".to_string(), 1),
            ("node\u{0}".to_string(), 1),
            ("node\u{0}module\u{0}extra".to_string(), 1),
            ("no\u{0}de".to_string(), 0),
            (format!("local\u{0}{}", "x".repeat(MAX_PIN_KEY_LEN)), 1),
        ] {
            let pins = BTreeMap::from([(key.clone(), at)]);
            assert!(normalize_pins(pins).is_err(), "{key:?}");
        }
    }

    #[test]
    fn normalize_pins_rejects_too_many_entries() {
        let pins: BTreeMap<String, u64> = (0..=MAX_PINS)
            .map(|index| (format!("local\u{0}module-{index}"), 1))
            .collect();
        assert!(normalize_pins(pins).is_err());
    }

    fn installed(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    #[test]
    fn canonical_visibility_maps_peer_cards_to_bare_module_ids() {
        let visible = BTreeMap::from([
            ("local".to_string(), false),
            ("peer:local".to_string(), true),
            ("peer:remote".to_string(), true),
            ("other:remote".to_string(), false),
            ("bad node:not a module".to_string(), true),
        ]);
        let canonical = canonical_visibility(&visible);
        assert_eq!(
            canonical,
            BTreeMap::from([("local".to_string(), false), ("remote".to_string(), true),])
        );
    }

    #[test]
    fn synced_dashboard_omits_missing_modules_from_visibility_and_layouts() {
        let mut document = DashboardDocument::default();
        let payload = DashboardSyncPayload {
            id: "ops".to_string(),
            name: "Ops".to_string(),
            visible: BTreeMap::from([
                ("keep".to_string(), true),
                ("hidden".to_string(), false),
                ("missing".to_string(), true),
            ]),
            layouts: BTreeMap::from([
                (
                    "desktop".to_string(),
                    json!({
                        "columns": 4,
                        "order": ["missing", "hidden", "keep"],
                        "sizes": {
                            "missing": { "width": 2, "height": 3 },
                            "hidden": { "width": 2, "height": 2 },
                            "keep": { "width": 4, "height": 4 }
                        },
                        "positions": {
                            "missing": { "x": 0, "y": 0 },
                            "hidden": { "x": 2, "y": 0 },
                            "keep": { "x": 0, "y": 2 }
                        },
                        "fullWidth": ["missing", "keep"]
                    }),
                ),
                (
                    "mobile".to_string(),
                    json!({
                        "order": ["missing", "keep", "hidden"],
                        "sizes": {
                            "missing": { "height": 2 },
                            "keep": { "height": 4 }
                        }
                    }),
                ),
            ]),
        };

        let outcome =
            apply_synced_dashboard(&mut document, payload, &installed(&["keep", "hidden"]))
                .unwrap();

        assert_eq!(outcome.visible.len(), 2);
        assert!(outcome.visible["keep"]);
        assert!(!outcome.visible["hidden"]);
        assert!(!outcome.visible.contains_key("missing"));
        assert_eq!(outcome.omitted, vec!["missing".to_string()]);

        let desktop = &document.layouts["ops"]["desktop"];
        assert_eq!(desktop["order"], json!(["hidden", "keep"]));
        assert_eq!(desktop["fullWidth"], json!(["keep"]));
        assert!(desktop["sizes"].get("missing").is_none());
        assert!(desktop["sizes"].get("keep").is_some());
        assert!(desktop["positions"].get("missing").is_none());
        assert!(desktop["positions"].get("hidden").is_some());
        let mobile = &document.layouts["ops"]["mobile"];
        assert_eq!(mobile["order"], json!(["keep", "hidden"]));
        assert!(mobile["sizes"].get("missing").is_none());
        assert!(mobile["sizes"].get("keep").is_some());

        assert_eq!(document.revision, 1);
        assert_eq!(document.layout_revisions["ops"]["desktop"], 1);
        assert_eq!(document.layout_revisions["ops"]["mobile"], 1);
        assert!(document.layouts_initialized);
        assert_eq!(document.dashboards[0].id, "ops");
        assert!(document.dashboards[0].visible["keep"]);
        assert!(!document.dashboards[0].visible.contains_key("missing"));
    }

    #[test]
    fn synced_dashboard_replaces_a_name_collision_and_keeps_other_dashboards() {
        let mut document = DashboardDocument {
            dashboards: vec![
                SharedDashboard {
                    id: DEFAULT_DASHBOARD_ID.to_string(),
                    name: DEFAULT_DASHBOARD_NAME.to_string(),
                    visible: BTreeMap::from([("old".to_string(), true)]),
                },
                SharedDashboard {
                    id: "personal".to_string(),
                    name: "Personal".to_string(),
                    visible: BTreeMap::new(),
                },
            ],
            layouts: BTreeMap::from([(
                DEFAULT_DASHBOARD_ID.to_string(),
                BTreeMap::from([("desktop".to_string(), json!({ "columns": 2 }))]),
            )]),
            layout_revisions: BTreeMap::from([(
                DEFAULT_DASHBOARD_ID.to_string(),
                BTreeMap::from([("desktop".to_string(), 2)]),
            )]),
            recent: vec![Destination {
                kind: "dashboard".to_string(),
                id: DEFAULT_DASHBOARD_ID.to_string(),
                node: "local".to_string(),
                at: 1,
            }],
            ..DashboardDocument::default()
        };
        let payload = DashboardSyncPayload {
            id: "source-dashboard".to_string(),
            name: "Dashboard".to_string(),
            visible: BTreeMap::from([("fresh".to_string(), true)]),
            layouts: BTreeMap::from([(
                "desktop".to_string(),
                json!({ "columns": 6, "order": ["fresh"] }),
            )]),
        };

        let outcome =
            apply_synced_dashboard(&mut document, payload, &installed(&["fresh"])).unwrap();

        assert_eq!(outcome.replaced.as_deref(), Some(DEFAULT_DASHBOARD_ID));
        assert_eq!(
            document
                .dashboards
                .iter()
                .map(|dashboard| dashboard.id.as_str())
                .collect::<Vec<_>>(),
            vec!["source-dashboard", "personal"]
        );
        assert!(!document.layouts.contains_key(DEFAULT_DASHBOARD_ID));
        assert!(!document.layout_revisions.contains_key(DEFAULT_DASHBOARD_ID));
        assert!(document.recent.is_empty());
        assert_eq!(
            document.layouts["source-dashboard"]["desktop"]["columns"],
            6
        );
    }
}
