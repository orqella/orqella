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
}
