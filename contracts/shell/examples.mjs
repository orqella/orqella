// Synthetic wire examples. No bearer credentials or user-supplied data.
const revision = "12345678-0000-4000-8000-000000000001";
const digest = "a".repeat(64);
const pin = "studio\0sample";
const dashboard = { id: "work", name: "Work", visible: { sample: false, "studio:sample": true } };
const layout = { order: ["studio:sample", "sample"], columns: 2 };
const launch = { host: "demo.orqella.localhost", mount: "demo", node: "local", handoff: true };
const appDestination = { host: launch.host, mount: "demo", node: "local", title: "Demo",
  url: "http://demo.orqella.localhost:9477/", expected: { machine: "desk", binding: digest } };
const review = { node: "studio", review: digest };
const approvalReceipt = { installation: revision, id: revision, generation: revision, action: revision };
export const examples = {
  "approvals.review": [{ machine: "studio", destination: { kind: "module", id: "sample" }, device: revision, action: revision, label: "Editor" },
    { machine: "studio", destination: { kind: "module", id: "sample" }, label: "Editor" }],
  "approvals.commit": [{ review: revision, credential: "A".repeat(43) }, { review: revision, credential: "short" }],
  "approvals.revoke": [approvalReceipt, { id: revision }],
  "views.moduleEntry": [{ target: { node: "local", machine: "desk", module: "sample" }, path: "/" }, { path: "/" }],
  "views.moduleConsume": [{ target: { node: "local", machine: "desk", module: "sample" }, code: "synthetic" }, { code: "synthetic" }],
  "views.moduleRecovery": [{ target: { node: "local", machine: "desk", module: "sample" }, expected: { instance: revision, grants: {} } }, { target: { node: "local" } }],
  "views.signOut": [{}, { unexpected: true }],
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
  "apps.entry": [{ node: "local", mount: "demo", machine: "desk", path: "/" }, { node: "local", mount: "demo" }],
  "apps.consume": [{ code: "synthetic", node: "local", mount: "demo", machine: "desk" }, { code: "synthetic" }],
  "instances.resolve": [{ node: "local", module: "sample", action: "pick", instance: revision, grants: {} }, { action: "pick" }],
  "instances.access": [{ machine: "studio", module: "sample", action: "review" }, { machine: "studio", module: "sample", action: "save", members: {} }],
  "pages.access": [{ machine: "studio", node: "local", module: "example.probe" },
    { machine: "studio", node: "local", module: "example.probe", path: "/" }],
  "apps.handoff": [{ handoff_id: "fixture" }, { code: "fixture" }],
  "dashboards.access": [{ machine: "studio", dashboard: "work", review: true },
    { machine: "studio", dashboard: "work", approved: [] },
    { machine: "studio", dashboard: "work", approved: [digest], review: true }],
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
  "dashboards.sync": [{ revision: 1 }, { revision: -1 }],
  "dashboards.copy": [{ node: "studio", revision: 1, template: false, action: "preview" },
    { node: "studio", revision: 1, template: false, action: "replace" }],
  "dashboards.syncFleet": [{ revision: 1 }, {}],
  "nodes.launchTarget": [{ action: "wake", node: "studio", expected: "studio" }, { action: "wake", node: "studio" }],
  "modules.install": [{ index_id: "sample", index_version: "1.0.0" }, { url: null }],
  "modules.update": [{ allow_unsigned: false }, { allow_unsigned: "false" }],
  "modules.checkpoint": [{ message: "Before change" }, { message: null }],
  "builds.start": [{ prompt: "Build a clock" }, { prompt: "" }],
  "config.audit": [{ enabled: true }, { enabled: 1 }],
  "themes.generate": [{ theme_revision: revision, prompt: "Dark blue" }, { theme_revision: revision, prompt: " " }],
  "themes.draft": [{ theme_revision: revision, prompt: "Forest" }, { prompt: "Forest" }],
  "pairing.connect": [{ code: "synthetic", target_url: "https://studio.example", transport: "tailnet" }, { code: "synthetic" }],
};
examples["shell.apply"] = examples["daemon.applyNode"];
examples["daemon.applyFleet"] = examples["shell.applyFleet"];
examples["nodes.startBuild"] = examples["builds.start"];
for (const action of ["install", "update", "checkpoint"]) examples[`nodes.${action}`] = examples[`modules.${action}`];
for (const action of ["rpc", "lifecycle"]) examples[`modules.${action}`] = examples[`nodes.${action}`];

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
const manifest = { schema: 2, version: "1.0.0", tree_sha256: digest, entry: "index.html", api_min: "1.1", api_max: "1.1",
  product: { id: "org.example.atlas", name: "Atlas", profiles: ["core"], clients: ["browser"], adapter: 1, sdk: 1, broker: 1 },
  assets: [{ path: "index.html", size: 128, sha256: digest }] };
const check = { ok: true, available: true, review: digest, current: "1.0.0", latest: "1.1.0" };
const direct = { installed: true, enabled: true, running: true, serve_configured: true,
  serve_url: "https://studio.example:9443", peers: [], error: null };
