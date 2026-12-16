// Synthetic wire examples. No bearer credentials or user-supplied data.
const revision = "12345678-0000-4000-8000-000000000001";
const digest = "a".repeat(64);
const pin = "studio\0sample";
const dashboard = { id: "work", name: "Work", visible: { sample: false, "studio:sample": true } };
const layout = { order: ["studio:sample", "sample"], columns: 2 };
const launch = { host: "demo.orqella.localhost", mount: "demo", node: "local", handoff: true };
const review = { node: "studio", review: digest };
export const examples = {
  "products.publisher": [{ product: "org.example.atlas", repository: "example/atlas", key: digest }, { repository: "example/atlas" }],
  "products.update": [{ revision, apply_manifest: digest }, { revision, apply_manifest: digest, repair_generation: revision }],
  "products.change": [{ revision, change: { action: "rollback", key: digest, generation: revision } },
    { revision, change: { action: "rollback", key: digest } }],
  "nodes.permissions.reviewed": [{ permissions: ["storage"], permission_revision: digest }, { permissions: ["storage"] }],
  "nodes.config.checked": [{ config_revision: revision, changes: { compact: false, scale: 0 } }, { config_revision: revision, changes: {} }],
  "nodes.rpc": [{ method: "module.info", instance_id: revision }, { method: null }],
  "nodes.lifecycle": [{ action: "install", url: "https://example.org/sample", review_git: true, preview: true },
    { action: "replace" }, { action: "remove", id: "sample" }, { action: "update", id: "sample", review_git: true },
    { action: "install", path: "./sample", url: "https://example.org/sample", preview: true },
    { action: "restore", id: "sample", snapshot: "a", preview: true, confirmation: digest }],
  "nodes.workshop": [{ action: "apply", id: revision, digest }, { action: "apply", id: revision }],
  "apps.access": [launch, { ...launch, path: "/" }],
  "apps.handoff": [{ handoff_id: "fixture" }, { code: "fixture" }],
  "dashboards.save": [{ revision: 0, dashboards: [dashboard], initialLayouts: { work: { desktop: layout } } },
    { revision: 0, dashboards: [{ ...dashboard, visible: null }] },
    { revision: 0, dashboards: [dashboard, { ...dashboard, name: "Other" }] },
    { revision: 0, dashboards: [{ ...dashboard, id: ".." }] }],
  "dashboards.layout": [{ revision: 1, layout }, { revision: 1, layout: { columns: 49 } }],
  "dashboards.syncRetry": [{ revision: 1, retry: revision }, { revision: 1 }],
  "pins.save": [{ changes: { [pin]: null }, expected: { [pin]: revision } }, { changes: { sample: 0 }, expected: {} },
    { changes: { [pin]: 1 }, expected: { "other\0sample": revision } }],
  "recents.record": [{ kind: "module", node: "studio", id: "sample" }, { kind: "module", node: "studio", id: "sample", path: "/" }],
  "config.theme": [{ theme: "signal", theme_revision: revision }, { theme: "signal" }],
  "config.agentEdit": [{ revision: digest, changes: { timeout_secs: 90 } }, { revision: digest, changes: { timeout_secs: -1 } },
    { revision: digest, changes: { args: ["字".repeat(1366)] } }],
  "pairing.revoke": [{ revision, machine_id: "studio" }, { machine_id: "studio" }],
  "shell.applyFleet": [{ targets: [review] }, { targets: [review, review] },
    { targets: [review, { ...review, review: "b".repeat(64) }] }],
  "daemon.applyNode": [{ review: digest }, { confirm: true }],
};

const progress = { phase: "review", issue: "", agent: "example", name: "Probe", review: true,
  changes: { added: 1, modified: 0, deleted: 0, truncated: false } };
const job = { id: revision, kind: "module", status: "review", module_id: null, error: null,
  prompt: "Build a card", workspace: "/example", started_at: "2026-10-01T00:00:00.000Z", finished_at: null, progress };
const open = { module: "sample", node: "studio", path: "/", title: "Viewer" };
const tiny = { id: "sample", name: "Probe", version: "1.0.0", permissions: [], config_schema: { fields: [] },
  enabled: true, granted_permissions: [], pending_permissions: [], config: {}, config_revision: revision,
  grant_ids: {}, instance_id: revision };
const machine = { id: "studio", name: "Studio", local: false, online: false, wake: true };
const support = { api: "1.1", sdk: 1, broker: 1, dashboard_document: 3, features: ["modules.rpc"] };
const change = { id: "sample", action: "install", source: "local:sample", version: "1.0.0", previous_version: null,
  previous_source: null, customized: false, source_changed: false, signer_changed: false, git_signer: null,
  previous_signer: null, config_changes: { removed: [], reset: [], restored: [] }, added_permissions: [], removed_permissions: [],
  changed_files: ["index.html"], pending_permissions: [], publisher: null, digest, confirmation: digest, git_revision: null, rollback: null };
const session = { authenticated: false, privileged: false, dashboard: true, tailnet: false, reconnect_required: false, session_revision: null };
const workspace = { version: 3, revision: 1, initialized: true, dashboards: [dashboard],
  layouts: { work: { desktop: layout } }, layoutRevisions: { work: { desktop: 1 } }, layoutsInitialized: true };
