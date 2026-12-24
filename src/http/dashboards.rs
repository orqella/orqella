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
const MAX_PIN_CHANGES: usize = 2 * MAX_PINS;
const MAX_PIN_KEY_LEN: usize = 240;
const LAYOUT_PROFILES: [&str; 2] = ["desktop", "mobile"];
const LAYOUT_FIELDS: [&str; 5] = ["order", "fullWidth", "sizes", "positions", "columns"];
const GEOMETRY: [(&str, [&str; 2]); 2] =
    [("sizes", ["width", "height"]), ("positions", ["x", "y"])];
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
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DashboardDocument {
    // Kept out of dashboard definitions, editor updates and peer sync.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    home_epochs: BTreeMap<String, uuid::Uuid>,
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
    #[serde(default, rename = "pinRevision")]
    pin_revision: uuid::Uuid,
    #[serde(default, rename = "pinHistory")]
    pin_history: Vec<PinChange>,
    #[serde(default)]
    recent: Vec<Destination>,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

impl Default for DashboardDocument {
    fn default() -> Self {
        Self {
            version: document_version(),
            home_epochs: BTreeMap::new(),
            revision: 0,
            dashboards: Vec::new(),
            layouts: BTreeMap::new(),
            layout_revisions: BTreeMap::new(),
            layouts_initialized: false,
            pins: BTreeMap::new(),
            pin_revision: uuid::Uuid::nil(),
            pin_history: Vec::new(),
            recent: Vec::new(),
            extra: BTreeMap::new(),
        }
    }
}

#[derive(Deserialize)]
pub(super) struct DashboardUpdate {
    revision: Option<u64>,
    dashboards: Vec<DefinitionWrite>,
    // Only for new IDs. Conflict copies must not lose their geometry between
    // the definition write and a second request after a crash or disconnect.
    #[serde(default, rename = "initialLayouts")]
    initial_layouts: BTreeMap<String, BTreeMap<String, Value>>,
}

// A rename from a partial editor can omit visibility. Only an explicit
// empty object clears all overrides; null and malformed values are errors.
#[derive(Deserialize)]
struct DefinitionWrite {
    id: String,
    name: String,
    #[serde(default, deserialize_with = "provided_visibility")]
    visible: Option<BTreeMap<String, bool>>,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

fn provided_visibility<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<BTreeMap<String, bool>>, D::Error> {
    BTreeMap::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
pub(super) struct SyncRequest {
    revision: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RetryRequest {
    revision: u64,
    retry: uuid::Uuid,
}

// Only the most recent attempt per dashboard can be retried. Keep just the
// failed destinations and implicit card IDs, never routes or credentials.
pub(crate) struct SyncAttempt {
    revision: u64,
    token: uuid::Uuid,
    failed: BTreeMap<String, String>,
    // None is the legacy local template. Freeze implicit defaults for retries.
    defaults: Option<Vec<String>>,
}

#[derive(Deserialize)]
pub(super) struct LayoutUpdate {
    revision: Option<u64>,
    layout: Value,
}

#[derive(Deserialize)]
pub(super) struct PinsUpdate {
    changes: Option<BTreeMap<String, Option<u64>>>,
    expected: Option<BTreeMap<String, Option<uuid::Uuid>>>,
}

// A private, bounded record of changed identities, not pin values or names.
// Revisions are opaque so an old branch after restore cannot match by count.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PinChange {
    before: uuid::Uuid,
    keys: Vec<String>,
}

fn pin_hash(key: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(key.as_bytes()))
}

impl DashboardDocument {
    fn pin_snapshot(&self, conflicts: &[String]) -> Response {
        Json(json!({
            "pins": self.pins, "patch": true, "revision": self.pin_revision,
            "conflicts": conflicts,
        }))
        .into_response()
    }

    fn apply_pins(
        &mut self,
        changes: BTreeMap<String, Option<u64>>,
        expected: &BTreeMap<String, Option<uuid::Uuid>>,
    ) -> std::result::Result<Vec<String>, String> {
        if changes.len() > MAX_PIN_CHANGES || !changes.keys().eq(expected.keys()) {
            return Err("expected one revision per changed pin".into());
        }
        // Index each key's last change, including unpins. A missing history
        // boundary means we cannot prove continuity: keep the hub choice.
        let mut snapshots = BTreeMap::new();
        let mut last = BTreeMap::new();
        for (i, change) in self.pin_history.iter().enumerate() {
            snapshots.insert(change.before, i);
            for hash in &change.keys {
                last.insert(hash.as_str(), i);
            }
        }
        snapshots.insert(self.pin_revision, self.pin_history.len());
        let mut conflicts = Vec::new();
        let mut keys = Vec::new();
        for (key, value) in changes {
            validate_pin(&key, value.unwrap_or(1))?;
            let current = self.pins.get(&key).copied();
            if current == value {
                continue;
            }
            let hash = pin_hash(&key);
            let unchanged = expected[&key]
                .and_then(|revision| snapshots.get(&revision))
                .is_some_and(|base| last.get(hash.as_str()).is_none_or(|index| index < base));
            if !unchanged {
                if current.is_some() != value.is_some() {
                    conflicts.push(key);
                }
                continue;
            }
            keys.push(hash);
            if let Some(at) = value {
                self.pins.insert(key, at);
            } else {
                self.pins.remove(&key);
            }
        }
        if self.pins.len() > MAX_PINS {
            return Err(format!("at most {MAX_PINS} pinned modules are supported"));
        }
        if !keys.is_empty() {
            self.pin_history.push(PinChange {
                before: self.pin_revision,
                keys,
            });
            self.pin_revision = uuid::Uuid::new_v4();
            let mut budget = MAX_PIN_CHANGES;
            let keep = self
                .pin_history
                .iter()
                .rev()
                .take_while(|item| {
                    if item.keys.len() > budget {
                        return false;
                    }
                    budget -= item.keys.len();
                    true
                })
                .count();
            self.pin_history.drain(..self.pin_history.len() - keep);
        }
        Ok(conflicts)
    }
}

fn upgrade_required() -> Response {
    (
        StatusCode::PRECONDITION_REQUIRED,
        Json(json!({
            "code": "review_required",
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
    if document.pin_history.len() > MAX_PIN_CHANGES
        || document
            .pin_history
            .iter()
            .map(|item| item.keys.len())
            .sum::<usize>()
            > MAX_PIN_CHANGES
        || document.pin_history.iter().any(|item| {
            item.keys.is_empty()
                || item
                    .keys
                    .iter()
                    .any(|key| key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()))
        })
    {
        bail!("invalid pin history");
    }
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
pub(super) mod copy;
mod fleet_sync;
use fleet_sync::FleetSnapshot;

enum SyncMode {
    LocalTemplate,
    Fleet { icon: Option<String> },
}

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

// Project both outgoing and incoming layouts, including peers whose versions
// know more fields. Never send opaque metadata (even inside a geometry entry).
fn strip_sync_extensions(layout: &mut Value) {
    let Some(fields) = layout.as_object_mut() else {
        return;
    };
    fields.retain(|name, _| LAYOUT_FIELDS.contains(&name.as_str()));
    for (field, known) in GEOMETRY {
        if let Some(entries) = fields.get_mut(field).and_then(Value::as_object_mut) {
            entries.retain(|_, entry| {
                let Some(values) = entry.as_object_mut() else {
                    return false;
                };
                values.retain(|name, value| {
                    known.contains(&name.as_str())
                        && (value.is_number() || (name == "width" && value == "full"))
                });
                !values.is_empty()
            });
        }
    }
}

// Normal edits preserve extensions on entries they update. Sync replaces all
// known geometry, but a retained local card keeps its private metadata even
// when the sender resets one of its profiles to defaults.
fn preserve_layout_extensions(old: &Value, next: &mut Value, retained: Option<&HashSet<String>>) {
    let (Some(old), Some(next)) = (old.as_object(), next.as_object_mut()) else {
        return;
    };
    for (name, value) in old {
        if !LAYOUT_FIELDS.contains(&name.as_str()) {
            next.entry(name.clone()).or_insert_with(|| value.clone());
        }
    }
    for (field, known) in GEOMETRY {
        let Some(original) = old.get(field).and_then(Value::as_object) else {
            continue;
        };
        for (card, entry) in original {
            let Some(previous) = entry.as_object() else {
                continue;
            };
            if retained.is_some_and(|cards| cards.contains(card))
                && previous.keys().any(|k| !known.contains(&k.as_str()))
                && let Some(entries) = next
                    .entry(field)
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
            {
                entries.entry(card.clone()).or_insert_with(|| json!({}));
            }
            if let Some(updated) = next
                .get_mut(field)
                .and_then(|v| v.get_mut(card))
                .and_then(Value::as_object_mut)
            {
                for (key, value) in previous {
                    if !known.contains(&key.as_str()) {
                        updated.entry(key.clone()).or_insert_with(|| value.clone());
                    }
                }
            }
        }
    }
}

// For templates only, project before the peer request. Preserve target
// order first and append hub cards that have no explicit target order.
impl DashboardSyncPayload {
    fn for_target(&self, node: &str) -> Self {
        let mut out = self.clone();
        let prefix = format!("{node}:");
        let key = |id: &str| -> Option<String> {
            let module = id.strip_prefix(&prefix).unwrap_or(id);
            util::validate_module_id(module)
                .ok()
                .map(|_| module.to_owned())
        };
        out.visible = self
            .visible
            .iter()
            .filter(|(id, _)| !id.contains(':'))
            .map(|(id, value)| (id.clone(), *value))
            .collect();
        for (id, shown) in &self.visible {
            if id.starts_with(&prefix)
                && let Some(module) = key(id)
            {
                out.visible.insert(module, *shown);
            }
        }
        out.layouts
            .retain(|profile, _| LAYOUT_PROFILES.contains(&profile.as_str()));
        for layout in out.layouts.values_mut() {
            strip_sync_extensions(layout);
            let Some(fields) = layout.as_object_mut() else {
                continue;
            };
            for name in ["order", "fullWidth"] {
                if let Some(list) = fields.get_mut(name).and_then(Value::as_array_mut) {
                    let mut seen = HashSet::new();
                    let ids = list.iter().filter_map(Value::as_str);
                    *list = ids
                        .clone()
                        .filter(|id| id.starts_with(&prefix))
                        .chain(ids.filter(|id| !id.contains(':')))
                        .filter_map(key)
                        .filter(|id| seen.insert(id.clone()))
                        .map(Value::String)
                        .collect();
                }
            }
            for name in ["sizes", "positions"] {
                if let Some(entries) = fields.get_mut(name).and_then(Value::as_object_mut) {
                    let mut projected = serde_json::Map::new();
                    for (id, value) in std::mem::take(entries) {
                        if let Some(module) = key(&id)
                            && (id.starts_with(&prefix) || !projected.contains_key(&module))
                        {
                            projected.insert(module, value);
                        }
                    }
                    *entries = projected;
                }
            }
        }
        out
    }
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

/// A template applies to the destination's own local modules. Strip remote
/// prefixes while preferring the local key when both exist.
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
    merge_dashboard(document, payload, Some(installed))
}

fn merge_dashboard(
    document: &mut DashboardDocument,
    payload: DashboardSyncPayload,
    template: Option<&HashSet<String>>,
) -> std::result::Result<DashboardSyncOutcome, String> {
    let DashboardSyncPayload {
        id,
        name,
        visible,
        layouts,
    } = payload;
    let incoming = normalize(vec![SharedDashboard {
        id,
        name,
        visible,
        extra: BTreeMap::new(),
    }])?
    .into_iter()
    .next()
    .expect("one dashboard");
    for (profile, layout) in &layouts {
        validate_layout(profile, layout)?;
    }

    let incoming_visible = if template.is_some() {
        canonical_visibility(&incoming.visible)
    } else {
        incoming.visible
    };
    let mut omitted = HashSet::new();
    let mut visible = BTreeMap::new();
    for (module, shown) in incoming_visible {
        if template.is_none_or(|installed| installed.contains(&module)) {
            visible.insert(module, shown);
        } else {
            omitted.insert(module);
        }
    }
    let mut filtered_layouts = BTreeMap::new();
    for (profile, mut layout) in layouts {
        strip_sync_extensions(&mut layout);
        let Some(installed) = template else {
            filtered_layouts.insert(profile, layout);
            continue;
        };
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
            if inserted {
                return Err("Dashboard ID and name match different dashboards. Rename one on this machine and retry.".into());
            }
            if existing.id != id {
                removed_ids.push(existing.id.clone());
            }
            dashboards.push(SharedDashboard {
                id: id.clone(),
                name: name.clone(),
                visible: visible.clone(),
                extra: if existing.id == id {
                    existing.extra.clone()
                } else {
                    BTreeMap::new()
                },
            });
            inserted = true;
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
            extra: BTreeMap::new(),
        });
    }
    let mut dashboards = normalize(dashboards)?;
    if id == DEFAULT_DASHBOARD_ID {
        let entry = dashboards
            .iter_mut()
            .find(|d| d.id == id)
            .expect("merged dashboard");
        if template.is_none() {
            entry.extra.insert("fixedCards".into(), json!(true));
        } else {
            entry.extra.remove("fixedCards");
        }
    }
    let replaced = removed_ids.first().cloned();

    // The response reports only the public projection, never local fields.
    let mut stored = filtered_layouts.clone();
    if document.dashboards.iter().any(|d| d.id == id)
        && let Some(previous) = document.layouts.get(&id)
    {
        let mut retained: HashSet<_> = visible.keys().cloned().collect();
        for layout in stored.values() {
            collect_layout_ids(layout, &mut retained);
        }
        for (profile, old) in previous {
            let next = stored.entry(profile.clone()).or_insert_with(|| json!({}));
            preserve_layout_extensions(old, next, Some(&retained));
            validate_layout(profile, next)?;
        }
    }
    let next_revision = document.revision.saturating_add(1);
    document.layouts.remove(&id);
    document.layout_revisions.remove(&id);
    if !stored.is_empty() {
        let revisions = stored
            .keys()
            .map(|profile| (profile.clone(), next_revision))
            .collect();
        document.layouts.insert(id.clone(), stored);
        document.layout_revisions.insert(id.clone(), revisions);
    }
    document.layouts_initialized = true;
    for old in removed_ids {
        document.home_epochs.remove(&old);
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
    let document: DashboardDocument = serde_json::from_str(&raw)
        .with_context(|| format!("invalid dashboard store {}", path.display()))?;
    if document.version > document_version() {
        bail!("dashboard document requires a newer daemon");
    }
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
    util::write_atomic(&store_path(state), &raw).map_err(|error| format!("{error:#}"))?;
    app_access::pages::board::changed(state, &document.dashboards);
    Ok(())
}

impl SharedDashboard {
    pub(super) fn automatic_cards(&self) -> bool {
        self.id == DEFAULT_DASHBOARD_ID && self.extra.get("fixedCards") != Some(&Value::Bool(true))
    }

    pub(super) fn shows(&self, key: &str, default: bool) -> bool {
        self.visible
            .get(key)
            .copied()
            .unwrap_or(self.automatic_cards() && default)
    }

    pub(super) fn home_icon(&self) -> Option<&str> {
        self.extra
            .get("homeIcon")?
            .as_str()
            .filter(|v| valid_icon(v))
    }
}

fn valid_icon(v: &str) -> bool {
    v.len() == 7
        && v.bytes().all(|b| b.is_ascii_hexdigit())
        && v.as_bytes()[0] <= b'1'
        && v != "0000000"
}

// Caller holds dashboards_lock. Never return the surrounding document to
// the installed client, including extension fields or hidden card geometry.
pub(super) fn home_snapshot(
    state: &AppState,
    id: &str,
    create: bool,
) -> Option<(SharedDashboard, uuid::Uuid, Value)> {
    let mut doc = read_document(state).ok()??;
    let dashboard = doc.dashboards.iter().find(|d| d.id == id)?.clone();
    if create && !doc.home_epochs.contains_key(id) {
        doc.home_epochs.insert(id.to_owned(), uuid::Uuid::new_v4());
        write_document(state, &doc).ok()?;
    }
    // Match the official editor: only seed order from desktop before the
    // first mobile profile exists. An explicit empty profile is independent.
    let mut profiles = doc.layouts.remove(id).unwrap_or_default();
    let layout = profiles
        .remove("mobile")
        .unwrap_or_else(|| json!({"order": profiles.get("desktop").and_then(|p| p.get("order"))}));
    Some((dashboard, *doc.home_epochs.get(id)?, layout))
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

/// The serving hub is the only source of implicit overview cards.
fn default_visibility(state: &AppState) -> BTreeMap<String, bool> {
    let mut visible = BTreeMap::new();
    for module in state.modules.installed() {
        let summary = module.manifest.summary();
        if module.state.enabled && summary.has_overview && summary.overview_default {
            visible.insert(summary.id, true);
        }
    }
    visible
}

/// Seed only an absent store. An existing empty document records an
/// explicit deletion of the default dashboard.
fn default_document(state: &AppState) -> DashboardDocument {
    let mut document = DashboardDocument::default();
    document.dashboards.push(SharedDashboard {
        id: DEFAULT_DASHBOARD_ID.to_string(),
        name: DEFAULT_DASHBOARD_NAME.to_string(),
        visible: default_visibility(state),
        extra: BTreeMap::new(),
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
        for private in ["layout", "profiles", "defaultVisible", "protected"] {
            dashboard.extra.remove(private);
        }
        dashboard.id = dashboard.id.trim().to_string();
        dashboard.name = dashboard.name.trim().to_string();
        if matches!(dashboard.id.as_str(), "" | "." | "..")
            || dashboard.id.chars().count() > MAX_ID_LEN
            || !dashboard
                .id
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        {
            return Err(
                "dashboard ids may contain only letters, numbers, dashes, underscores, and dots, and cannot be . or .."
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
        validate_pin(key, *at)?;
    }
    Ok(pins)
}

fn validate_pin(key: &str, at: u64) -> std::result::Result<(), String> {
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
    if !(1..=9_007_199_254_740_991).contains(&at) {
        return Err("invalid pinned module timestamp".into());
    }
    Ok(())
}

pub(super) async fn list_pins(State(state): State<Arc<AppState>>) -> Response {
    let _guard = state.dashboards_lock.lock().await;
    match read_document(&state) {
        Ok(document) => document.unwrap_or_default().pin_snapshot(&[]),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")).into_response(),
    }
}

pub(super) async fn unchecked_pins() -> Response {
    upgrade_required()
}

pub(super) async fn save_pins(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PinsUpdate>,
) -> Response {
    let (Some(changes), Some(expected)) = (body.changes, body.expected) else {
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
    let before = document.pin_revision;
    let conflicts = match document.apply_pins(changes, &expected) {
        Ok(conflicts) => conflicts,
        Err(error) => return (StatusCode::BAD_REQUEST, error).into_response(),
    };
    if before == document.pin_revision {
        return document.pin_snapshot(&conflicts);
    }
    document.version = document_version();
    // Pin updates are not dashboard changes; leave the shared revision alone
    // so dashboard clients do not refetch on every favorite toggle.
    if let Err(error) = write_document(&state, &document) {
        return (StatusCode::INTERNAL_SERVER_ERROR, error).into_response();
    }
    state.audit("ecosystem.pins", json!({ "count": document.pins.len() }));
    document.pin_snapshot(&conflicts)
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
    let mut document = match read_document(&state) {
        Ok(Some(document)) => document,
        Ok(None) => DashboardDocument::default(),
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")).into_response();
        }
    };
    if body.dashboards.len() > MAX_DASHBOARDS {
        return (
            StatusCode::BAD_REQUEST,
            format!("at most {MAX_DASHBOARDS} custom dashboards are supported"),
        )
            .into_response();
    }
    let definitions = body
        .dashboards
        .into_iter()
        .map(|entry| {
            let visible = entry.visible.unwrap_or_else(|| {
                document
                    .dashboards
                    .iter()
                    .find(|d| d.id == entry.id.trim())
                    .map(|d| d.visible.clone())
                    .unwrap_or_default()
            });
            SharedDashboard {
                id: entry.id,
                name: entry.name,
                visible,
                extra: entry.extra,
            }
        })
        .collect();
    let mut dashboards = match normalize(definitions) {
        Ok(dashboards) => dashboards,
        Err(error) => return (StatusCode::BAD_REQUEST, error).into_response(),
    };
    let Some(revision) = body.revision else {
        return upgrade_required();
    };
    if revision != document.revision {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "code": "stale_revision", "details": { "revision": document.revision },
                "error": "Dashboards changed on another device. Refresh and merge your edits."
            })),
        )
            .into_response();
    }
    for dashboard in &mut dashboards {
        if let Some(old) = document
            .dashboards
            .iter()
            .find(|old| old.id == dashboard.id)
        {
            for (name, value) in &old.extra {
                dashboard
                    .extra
                    .entry(name.clone())
                    .or_insert_with(|| value.clone());
            }
        }
    }
    let keep: HashSet<&str> = dashboards
        .iter()
        .map(|dashboard| dashboard.id.as_str())
        .collect();
    for (id, profiles) in body.initial_layouts {
        if !keep.contains(id.as_str()) || document.dashboards.iter().any(|old| old.id == id) {
            return (
                StatusCode::BAD_REQUEST,
                "initial layouts require a new dashboard",
            )
                .into_response();
        }
        if profiles.is_empty() {
            continue;
        }
        let mut revisions = BTreeMap::new();
        for (profile, layout) in &profiles {
            if let Err(error) = validate_layout(profile, layout) {
                return (StatusCode::BAD_REQUEST, error).into_response();
            }
            revisions.insert(profile.clone(), document.revision.saturating_add(1));
        }
        document.layout_revisions.insert(id.clone(), revisions);
        document.layouts.insert(id, profiles);
        document.layouts_initialized = true;
    }
    document.layouts.retain(|id, _| keep.contains(id.as_str()));
    document
        .home_epochs
        .retain(|id, _| keep.contains(id.as_str()));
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
    Json(mut body): Json<LayoutUpdate>,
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
    // Older full-profile writers know only the standard geometry fields.
    // Preserve extension fields while allowing explicit resets of known data.
    if let Some(previous) = document.layouts.get(&id).and_then(|p| p.get(&profile)) {
        preserve_layout_extensions(previous, &mut body.layout, None);
        if let Err(error) = validate_layout(&profile, &body.layout) {
            return (StatusCode::BAD_REQUEST, error).into_response();
        }
    }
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
                "code": "stale_revision", "details": { "revision": *current },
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
    body: Option<Json<SyncRequest>>,
) -> Response {
    run_sync(
        state,
        id,
        body.and_then(|Json(request)| request.revision),
        None,
        false,
    )
    .await
}

pub(super) async fn sync_fleet(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(request): Json<SyncRequest>,
) -> Response {
    if request.revision.is_none() {
        return upgrade_required();
    }
    run_sync(state, id, request.revision, None, true).await
}

// A distinct operation prevents an older hub ignoring a retry selector and
// broadcasting the request to every machine.
pub(super) async fn retry_dashboard_sync(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(request): Json<RetryRequest>,
) -> Response {
    run_sync(
        state,
        id,
        Some(request.revision),
        Some(request.retry),
        false,
    )
    .await
}

async fn run_sync(
    state: Arc<AppState>,
    id: String,
    expected: Option<u64>,
    retry: Option<uuid::Uuid>,
    fleet: bool,
) -> Response {
    if id.is_empty() || id.chars().count() > MAX_ID_LEN {
        return (StatusCode::BAD_REQUEST, "invalid dashboard id").into_response();
    }
    let token = uuid::Uuid::new_v4();
    let (payload, revision, targets, mode) = {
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
        if let Some(revision) = expected
            && revision != document.revision
        {
            return api_error(
                StatusCode::CONFLICT,
                "stale_revision",
                "Dashboards changed. Refresh and review before syncing.",
            );
        }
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
        let icon = dashboard.home_icon().map(str::to_owned);
        let automatic = dashboard.automatic_cards();
        let mut payload = DashboardSyncPayload {
            id: dashboard.id,
            name: dashboard.name,
            visible: dashboard.visible,
            layouts,
        };
        let mut attempts = state.dashboard_syncs.lock().expect("dashboard sync lock");
        // Bound this table by the current document (at most 50 dashboards).
        attempts.retain(|_, attempt| attempt.revision == document.revision);
        let (targets, defaults) = if let Some(prior) = retry {
            let Some(attempt) = attempts
                .get_mut(&id)
                .filter(|a| a.token == prior && !a.failed.is_empty())
            else {
                return api_error(
                    StatusCode::CONFLICT,
                    "review_expired",
                    "Retry expired. Review the dashboard and start a new Sync.",
                );
            };
            (Some(attempt.failed.clone()), attempt.defaults.clone())
        } else {
            (
                None,
                fleet.then(|| {
                    if automatic {
                        default_visibility(&state).into_keys().collect()
                    } else {
                        Vec::new()
                    }
                }),
            )
        };
        let mode = if let Some(keys) = &defaults {
            for key in keys {
                payload.visible.entry(key.clone()).or_insert(true);
            }
            if let Err(error) = payload.qualify(&state.config().machine_id) {
                return (StatusCode::BAD_REQUEST, error).into_response();
            }
            SyncMode::Fleet { icon }
        } else {
            SyncMode::LocalTemplate
        };
        attempts.insert(
            id.clone(),
            SyncAttempt {
                revision: document.revision,
                token,
                failed: BTreeMap::new(),
                defaults,
            },
        );
        (payload, document.revision, targets, mode)
    };
    let local = json!({
        "id": "local",
        "name": local_name(),
        "ok": true,
        "omitted": [],
    });
    let mut peers = state.machine_peers();
    let mut missing = targets.unwrap_or_default();
    if retry.is_some() {
        peers.retain(|peer| missing.remove(&peer.id).is_some());
    }
    let mut results = futures_util::future::join_all(
        peers
            .iter()
            .map(|peer| sync_peer_dashboard(&state, peer, &payload, &mode)),
    )
    .await;
    results.extend(missing.into_iter().map(|(id, name)| {
        json!({
            "id": id, "name": name, "ok": false, "error": "Machine no longer available on this hub."
        })
    }));
    let failures: BTreeMap<_, _> = results
        .iter()
        .filter(|result| result.get("ok").and_then(Value::as_bool) != Some(true))
        .filter_map(|row| {
            Some((
                row["id"].as_str()?.to_owned(),
                row["name"].as_str()?.to_owned(),
            ))
        })
        .collect();
    let failed = failures.len();
    let receipt = {
        let mut attempts = state.dashboard_syncs.lock().expect("dashboard sync lock");
        if let Some(attempt) = attempts.get_mut(&id).filter(|a| a.token == token) {
            if failed > 0 {
                attempt.failed = failures;
                Some(token)
            } else {
                attempts.remove(&id);
                None
            }
        } else {
            None
        }
    };
    state.audit(
        "dashboards.sync",
        json!({ "dashboard": id, "machines": results.len(), "failed": failed, "retry": retry.is_some(), "fleet": matches!(mode, SyncMode::Fleet { .. }) }),
    );
    Json(json!({ "local": local, "peers": results, "revision": revision, "retry": receipt }))
        .into_response()
}

async fn sync_peer_dashboard(
    state: &AppState,
    peer: &crate::config::PeerConfig,
    payload: &DashboardSyncPayload,
    mode: &SyncMode,
) -> Value {
    let Some(url) = state.peer_url(peer) else {
        return json!({
            "id": peer.id,
            "name": peer.name,
            "ok": false,
            "error": "peer has no reachable URL",
        });
    };
    // Older peer handlers can silently replace two different dashboards.
    // Use a distinct path so they fail closed even across a daemon downgrade.
    let base = format!("{}/api/v1/peer/dashboards/sync", url.trim_end_matches('/'));
    let request = if let SyncMode::Fleet { icon } = mode {
        match capabilities::supports(state, peer, "dashboards.sync.fleet").await {
            Ok(true) => {}
            Ok(false) => {
                return json!({
                    "id": peer.id, "name": peer.name, "ok": false,
                    "error": "Update Orqella on this machine to sync machine assignments.",
                });
            }
            Err(_) => {
                return json!({
                    "id": peer.id, "name": peer.name, "ok": false,
                    "error": "Cannot check dashboard sync support. Check connectivity and machine access.",
                });
            }
        }
        if launches::verified_machine(state, &peer.id)
            .await
            .as_deref()
            .ok()
            != Some(peer.id.as_str())
            || !launches::same_route(state, &peer.id, peer)
        {
            return json!({"id":peer.id,"name":peer.name,"ok":false,"error":"Cannot verify destination machine. Check access and update Orqella."});
        }
        state
            .client
            .post(format!("{base}/fleet"))
            .json(&FleetSnapshot {
                destination: peer.id.clone(),
                dashboard: payload.clone(),
                icon: icon.clone(),
            })
    } else {
        state
            .client
            .post(format!("{base}/checked"))
            .json(&payload.for_target(&peer.id))
    };
    let request = crate::peers::with_auth(request, peer)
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
    if status == StatusCode::NOT_FOUND {
        return json!({
            "id": peer.id,
            "name": peer.name,
            "ok": false,
            "error": format!(
                "{} does not support {} dashboard sync; update Orqella on that machine",
                peer.name, if matches!(mode, SyncMode::Fleet { .. }) { "fleet" } else { "collision-checked" }
            ),
        });
    }
    let mut response = response;
    let mut bytes = Vec::new();
    let limit = if status.is_success() {
        1024 * 1024
    } else {
        4096
    };
    loop {
        match response.chunk().await {
            Ok(None) => break,
            Ok(Some(chunk)) if bytes.len() + chunk.len() <= limit => {
                bytes.extend_from_slice(&chunk)
            }
            _ => {
                return json!({"id":peer.id, "name":peer.name, "ok": false, "error":"Incomplete or oversized sync response. Check the destination."});
            }
        }
    }
    let text = String::from_utf8_lossy(&bytes);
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
        Ok(value) if value.get("ok").is_some_and(Value::is_boolean) => json!({
            "id": peer.id,
            "name": peer.name,
            "ok": value["ok"],
            "omitted": value.get("omitted").cloned().unwrap_or_else(|| json!([])),
            "dashboard": value.get("dashboard").cloned().unwrap_or(Value::Null),
            "error": value.get("error").cloned().unwrap_or(Value::Null),
        }),
        _ => json!({
            "id": peer.id,
            "name": peer.name,
            "ok": false,
            "error": format!(
                "{} returned an invalid dashboard sync response",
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
    receive_dashboard(state, payload, SyncMode::LocalTemplate).await
}

pub(super) async fn peer_sync_fleet(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(mut snapshot): Json<FleetSnapshot>,
) -> Response {
    if !peer_authorized(&state, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if snapshot.destination != state.config().machine_id {
        return (StatusCode::CONFLICT, "Dashboard destination changed").into_response();
    }
    if let Err(error) = snapshot.localize() {
        return (StatusCode::BAD_REQUEST, error).into_response();
    }
    receive_dashboard(
        state,
        snapshot.dashboard,
        SyncMode::Fleet {
            icon: snapshot.icon,
        },
    )
    .await
}

async fn receive_dashboard(
    state: Arc<AppState>,
    payload: DashboardSyncPayload,
    mode: SyncMode,
) -> Response {
    let _guard = state.dashboards_lock.lock().await;
    let mut document = match read_document(&state) {
        Ok(Some(document)) => document,
        Ok(None) => DashboardDocument::default(),
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")).into_response();
        }
    };
    let result = match mode {
        SyncMode::Fleet { .. } => merge_dashboard(&mut document, payload, None),
        SyncMode::LocalTemplate => {
            let installed = state
                .modules
                .installed()
                .into_iter()
                .map(|module| module.manifest.id)
                .collect();
            apply_synced_dashboard(&mut document, payload, &installed)
        }
    };
    let outcome = match result {
        Ok(outcome) => outcome,
        Err(error) => return (StatusCode::BAD_REQUEST, error).into_response(),
    };
    if let SyncMode::Fleet { icon } = mode {
        let entry = document
            .dashboards
            .iter_mut()
            .find(|d| d.id == outcome.id)
            .expect("merged dashboard");
        if let Some(icon) = icon {
            entry.extra.insert("homeIcon".into(), json!(icon));
        } else {
            entry.extra.remove("homeIcon");
        }
    }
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
    fn expired_pin_snapshots_never_override_a_choice_after_restart() {
        let mut doc = DashboardDocument::default();
        let expired = doc.pin_revision;
        for at in [1, 2, 3] {
            let changes = (0..MAX_PINS)
                .map(|i| (format!("local\0item-{i}"), Some(at)))
                .collect::<BTreeMap<_, _>>();
            let expected = changes
                .keys()
                .map(|key| (key.clone(), Some(doc.pin_revision)))
                .collect();
            assert!(doc.apply_pins(changes, &expected).unwrap().is_empty());
        }
        let bytes = serde_json::to_vec(&doc).unwrap();
        validate_store(&bytes).unwrap();
        let mut resumed: DashboardDocument = serde_json::from_slice(&bytes).unwrap();
        let before = resumed.pin_revision;
        assert_eq!(resumed.pin_history.len(), 2);
        let key = "local\0item-0".to_owned();
        let changes = BTreeMap::from([(key.clone(), None)]);
        let stale = BTreeMap::from([(key.clone(), Some(expired))]);
        assert_eq!(
            resumed.apply_pins(changes.clone(), &stale).unwrap(),
            std::slice::from_ref(&key)
        );
        assert_eq!(resumed.pins[&key], 3);
        assert_eq!(resumed.pin_revision, before);
        let reviewed = BTreeMap::from([(key.clone(), Some(before))]);
        assert!(resumed.apply_pins(changes, &reviewed).unwrap().is_empty());
        assert!(!resumed.pins.contains_key(&key));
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
    fn peer_layout_uses_only_that_peers_geometry_then_hub_defaults() {
        let source: DashboardSyncPayload = serde_json::from_value(json!({
            "id": "ops", "name": "Ops",
            "visible": {"a": true, "desk:a": false, "other:b": true},
            "layouts": {"mobile": {
                "order": ["a", "b", "desk:c", "other:d", "desk:a"],
                "sizes": {"a": {"height": 2}, "desk:a": {"height": 7}, "other:c": {"height": 4}}
            }}
        }))
        .unwrap();
        let desk = source.for_target("desk");
        assert_eq!(desk.visible, BTreeMap::from([("a".to_owned(), false)]));
        assert_eq!(desk.layouts["mobile"]["order"], json!(["c", "a", "b"]));
        assert_eq!(desk.layouts["mobile"]["sizes"], json!({"a":{"height":7}}));
        assert_eq!(
            source.for_target("other").layouts["mobile"]["order"],
            json!(["d", "a", "b"])
        );
        assert_eq!(
            source.for_target("new").layouts["mobile"]["sizes"],
            json!({"a":{"height":2}})
        );
    }

    #[test]
    fn sync_keeps_extensions_local_even_when_a_profile_is_reset() {
        let mut doc = DashboardDocument::default();
        let cards = installed(&["a", "b"]);
        let payload: DashboardSyncPayload = serde_json::from_value(json!({
            "id":"ops", "name":"Ops", "visible":{"a":true},
            "layouts":{"desktop":{
                "private":"source", "order":["a"],
                "sizes":{"a":{"height":3,"width":"full","secret":1}},
                "positions":{"a":{"x":1,"y":2,"secret":2}}
            }, "mobile":{}}
        }))
        .unwrap();
        let public = payload.for_target("desk");
        assert_eq!(
            public.layouts["desktop"],
            json!({
                "order":["a"], "sizes":{"a":{"height":3,"width":"full"}}, "positions":{"a":{"x":1,"y":2}}
            })
        );
        // Also exercise a mixed-version sender that did not strip its fields.
        let fresh = apply_synced_dashboard(&mut doc, payload.clone(), &cards).unwrap();
        assert_eq!(fresh.layouts, public.layouts);
        assert_eq!(doc.layouts["ops"], public.layouts);
        doc.dashboards[0].extra.insert("private".into(), json!(7));
        let local = doc.layouts.get_mut("ops").unwrap();
        local.get_mut("desktop").unwrap()["sizes"]["a"]["secret"] = json!(9);
        local.insert(
            "mobile".into(),
            json!({
                "private":42, "order":["b","a"],
                "positions":{"a":{"x":2,"y":4,"hint":8},"b":{"hint":1}}
            }),
        );
        let report = apply_synced_dashboard(&mut doc, payload.clone(), &cards).unwrap();
        assert_eq!(report.layouts, public.layouts);
        assert_eq!(doc.dashboards[0].extra["private"], 7);
        assert_eq!(doc.layouts["ops"]["desktop"]["sizes"]["a"]["secret"], 9);
        assert_eq!(
            doc.layouts["ops"]["mobile"],
            json!({"private":42,"positions":{"a":{"hint":8}}})
        );

        let other = DashboardSyncPayload {
            id: "other".into(),
            ..payload
        };
        apply_synced_dashboard(&mut doc, other, &cards).unwrap();
        assert!(doc.dashboards[0].extra.is_empty());
        assert_eq!(doc.layouts["other"], public.layouts);
        assert!(!doc.layouts.contains_key("ops"));
    }

    #[test]
    fn sync_refuses_oversize_extension_merge_without_mutating_the_document() {
        let mut doc = DashboardDocument::default();
        let cards = installed(&["a"]);
        let payload: DashboardSyncPayload = serde_json::from_value(json!({
            "id":"ops","name":"Ops","layouts":{"desktop":{"sizes":{"a":{"height":2}}}}
        }))
        .unwrap();
        apply_synced_dashboard(&mut doc, payload.clone(), &cards).unwrap();
        let profile = doc
            .layouts
            .get_mut("ops")
            .unwrap()
            .get_mut("desktop")
            .unwrap();
        *profile = json!({"private":"x".repeat(MAX_LAYOUT_BYTES - 20)});
        validate_layout("desktop", profile).unwrap();
        let before = serde_json::to_value(&doc).unwrap();
        let error = apply_synced_dashboard(&mut doc, payload, &cards).unwrap_err();
        assert_eq!(error, "layout is too large");
        assert_eq!(serde_json::to_value(&doc).unwrap(), before);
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

        let mut empty = DashboardDocument::default();
        let omitted = apply_synced_dashboard(&mut empty, payload.clone(), &HashSet::new()).unwrap();
        assert_eq!(omitted.omitted, ["hidden", "keep", "missing"]);
        assert!(empty.dashboards[0].visible.is_empty());
        assert_eq!(empty.layouts["ops"]["desktop"]["order"], json!([]));
        assert_eq!(empty.layouts["ops"]["desktop"]["positions"], json!({}));
        assert_eq!(empty.layouts["ops"]["mobile"]["sizes"], json!({}));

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
                    extra: BTreeMap::new(),
                },
                SharedDashboard {
                    id: "personal".to_string(),
                    name: "Personal".to_string(),
                    visible: BTreeMap::new(),
                    extra: BTreeMap::new(),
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

        let mut ambiguous = payload.clone();
        ambiguous.id = "personal".into();
        ambiguous.name = "DASHBOARD".into();
        let before = serde_json::to_value(&document).unwrap();
        let error =
            apply_synced_dashboard(&mut document, ambiguous, &installed(&["fresh"])).unwrap_err();
        assert!(error.contains("different dashboards"));
        assert_eq!(serde_json::to_value(&document).unwrap(), before);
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