export const responses = {
  "approvals.list": [{ approvals: [] }, { approvals: [{}] }],
  "approvals.review": [{ review: revision, action: revision, device: revision, machine: "studio",
    destination: { kind: "module", id: "sample" }, resource: { name: "Sample", permissions: ["storage"] }, expires_in_secs: 120 }, { review: revision }],
  "approvals.commit": [{ receipt: approvalReceipt }, { receipt: { id: revision } }],
  "approvals.revoke": [{ ok: true }, { ok: false }],
  "views.moduleEntry": [{ code: "synthetic", expires_in_secs: 30 }, { code: "synthetic" }],
  "views.moduleConsume": [{ path: "/?session=example", binding: { instance: revision, resume: null, version: "1.0.0", permissions: digest, grants: {} } }, { path: "/" }],
  "views.moduleRecovery": [{ owner: digest, binding: digest }, { owner: "invalid" }],
  "views.recoveryStatus": [{ owner: digest }, { owner: "invalid" }],
  "views.signOut": [{ ok: true }, { ok: false }],
  "apps.destination": [appDestination, { ...appDestination, expected: {} }],
  "apps.entry": [{ code: "synthetic", expires_in_secs: 30 }, { code: "synthetic" }],
  "apps.consume": [{ ...appDestination, path: "/work", handoff: "/login" }, { ...appDestination, expected: null }],
  "dashboards.copy": [{ destination: "studio", preview: true, name: "Work", saved: null, dropped: [],
    review: { destination: "studio", revision: 1, matching: [], omitted: [], cards: ["system"] } }, { preview: true }],
  "themes.preview": [{ id: "blue", css: ":root{}", scheme: "dark" }, { id: "blue" }],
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
  "pages.access": [{ code: "a".repeat(32), origin: `http://${"b".repeat(48)}.pages.orqella.invalid`, title: "Probe" },
    { code: "a".repeat(32), origin: "http://example.org", title: "Probe" }],
  "instances.resolve": [{ members: [] }, { result: "bad" }],
  "instances.access": [{ members: [], groups: [] }, { members: [] }],
  "builds.open": [{ ok: true, job: revision, session_id: "example", open }, { ok: true, job: revision, session_id: "example", open: { app: {} } }],
  "dashboards.list": [workspace, { ...workspace, version: 4 }, { ...workspace, layoutRevisions: { work: { desktop: -1 } } }],
  "dashboards.access": [{ title: "Work", limited: false, approved: [digest],
    cards: [{ key: "sample", name: "Probe", permissions: ["storage"] }] },
    { title: "Work", limited: false, approved: [digest], cards: [] }],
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
  "products.change": [{ ok: true, signed_out: true, reconnect_required: true }, { ok: true, signed_out: true }],
  "products.package": [{ installed: false, digest, manifest }, { installed: false, digest }],
  "products.publisher": [{ installed: false, digest, review: { revision, channel: examples["products.publisher"][0],
    manifest, signer: digest, below_previous_high: null } }, { installed: false, digest }],
  "products.update": [installation.update, { installed: true }],
  "shell.status": [{ revision, default: "embedded", configured_version: "1.0.0", launch: "embedded",
    active: info.shell, update: installation.update }, { active: info.shell }],
  "shell.check": [check, { ...check, review: "wrong" }],
  "shell.apply": [{ ok: true, id: "studio", node: "studio", action: "installed" }, { ok: true, node: "studio" }],
  "shell.fleet": [[{ ok: false, id: "studio", name: "Studio", error: "Offline" }], [{ ok: false }]],
  "daemon.check": [{ local: check, peers: [] }, { local: check }],
  "daemon.status": [{ status: "idle" }, { status: null }],
  "history.list": [{ audit_enabled: true, partial: false, truncated: false, events: [] }, { events: [] }],
  "system.get": [{ hostname: "studio", os: "linux", arch: "x86_64", uptime_secs: 10,
    cpu_percent: 2, memory_used: 8, memory_total: 16, processes: 3 }, { hostname: "studio" }],
  "nodes.launchTarget": [{ node: "studio", live: false }, { node: "studio" }],
  "nodes.wake": [{ ok: true, node: "studio", name: "Studio", online: false, sent: 1, tcp_targets: 1, tcp_connected: 0 },
    { ok: true, node: "studio" }],
  "directories.list": [{ path: "/", parent: null, home: "/example", entries: [] }, { path: "/" }],
  "catalog.list": [{ schema: 1, api_version: "1", platform: "linux", modules: [] }, { modules: [] }],
  "services.list": [[{ id: "demo", title: "Example", base_url: "http://localhost:80", host: launch.host, websocket: true }], [{}]],
  "peers.list": [[machine], [{ id: "studio" }]],
  "peers.sync": [{ ok: true, peer: "studio", module: "sample" }, { ok: true }],
  "modules.rpc": [{ ok: true, result: { id: "sample", name: "Probe", version: "1.0.0" } }, { ok: false, result: {} }],
  "modules.remove": [{ ok: true, kept_data: true }, { ok: true }],
  "modules.enable": [{ ok: true, sidecar_error: null }, { ok: true, sidecar_error: false }],
  "modules.disable": [{ ok: true }, { ok: false }],
  "modules.log": [{ module: "sample", text: "Started" }, { text: "Started" }],
  "modules.restart": [{ ok: true, sidecar: { state: "running" } }, { ok: true, sidecar: null }],
  "nodes.moduleAccess": [{ revision }, { revision: 1 }],
  "builds.start": [{ ok: true, job: { ...job, status: "running" } }, { ok: true, job: revision }],
  "builds.clear": [{ ok: true, removed: 2 }, { ok: true, removed: -1 }],
  "builds.get": [job, { ...job, status: null }],
  "builds.remove": [{ ok: true, removed: revision }, { ok: true, removed: 1 }],
  "nodes.workshopInfo": [{ protocol: 1, clear_finished: true, agent: "example", configured: true, available: true, viewer: false },
    { protocol: 1 }],
  "apps.status": [{ ok: true, id: "demo", title: "Demo", url: "https://demo.example", latency_ms: 3 }, { ok: true }],
  "apps.handoff": [{ delivered: false }, { delivered: 0 }],
  "config.audit": [{ ok: true, enabled: false }, { ok: true }],
  "config.theme": [{ ok: true, theme: "signal", theme_stamp: "1", theme_revision: revision }, { ok: true, theme: "signal" }],
  "themes.generate": [{ ok: true, job: { ...job, kind: "theme" }, theme_id: "blue", theme_name: "Blue" }, { ok: true, job }],
  "config.agentEdit": [{ ok: true, agent, agent_available: false }, { ok: true, agent }],
  "setup.opencode": [{ ok: true, opencode: {}, actions: [], warnings: [] }, { ok: true, actions: [] }],
  "pairing.list": [{ devices: [{ revision, machine_id: "studio", name: "Studio", current: true, kind: "desktop",
    transport: "tailnet", revoked: false }, { revision, machine_id: "tablet", name: "Tablet", current: false,
    kind: "desktop", transport: "direct", revoked: false, revocation_pending: "unsaved" }] }, { devices: [{}] }],
  "pairing.start": [{ code: "synthetic", expires_in_secs: 60, machine_id: "studio", name: "Studio" }, { code: "synthetic" }],
  "pairing.connect": [{ target: { machine_id: "studio", name: "Studio", url: "https://studio.example", transport: "tailnet" } }, { target: {} }],
  "pairing.revoke": [{ ok: true, machine_id: "studio", revision }, { ok: true, machine_id: "studio" }],
  "pairing.revokeAll": [{ ok: true, revoked: 2 }, { ok: true, revoked: -1 }],
  "tailnet.status": [direct, { ...direct, running: null }],
  "tailnet.disable": [{ ...direct, enabled: false, serve_configured: false }, { enabled: false }],
  "tailnet.peers": [[{ name: "Studio" }], ["Studio"]],
  "tailnet.identity": [{ source_ip: "100.64.0.1", serve_name: "Studio", serve_login: "example", identity: null }, { identity: null }],
  "keys.list": [[{ label: "Example", public_key: digest }], [{ label: "Example" }]],
  "audit.list": [{ enabled: true, events: [] }, { events: [] }],
};