const installation = { key: digest, pinned: false, revoked: false, check_when_inactive: false, auto_apply: false,
  known_good: null, highest_installed: null, update: { checked_at: null, latest: null, update_available: false, error: null }, releases: [] };
const registry = { revision, hub: "studio", default: "embedded", overrides: true, development: false,
  background_checks: true, development_error: null, embedded_version: "1.0.0", official_key: null, products: [installation] };
const agent = { preset: "custom", command: "agent", args: [], env: {}, timeout_secs: 0, revision: digest,
  viewer: { kind: "module", module: "sample", mount: "", path: "/", url: "", title: "Viewer" } };
const config = { theme: "signal", machine_id: "studio", agent, audit: { enabled: true }, agent_presets: [] };
const info = { name: "Orqella", version: "1.0.0", api_version: "1.1", api: { current: "1.1", min: "1.1" },
  sdk_protocol: 1, broker_protocol: 1, dashboard_document: { current: 3, min: 3 },
  shell: { source: "embedded", version: "1.0.0", bundled_version: "1.0.0", compatible: true, path: null, product: null,
    api_min: "1.1", api_max: "1.1", tree_sha256: null },
  platform: { adapter: 1, bundle_schema: 2, local: support, features: ["targets.capabilities"], profiles: ["core"] },
  capabilities: [], node: { id: "local", name: "Studio", dashboard: true, origin: "http://localhost:9477" },
  config, agent_available: false, onboarding: { completed: true }, themes: [], theme_stamp: "0", theme_revision: revision };
const portable = { profiles: { desktop: { order: ["sample"], sizes: {}, positions: {}, columns: 2, fullWidth: [] },
  mobile: { order: ["sample"], sizes: {} } } };
const recipe = { format: "orqella.dashboard-recipe", version: 1, machines: [{ modules: [{ id: "sample", version: "1.0.0" }] }], layout: portable };
export const documents = {
  Recipe: [recipe, { ...recipe, hub: "studio" }, { ...recipe, machines: [{ modules: [{ id: "studio:sample" }] }] },
    { ...recipe, machines: [{ modules: [{ id: "sample", version: "1.0.0+private" }] }] }],
  Destination: [open, {}, { ...open, path: "//example.org" }, { ...open, external: true, url: "https://example.org" }],
};
export const responses = {
  "session.status": [session, { ...session, privileged: null }],
  "hub.info": [info, { ...info, platform: {} }],
  "config.get": [config, { ...config, agent: { ...agent, revision: null } }],
  "nodes.list": [[machine], [{ ...machine, online: "yes" }], [machine, { ...machine, name: "Alias" }]],
  "nodes.capabilities": [{ node: "studio", state: "known", support }, { node: "studio", state: "unknown", support }],
  "nodes.modules": [[tiny], [{ ...tiny, config: { compact: null } }]],
  "modules.detail": [{ ...tiny, manifest: tiny, sidecar_running: false, signature: {} }, tiny],
  "nodes.permissions.reviewed": [{ ok: true, module: tiny }, { ok: true }],
  "themes.status": [{ theme: "signal", theme_stamp: "0", theme_revision: revision }, { theme: "signal" }],
  "apps.access": [{ code: "synthetic", origin: "https://app.example.org", expires_in_secs: 15, handoff_id: null },
    { code: "", origin: "https://app.example.org", expires_in_secs: 0, handoff_id: null }],
  "builds.open": [{ ok: true, job: revision, session_id: "example", open }, { ok: true, job: revision, session_id: "example", open: { app: {} } }],
  "dashboards.list": [workspace, { ...workspace, version: 4 }, { ...workspace, layoutRevisions: { work: { desktop: -1 } } }],
  "pins.list": [{ pins: { [pin]: 1 }, revision, patch: true, conflicts: [] }, { pins: { sample: 1 }, revision, patch: true, conflicts: [] }],
  "recents.list": [{ recent: [{ kind: "module", node: "studio", id: "sample", at: 1 }] }, { recent: [{ kind: "url" }] }],
  "dashboards.sync": [{ local: { id: "local", name: "Here", ok: true }, peers: [{ id: "studio", name: "Studio", ok: false, error: "Offline" }],
    revision: 1, retry: revision }, { local: null, peers: [], revision: 1, retry: null }],
  "nodes.lifecycle": [{ plan: change }, { plan: { ...change, confirmation: "" } }, { plan: { ...change, publisher: { signed: false, trusted: true } } }],
  "nodes.builds": [[job], [{ ...job, progress: {} }]],
  "nodes.changes": [{ digest, comparison: progress.changes, previous_permissions: [], manifest: null },
    { digest, comparison: { ...progress.changes, added: -1 }, previous_permissions: [], manifest: null }],
  "nodes.workshop": [{ ok: true, job }, { ok: true, removed: "all" }],
  "shell.applyFleet": [{ local: null, peers: [{ ok: true, action: "skipped", reason: "unsupported_peer", node: "studio", id: "studio" }] },
    { local: null, peers: [{ ok: true }] }],
  "products.list": [registry, { ...registry, products: [{ ...installation, pinned: null }] }],
};