// Explicit reuse: a new operation must opt into a reviewed example pair.
function sameReply(source, names) {
  for (const name of names.split(" ")) responses[name] = responses[source];
}
sameReply("shell.check", "shell.checkNode daemon.checkNode");
sameReply("shell.apply", "daemon.applyNode");
sameReply("shell.applyFleet", "daemon.applyFleet");
sameReply("shell.fleet", "daemon.fleet");
sameReply("dashboards.list", "dashboards.save dashboards.layout");
sameReply("dashboards.sync", "dashboards.syncRetry dashboards.syncFleet");
sameReply("themes.generate", "themes.draft");
sameReply("pins.list", "pins.save");
sameReply("recents.list", "recents.record recents.clear");
sameReply("nodes.list", "nodes.probe nodes.refresh");
sameReply("system.get", "nodes.system");
sameReply("directories.list", "nodes.directories");
sameReply("catalog.list", "nodes.catalog");
sameReply("nodes.modules", "modules.list");
sameReply("nodes.lifecycle", "modules.lifecycle");
sameReply("nodes.permissions.reviewed", "nodes.config.checked modules.import modules.install modules.update modules.checkpoint nodes.install nodes.update nodes.checkpoint");
for (const action of ["rpc", "remove", "enable", "disable", "log", "restart"]) sameReply(`modules.${action}`, `nodes.${action}`);
sameReply("modules.disable", "onboarding.complete");
sameReply("nodes.builds", "builds.list");
sameReply("builds.start", "nodes.startBuild builds.recover nodes.recoverBuild");
sameReply("builds.clear", "nodes.clearBuilds");
sameReply("builds.remove", "nodes.removeBuild");
sameReply("builds.open", "nodes.openBuild");
sameReply("builds.get", "themes.job");
sameReply("tailnet.status", "tailnet.enable");
