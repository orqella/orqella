// Public wire projections, not persistence types. Readers must tolerate extra
// fields. Writers have a closed vocabulary except for extensible documents.
const string = { type: "string" }, bool = { type: "boolean" }, number = { type: "number" };
const integer = (minimum = 0, maximum = Number.MAX_SAFE_INTEGER) => ({ type: "integer", minimum, maximum });
const count = integer(), id = { ...string, minLength: 1 };
const literal = value => ({ const: value });
const choice = (...values) => ({ enum: values });
const union = (...anyOf) => ({ anyOf });
const nullable = schema => union(schema, literal(null));
const array = (items, bounds = {}) => ({ type: "array", items, ...bounds });
const distinct = (items, key = "id", bounds = {}) => array(items, { "x-unique-by": key, ...bounds });
const bytes = (schema, max) => ({ ...schema, "x-max-utf8-bytes": max });
const strings = array(string);
const map = (additionalProperties, bounds = {}) => ({ type: "object", additionalProperties, ...bounds });
const record = map({});
const row = (required, optional = {}) => ({
  type: "object", required: Object.keys(required), properties: { ...required, ...optional },
});
const input = (...args) => ({ ...row(...args), additionalProperties: false });
const ref = name => ({ $ref: `#/components/schemas/${name}` });
const digest = ref("Digest"), uuid = ref("Revision"), ok = literal(true);
const timestamp = { ...integer(1), description: "Milliseconds since the Unix epoch." };
const instant = { ...string, format: "date-time", description: "UTC RFC 3339, normally millisecond precision." };
const moduleId = { ...id, pattern: "^[A-Za-z0-9][A-Za-z0-9._-]{0,95}$" };
const permissions = array(id, { uniqueItems: true });
const setting = union(string, number, bool);
const card = { ...id, maxLength: 200 };
const visibility = map(bool, { maxProperties: 512, propertyNames: card });
const dashboard = { id: { ...id, maxLength: 80, pattern: "^(?!\\.{1,2}$)[A-Za-z0-9._-]+$" },
  name: { ...id, maxLength: 60, pattern: "\\S" } };
const profiles = schema => map(input({}, { desktop: schema, mobile: schema }));
const pinMap = (schema, maxProperties = 1024) => map(schema, {
  maxProperties, propertyNames: { ...string, maxLength: 240,
    pattern: "^[^\\u0000-\\u001f\\u007f-\\u009f]+\\u0000[^\\u0000-\\u001f\\u007f-\\u009f]+$" },
});
const destination = { kind: choice("module", "dashboard", "build"), node: id, id };
const agent = {
  preset: string, command: string, args: array(string, { maxItems: 64 }),
  env: map(string, { maxProperties: 64 }), timeout_secs: integer(0, 86400),
};
const viewer = { kind: string, module: string, mount: string, path: string, url: string, title: string };
const moduleFields = { id: moduleId, name: string, version: id, permissions: strings };
const operationFields = map(choice("string","boolean","number"), { maxProperties: 32 });
const manifestFields = {
  instances: row({ navigation: literal(1), exports: distinct(row({
    name: id, kind: choice("query","action"), input: operationFields, output: operationFields,
  }), "name", { maxItems: 16 }) }),
  api_version: string, description: string, icon: nullable(string), node_scope: string, surface: string,
  has_page: bool, has_overview: bool, has_settings: bool, overview_default: bool, page_default: bool,
  overview_width: integer(1, 12), overview_height: integer(1, 24), frame_origins: strings,
  dependencies: array(row({ id: moduleId, optional: bool, reason: string })),
  backend: string, backend_supported: bool, backend_platform: string, backend_platforms: strings,
  backend_sandbox: nullable(bool), backend_network: bool, backend_command: strings, backend_read_paths: strings,
  mcp: row({ enabled: bool, tools: array(row({ name: id, description: string, input_schema: string,
    path: string, mutating: bool }, { title: nullable(string) })) }),
};
const installed = {
  enabled: bool, granted_permissions: strings, pending_permissions: strings,
  config_schema: row({ fields: array(row({ key: id, type: id }, { label: string, default: setting,
    help: nullable(string), min: nullable(number), max: nullable(number), step: nullable(number),
    options: array(row({ value: string, label: string })) })) }),
  config: map(setting),
};
const sidecar = row({ state: id, attempts: count, last_error: string, next_retry_in_secs: count });
const configChanges = row({ removed: strings, reset: strings, restored: strings });
const revisions = { config_revision: uuid, grant_ids: map(uuid), instance_id: nullable(uuid) };
const install = { path: string, url: string, branch: string, allow_unsigned: bool, index_id: string, index_version: string };
const job = ref("Job"), started = row({ ok, job }, { open: ref("Destination"), open_error: string });
const cleared = row({ ok, removed: count });
const theme = { theme: id, theme_stamp: string, theme_revision: uuid };
const machine = { id, name: string, online: bool };
const access = { host: id, mount: id, node: id };
const channel = ref("Channel");
const release = { product: ref("Product"), version: id };
const support = ref("Support");
const action = (name, fields, optional) => input({ action: literal(name), ...fields }, optional);
const snapshot = row({ id: moduleId, snapshot: id, at: instant, source: string, version: id, digest: string }, { git_signer: nullable(string) });
const reviewed = (name, fields, optional = {}, git = false) => [
  action(name, { ...fields, preview: ok }, optional),
  action(name, { ...fields, confirmation: digest }, { ...optional, preview: literal(false),
    ...(git ? { approve_once: { ...string, pattern: "^(unsigned|ml-dsa-65:[a-f0-9]{64})$" } } : {}) }),
];
const snapshotKey = { id: moduleId, snapshot: id, source: id };
const order = array(moduleId, { maxItems: 512, uniqueItems: true });
const geometry = item => map(item, { propertyNames: moduleId, maxProperties: 512 });
const height = integer(1, 24);
const recipeVersion = { ...id, maxLength: 64,
  pattern: "^[vV]?[0-9]+(?:\\.[0-9]+){0,2}(?:-(?:[aA][lL][pP][hH][aA]|[bB][eE][tT][aA]|[rR][cC]|[dD][eE][vV]|[pP][rR][eE][vV][iI][eE][wW])[.-]?[0-9]*)?$" };
const webUrl = { ...id, pattern: "^https?://" };
const appPath = { ...id, pattern: "^/(?!/)[^\\\\\\x00-\\x1f]*$" };

export const schemas = {
  Digest: { ...string, pattern: "^[a-f0-9]{64}$" },
  Revision: { ...string, pattern: "^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$" },
  ErrorCode: { ...id, pattern: "^[a-z][a-z0-9_]{0,63}$", description:
    "Open vocabulary. See WIRE.md for stable review, authorization, target and protocol errors." },
  Failure: union(string, row({ error: string }, { code: ref("ErrorCode"), ok: literal(false), node: id, details: record })),
  SessionStatus: row({ authenticated: bool, privileged: bool, dashboard: bool, tailnet: bool, reconnect_required: bool, session_revision: nullable(digest) }),
  Support: row({ api: id, sdk: count, broker: count, dashboard_document: count, features: strings }),
  TargetSupport: union(row({ state: literal("known"), node: id, support }), row({ state: literal("unknown"), node: id, support: literal(null) })),
  Machine: row({ ...machine, local: bool }, { access_denied: bool, wake: bool, latency_ms: nullable(count), error: nullable(string) }),
  Agent: row({ ...agent, revision: id, viewer: row(viewer) }, { resolved_viewer: nullable(record) }),
  Configuration: row({ theme: id, machine_id: id, agent: ref("Agent"), audit: row({ enabled: bool }), agent_presets: array(row({ id, name: string })) }, {
    port: integer(0, 65535), bind: string, dashboard: bool, allow_remote: bool, canonical_host: string, origin: string,
    proxy: array(row({ id, title: string, base_url: string, host: nullable(string), websocket: bool, frame: bool, rewrite_origin: bool })),
    peers: array(row({ id, machine_id: id, name: string, transport: string, priority: number })),
    sidecar: row({ sandbox: bool, max_memory_mb: count }), onboarding: row({ completed: bool }),
    update: row({ repository: string, public_key: string }),
    shell: row({ repository: string, public_key: string, auto_check: bool, auto_apply: bool }),
    tailnet: row({ enabled: bool, serve_port: integer(0, 65535), auto_serve: bool, browser_control: bool, browser_users: strings, fleet: bool }),
    mcp: row({ enabled: bool, profile: string }),
  }),
  Product: row({ id, name: id, profiles: strings, clients: strings, adapter: count, sdk: count, broker: count }),
  ShellStatus: row({ source: id, version: string, bundled_version: string, compatible: bool, path: nullable(string),
    product: nullable(ref("Product")), api_min: id, api_max: id, tree_sha256: nullable(digest) }),
  HubInfo: row({
    name: id, version: id, api_version: id, api: row({ current: id, min: id }),
    sdk_protocol: count, broker_protocol: count, dashboard_document: row({ current: count, min: count }),
    shell: ref("ShellStatus"), platform: row({ adapter: count, bundle_schema: count, local: support, features: strings, profiles: strings }),
    capabilities: strings, node: row({ id: literal("local"), name: string, dashboard: bool, origin: string }),
    config: ref("Configuration"), agent_available: bool, onboarding: row({ completed: bool }),
    themes: array(row({ id, name: string, color_scheme: string })), theme_stamp: string, theme_revision: uuid,
  }, {
    last_backup: nullable(row({ machine_id: id, verified_at: instant, files: count,
      shell_omissions: count, has_dashboards: bool, has_state: bool })),
  }),
  Metrics: row({ hostname: string, os: string, arch: string, uptime_secs: count, cpu_percent: number,
    memory_used: count, memory_total: count, processes: count }),
  Directories: row({ path: string, parent: nullable(string), home: string, entries: array(row({ name: string, path: string })) }),
  Module: row({ ...moduleFields, ...installed }, {
    ...manifestFields, ...revisions, permission_revision: id, access_revision: uuid, resume_id: digest, recovery_id: digest, remote_node: id,
    ws_token: nullable(string), browser_origin_id: id, sidecar, source: string, installed_at: instant,
    backend_sandbox_effective: bool, git_signer: nullable(string), instance_signer: id, config_changes: configChanges,
    permission_changes: row({ added: strings, removed: strings, backend_policy_changed: bool }),
    git: row({ is_repo: bool, repository: nullable(string), repository_name: nullable(string), branch: nullable(string),
      commit: nullable(string), commit_short: nullable(string), dirty: bool, upstream: nullable(string), ahead: count, behind: count }),
  }),
  ModuleDetail: row({ ...installed, ...revisions, manifest: row(moduleFields, manifestFields), sidecar_running: bool, signature: record },
    { config_changes: configChanges, sidecar, ws_token: nullable(string) }),
  ModuleSaved: row({ ok, module: ref("Module") }, { sidecar_error: nullable(string) }),
  PermissionEdit: input({ permission_revision: id, permissions }, { sandbox_acknowledged: bool }),
  ConfigEdit: input({ config_revision: uuid, changes: map(setting, { minProperties: 1 }) }),
  RpcCall: input({ method: id }, { params: {}, instance_id: uuid, grant_ids: map(uuid) }),
  RpcReply: union(row({ ok, result: {} }), row({ ok: literal(false), error: string }, { code: ref("ErrorCode") })),
  Lifecycle: union(
    action("history", {}), action("delete_data", snapshotKey),
    action("restore_data", { ...snapshotKey, target_source: id, config_revision: uuid }),
    action("remove", { id: moduleId, config_revision: uuid }),
    ...reviewed("install", { path: id }),
    ...reviewed("install", { index_id: moduleId }, { index_version: string }),
    ...reviewed("install", { url: id, review_git: ok }, { branch: string }, true),
    ...reviewed("update", { id: moduleId, review_git: ok }, { index_version: string }, true),
    ...reviewed("restore", { id: moduleId, snapshot: id }),
  ),
  GitPublisher: union(
    row({ signed: literal(false), trusted: literal(false), fingerprint: literal(null), public_key: literal(null) }),
    row({ signed: ok, trusted: bool, fingerprint: { ...id, pattern: "^ml-dsa-65:[a-f0-9]{64}$" }, public_key: { ...id, pattern: "^[a-f0-9]{3904}$" } }),
  ),
  ConfigChanges: row({ removed: strings, reset: strings, restored: strings }),
  ChangePlan: row({
    id, action: id, source: string, version: id, previous_version: nullable(string), previous_source: nullable(string),
    customized: bool, source_changed: bool, signer_changed: bool, git_signer: nullable(string), previous_signer: nullable(string),
    config_changes: ref("ConfigChanges"), added_permissions: strings, removed_permissions: strings, changed_files: strings,
    pending_permissions: strings, publisher: nullable(ref("GitPublisher")), digest, confirmation: digest,
    git_revision: nullable({ ...id, pattern: "^[a-f0-9]{40}(?:[a-f0-9]{24})?$" }), rollback: nullable(string),
  }, { shared_files: strings }),
  LifecycleReply: union(row({ plan: ref("ChangePlan") }), row({ code: array(snapshot), retained: array(snapshot) }),
    row({ ok }, { module: ref("Module"), sidecar_error: nullable(string), kept_data: bool })),
  Dashboard: row({ ...dashboard, visible: visibility }),
  RecipeLayout: input({ profiles: input({
    desktop: input({ columns: integer(1, 12), order, fullWidth: order,
      sizes: geometry({ ...input({}, { width: integer(0, 12), height }), minProperties: 1 }),
      positions: geometry(input({ x: integer(0, 11), y: integer(0, 199) })) }),
    mobile: input({ order, sizes: geometry(input({ height })) }),
  }) }),
  Recipe: { ...input({ format: literal("orqella.dashboard-recipe"), version: literal(1),
    machines: array(input({ modules: array(input({ id: moduleId }, { version: nullable(recipeVersion) }),
      { minItems: 1, maxItems: 512, "x-unique-by": "id" }) }, { layout: ref("RecipeLayout") }),
    { minItems: 1, maxItems: 512 }), layout: ref("RecipeLayout") }, { order: input({
      desktop: array(integer(0, 511), { maxItems: 512, uniqueItems: true }),
      mobile: array(integer(0, 511), { maxItems: 512, uniqueItems: true }),
    }) }),
    description: "Portable export, at most 512 KiB and 512 cards total. Anonymous slots, distinct bare IDs per slot. No private extensions." },
  Layout: row({}, {
    columns: integer(1, 48), order: array(card, { maxItems: 4096 }), fullWidth: array(card, { maxItems: 4096 }),
    sizes: map(row({}, { width: union(number, literal("full")), height: number }), { propertyNames: card, maxProperties: 4096 }),
    positions: map(row({}, { x: number, y: number }), { propertyNames: card, maxProperties: 4096 }),
  }),
  Workspace: row({ version: literal(3), revision: count, initialized: bool, dashboards: distinct(ref("Dashboard"), "id", { maxItems: 50 }),
    layouts: profiles(ref("Layout")), layoutRevisions: profiles(count), layoutsInitialized: bool }),
  Definitions: input({ revision: count, dashboards: distinct(row(dashboard, { visible: visibility }), "id", { maxItems: 50 }) },
    { initialLayouts: profiles(ref("Layout")) }),
  PinEdit: { ...input({ changes: pinMap(nullable(timestamp)), expected: pinMap(nullable(uuid)) }), "x-same-keys": ["changes", "expected"] },
  PinSnapshot: row({ pins: pinMap(timestamp, 512), patch: ok, revision: uuid, conflicts: strings }),
  Recents: row({ recent: array(row({ ...destination, at: timestamp }), { maxItems: 20 }) }),
  SyncResult: row({ id, name: string, ok: bool }, { omitted: strings, error: nullable(string) }),
  SyncReport: row({ local: ref("SyncResult"), peers: distinct(ref("SyncResult")), revision: count, retry: nullable(uuid) }),
  Comparison: row({ added: count, modified: count, deleted: count, truncated: bool }, {
    files: array(row({ path: id, kind: choice("added", "modified", "deleted"), before: nullable(string),
      after: nullable(string), omitted: bool }), { maxItems: 250,
      description: "Preview text only: 128 KiB per side, 512 KiB total. Omitted content still contributes to the digest." }),
  }),
  Progress: row({ phase: string, issue: string, agent: string, name: string, review: bool, changes: nullable(ref("Comparison")) }),
  Job: row({ id, kind: id, status: id, module_id: nullable(string), error: nullable(string), started_at: instant,
    finished_at: nullable(instant), progress: ref("Progress"), prompt: string, workspace: string },
  { installed: bool, recovered: bool, session_id: string, can_recover: bool, installed_path: nullable(string),
    base_digest: digest, theme: row({ id, selection: nullable(choice("applied", "superseded", "save_failed", "saved")) }) }),
  Workshop: union(
    action("start", { prompt: id, review: bool }, { module_id: nullable(id), from_job: nullable(id) }),
    action("apply", { id, digest }), action("validate", { id }), action("clear_finished", { ids: array(id, { uniqueItems: true }) }),
  ),
  AppDestination: row({ ...access, title: string, url: webUrl, path: union(appPath, literal("")),
    path_template: union(appPath, literal("")), handoff: union(appPath, literal("")) }, { remote: bool }),
  Destination: { oneOf: [
    row({ module: moduleId, node: id, path: appPath, title: string }),
    row({ app: ref("AppDestination") }),
    row({ external: ok, url: webUrl }),
  ] },
  AppLaunch: input(access, { handoff: bool, expected: input({ machine: moduleId, binding: digest }) }),
  BoundAppDestination: row({ ...access, url: id, title: string, expected: input({ machine: moduleId, binding: digest }) },
    { path: string, handoff: string }),
  AppAccess: row({ code: id, origin: id, expires_in_secs: integer(1), handoff_id: nullable(id) }),
  Wake: row({ ok, node: id, online: bool, name: string, sent: count, tcp_targets: count, tcp_connected: count }),
  Device: row({ revision: uuid, machine_id: id, name: string, current: bool, kind: string, transport: string, revoked: bool },
    { revocation_pending: choice("cleanup", "unsaved") }),
  Direct: row({ enabled: bool, installed: bool, running: bool, serve_configured: bool, serve_url: string, peers: array(record), error: nullable(string) }),
  Channel: input({ product: id, repository: id, key: id }),
  ConnectReport: row({ suite: integer(1), product_id: id, version: id, tree_sha256: digest,
    status: choice("passed", "failed"), checks: array(id, { maxItems: 32 }) }),
  Manifest: row({ ...release, schema: literal(2), tree_sha256: digest, entry: literal("index.html"),
    api_min: id, api_max: id, assets: distinct(row({ path: bytes(id, 512), size: integer(0, 16777216), sha256: digest }),
      "path", { minItems: 1, maxItems: 1024 }) }, { connect_report: ref("ConnectReport") }),
  PublisherReceipt: row({ installed: bool, digest, review: row({ revision: uuid, channel, manifest: ref("Manifest"),
    signer: string, below_previous_high: nullable(string) }, { connect_attested: bool }) }),
  PackageReceipt: union(row({ installed: literal(false), digest, manifest: ref("Manifest") },
    { connect_attested: bool }), row({ installed: ok, digest })),
  ShellUpdate: row({ checked_at: nullable(string), latest: nullable(string), update_available: bool, error: nullable(string) },
    { manifest_sha256: digest, below_previous_high: id }),
  Installation: row({ key: id, pinned: bool, revoked: bool, check_when_inactive: bool, auto_apply: bool, known_good: nullable(uuid),
    highest_installed: nullable(string), update: ref("ShellUpdate"),
    releases: array(row({ ...release, generation: uuid, digest, approved: bool, compatible: bool },
      { connect_attested: bool, connect_report: nullable(ref("ConnectReport")) })) }),
  Registry: row({ revision: uuid, hub: id, default: id, overrides: bool, development: bool, background_checks: bool,
    development_error: nullable(string), embedded_version: id, official_key: nullable(id), products: distinct(ref("Installation"), "key") },
    { history_state: choice("intact", "pending", "acknowledged"), review_official: nullable(channel) }),
  Selection: input({ revision: uuid, change: union(
    input({ action: literal("acknowledge_history_loss") }),
    input({ action: choice("select", "revoke", "remove"), key: id }),
    input({ action: choice("overrides", "development"), enabled: bool }),
    input({ action: choice("check_when_inactive", "auto_apply", "pin"), key: id, enabled: bool }),
    input({ action: choice("confirm", "rollback"), key: id, generation: uuid }),
    input({ action: literal("approve"), key: id, generation: uuid }, { reviewed_connect: digest }),
  ) }),
  FleetReview: input({ targets: distinct(input({ node: id, review: digest }), "node", { minItems: 1, maxItems: 256, uniqueItems: true }) }),
  UpdateResult: row({ ok: bool, id, node: id, action: id }, { review: digest, reason: string, error: string }),
  FleetResult: row({ local: nullable(ref("UpdateResult")), peers: distinct(ref("UpdateResult"), "node") }),
  UpdateCheck: row({ ok: bool }, { review: nullable(digest), latest: nullable(string), current: string, available: bool,
    reason: string, action: string, error: string, below_previous_high: nullable(string) }),
  PeerReport: row({ ok: bool, id, name: string }, { result: record, status: record, error: string }),
};

// Every dashboard operation must opt into a body shape, including no body.
// Binary content types and limits are carried by the operation, not JSON.
export const wire = new Map();
function bind(ids, result, body = null, feature) {
  for (const name of ids.split(" ")) {
    if (wire.has(name)) throw new Error(`Duplicate contract for ${name}`);
    wire.set(name, { result, body, feature });
  }
}
const success = row({ ok }), binary = { type: "string", format: "binary" };
const machines = distinct(ref("Machine")), saved = ref("ModuleSaved");
bind("hub.info", ref("HubInfo"));
bind("products.list", ref("Registry"), null, "shell.products");
bind("products.change", union(ref("Registry"), row({ ok, signed_out: ok, reconnect_required: bool })), ref("Selection"), "shell.products");
bind("products.publisher", ref("PublisherReceipt"), channel, "shell.products");
bind("products.package", ref("PackageReceipt"), binary, "shell.products");
bind("products.update", union(ref("ShellUpdate"), row({ installed: ok, version: id })),
  union(input({ revision: uuid }), input({ revision: uuid, apply_manifest: digest }), input({ revision: uuid, repair_generation: uuid })), "shell.product-updates");
bind("shell.status", row({ revision: uuid, default: id, configured_version: id, launch: id, active: ref("ShellStatus"), update: ref("ShellUpdate") }));
bind("shell.check", ref("UpdateCheck"));
bind("shell.checkNode daemon.checkNode", union(ref("UpdateCheck"), ref("PeerReport")), null, "updates.reviewed");
bind("shell.applyFleet daemon.applyFleet", ref("FleetResult"), ref("FleetReview"), "updates.reviewed");
bind("shell.apply daemon.applyNode", ref("UpdateResult"), input({ review: digest }), "updates.reviewed");
bind("shell.fleet daemon.fleet", array(ref("PeerReport")));
bind("daemon.check", row({ local: ref("UpdateCheck"), peers: array(ref("PeerReport")) }));
bind("daemon.status", row({ status: string }, { phase: string, review: digest, version: string, running_version: id, machine_id: id }));
bind("dashboards.list", ref("Workspace"));
bind("dashboards.save", ref("Workspace"), ref("Definitions"));
bind("dashboards.layout", ref("Workspace"), input({ revision: count, layout: ref("Layout") }), "dashboards.layouts");
bind("dashboards.sync", ref("SyncReport"), input({ revision: count }), "dashboards.sync.checked");
const copyReview = input({ destination: id, revision: count, matching: strings, omitted: strings, cards: strings });
bind("dashboards.copy", row({ destination: id, preview: bool, review: copyReview, name: id, saved: nullable(id), dropped: strings }),
  input({ node: id, revision: count, template: bool, action: union(literal("preview"),
    input({ create: input({ review: copyReview }) }), input({ replace: input({ review: copyReview }) })) }), "dashboards.copy.review");
bind("dashboards.syncFleet", ref("SyncReport"), input({ revision: count }), "dashboards.sync.fleet");
bind("dashboards.syncRetry", ref("SyncReport"), input({ revision: count, retry: uuid }), "dashboards.sync.retry");
bind("pins.list", ref("PinSnapshot"), null, "ecosystem.pins");
bind("pins.save", ref("PinSnapshot"), ref("PinEdit"), "ecosystem.pins");
bind("recents.list recents.clear", ref("Recents"), null, "dashboards.recents");
bind("recents.record", ref("Recents"), input(destination), "dashboards.recents");
bind("history.list", row({ audit_enabled: bool, partial: bool, truncated: bool,
  events: array(row({ at: string, action: id, module: nullable(string), source: id, initiator: nullable(string), detail: string }), { maxItems: 200 }) }));
bind("system.get nodes.system", ref("Metrics"));
bind("nodes.list nodes.probe nodes.refresh", machines);
bind("nodes.launchTarget", union(row({ node: id, live: bool }), ref("Wake")),
  union(input({ action: choice("resolve", "prepare_wake"), node: id }), action("wake", { node: id, expected: id })), "modules.launch-target");
bind("nodes.wake", ref("Wake"), null, "targets.wake.verified");
bind("nodes.capabilities", ref("TargetSupport"), null, "targets.capabilities");
bind("directories.list nodes.directories", ref("Directories"), null, "fs.dirs");
bind("catalog.list nodes.catalog", row({ schema: count, api_version: string, platform: string, modules: array(row({ id, name: string, description: string })) }));
bind("services.list", array(row({ id, title: string, base_url: string, host: nullable(string), websocket: bool })));
bind("peers.list", array(row(machine, { transports: strings, active_transport: nullable(string) })));
bind("peers.sync", row({ ok, peer: id, module: id }));
bind("modules.list nodes.modules", distinct(ref("Module")));
bind("modules.detail", ref("ModuleDetail"));
bind("modules.rpc nodes.rpc", ref("RpcReply"), ref("RpcCall"), "modules.rpc");
bind("modules.lifecycle nodes.lifecycle", ref("LifecycleReply"), ref("Lifecycle"), "modules.lifecycle");
bind("modules.install nodes.install", saved, input({}, install));
bind("modules.import", saved, binary);
bind("modules.export nodes.export downloads.bare downloads.file nodes.download", binary);
bind("modules.remove nodes.remove", row({ ok, kept_data: bool }));
bind("modules.enable nodes.enable", row({ ok }, { sidecar_error: nullable(string) }));
bind("modules.disable nodes.disable onboarding.complete", success);
bind("modules.log nodes.log", row({ module: id, text: string }));
bind("modules.restart nodes.restart", row({ ok, sidecar: record }));
bind("modules.update nodes.update", saved, input({}, { allow_unsigned: bool }));
bind("modules.checkpoint nodes.checkpoint", saved, input({}, { message: string }));
bind("nodes.moduleAccess", row({ revision: uuid }), null, "modules.permissions.watch");
bind("nodes.permissions.reviewed", saved, ref("PermissionEdit"), "modules.permissions.reviewed");
bind("nodes.config.checked", saved, ref("ConfigEdit"), "modules.config.checked");
bind("builds.list nodes.builds", array(job));
bind("builds.start nodes.startBuild", started, input({ prompt: id }, { module_id: nullable(id) }));
bind("builds.clear nodes.clearBuilds", cleared);
bind("builds.get themes.job", job);
bind("builds.remove nodes.removeBuild", row({ ok, removed: id }));
bind("builds.recover nodes.recoverBuild", started);
bind("builds.open nodes.openBuild", row({ ok, job: id, session_id: id, open: ref("Destination") }));
bind("nodes.changes", row({ digest, comparison: ref("Comparison"), manifest: nullable(row(moduleFields)), previous_permissions: strings }));
bind("nodes.workshopInfo", row({ protocol: literal(1), clear_finished: bool, agent: string, configured: bool, available: bool, viewer: bool }), null, "build.workshop");
bind("nodes.workshop", union(started, cleared), ref("Workshop"), "build.workshop");
bind("apps.status", row({ ok: bool, id, title: string, url: string, latency_ms: count }));
bind("apps.access", ref("AppAccess"), ref("AppLaunch"), "apps.access");
bind("apps.destination", ref("BoundAppDestination"), null, "apps.destinations.v1");
bind("apps.entry", row({ code: id, expires_in_secs: integer(1) }),
  input({ node: moduleId, mount: moduleId, machine: moduleId }, { path: string, handoff: string }), "apps.destinations.v1");
bind("apps.consume", ref("BoundAppDestination"), input({ code: id, node: moduleId, mount: moduleId, machine: moduleId }), "apps.destinations.v1");
const moduleEntryTarget = input({ node: moduleId, machine: moduleId, module: moduleId });
const approvalReceipt = input({ installation: uuid, id: uuid, generation: uuid, action: uuid });
const approvalTransport = union(row({ kind: literal("local") }), row({ kind: literal("tailnet"), node: id }),
  row({ kind: literal("pair"), credential: digest, node: nullable(id) }));
const approvalTarget = row({ machine: moduleId, transport: approvalTransport });
const approvalResource = union(row({ kind: literal("module"), id: moduleId, approval: digest }),
  row({ kind: literal("app"), mount: moduleId, binding: digest }),
  row({ kind: literal("board"), id, epoch: uuid, cards: array(row({
    target: approvalTarget, module: moduleId, approval: digest,
  }), { maxItems: 128 }) }));
bind("approvals.list", row({ approvals: array(row({
  receipt: approvalReceipt, label: string, created_at: instant, revoked_at: nullable(instant),
  scope: row({ owner: row({ principal: array(integer(0, 255), { minItems: 32, maxItems: 32 }),
    device: uuid, transport: approvalTransport }), target: approvalTarget, resource: approvalResource }),
}), { maxItems: 4096 }) }), null, "views.approvals.local.v1");
const approvalDestination = union(
  input({ kind: choice("module", "app"), id: moduleId }),
  input({ kind: literal("board"), id: dashboard.id }));
bind("approvals.review", row({ review: uuid, action: uuid, device: uuid, machine: moduleId,
  destination: approvalDestination, resource: union(row({ name: string, permissions }),
    row({ name: string, host: id }),
    row({ name: string, cards: array(row({ module: moduleId, name: string, machine: moduleId, permissions }), { minItems: 1, maxItems: 128 }) })),
  expires_in_secs: integer(1) }),
  input({ machine: moduleId, destination: approvalDestination, device: uuid, action: uuid,
    label: bytes({ ...string, pattern: "^[^\\u0000-\\u001f\\u007f-\\u009f]*$" }, 200) }), "views.approvals.local.v1");
bind("approvals.commit", row({ receipt: approvalReceipt }),
  input({ review: uuid, credential: { ...string, pattern: "^[A-Za-z0-9_-]{43}$" } }), "views.approvals.local.v1");
bind("approvals.revoke", row({ ok }), approvalReceipt, "views.approvals.local.v1");
bind("views.recoveryStatus", row({ owner: digest }), null, "modules.recovery.v1");
bind("views.signOut", row({ ok: literal(true) }), input({}), "modules.recovery.v1");
bind("views.moduleRecovery", row({ owner: digest, binding: digest }),
  input({ target: moduleEntryTarget, expected: input({ instance: uuid, grants: map(uuid) }) }), "modules.recovery.v1");
bind("views.moduleEntry", row({ code: id, expires_in_secs: integer(1) }),
  input({ target: moduleEntryTarget, path: appPath }, {
    expected: input({ instance: uuid, grants: map(uuid) }),
  }), "modules.entries.v1");
bind("views.moduleConsume", row({ path: appPath, binding: row({
  instance: uuid, resume: nullable(digest), version: id, permissions: id, grants: map(uuid),
}) }),
  input({ target: moduleEntryTarget, code: id }), "modules.entries.v1");
const preview = { origin: { ...id, pattern: "^http://[a-f0-9]{48}\\.pages\\.orqella\\.invalid$" },
  code: { ...id, pattern: "^[a-f0-9]{32}$" } };
bind("pages.access", row({ title: string, ...preview }), input({ machine: id, node: moduleId, module: moduleId }), "modules.home");
const instanceSource = { node: moduleId, module: moduleId, instance: uuid, grants: map(uuid) };
const instanceTarget = { ...instanceSource, target: moduleId, revision: digest };
const members = distinct(row({ node: moduleId, name: string, state: string, receipt: digest, revision: digest, permissions, version: id }), "node");
const receipts = map(digest, { minProperties: 1, maxProperties: 17, propertyNames: moduleId });
const groupTarget = { machine: id, module: moduleId };
const groupId = { group: preview.code, revision: preview.code };
bind("instances.resolve", union(row({ members }), row({ ok, instance: uuid, grants: map(uuid) }), row({ result: record })),
  union(input({ ...instanceSource, action: choice("list","pick") }), input({ ...instanceTarget, action: literal("open") }),
    input({ ...instanceTarget, action: choice("query","action"), operation: id }, { input: record })), "modules.instances");
bind("instances.access", union(row({ members, groups: array(record) }), row({ ...preview, ...groupId, members: receipts, title: id }), success),
  union(input({ ...groupTarget, action: literal("review") }), input({ ...groupTarget, action: literal("save"), members: receipts }),
    input({ ...groupTarget, ...groupId, action: literal("save"), members: receipts }),
    input({ ...groupTarget, ...groupId, action: choice("restore","delete") })), "instances.home");
const board = { machine: id, dashboard: dashboard.id };
const approved = array(digest, { minItems: 1, maxItems: 64 });
bind("dashboards.access", row({ title: string, limited: bool, approved,
  cards: distinct(row({ key: card, name: string, permissions }), "key", { minItems: 1, maxItems: 64 }) }, preview),
  union(input({ ...board, review: ok }), input({ ...board, approved }, { review: literal(false) })), "dashboards.home");
bind("apps.handoff", row({ delivered: bool }), input({ handoff_id: id }), "apps.handoff");
bind("config.get", ref("Configuration"));
bind("config.audit", row({ ok, enabled: bool }), input({ enabled: bool }));
bind("themes.status", row(theme));
bind("themes.preview", row({ id, css: string, scheme: string }), null, "config.theme.preview");
bind("themes.draft", row({ ok, job, theme_id: id, theme_name: string }),
  input({ prompt: bytes({ ...id, maxLength: 8000, pattern: "\\S" }, 8000), theme_revision: uuid }), "config.theme.preview");
bind("config.theme", row({ ok, ...theme }), input({ theme: id, theme_revision: uuid }), "config.theme.checked");
bind("themes.generate", row({ ok, job, theme_id: id, theme_name: string }),
  input({ prompt: bytes({ ...id, maxLength: 8000, pattern: "\\S" }, 8000), theme_revision: uuid }), "config.theme.checked");
bind("config.agentEdit", row({ ok, agent: ref("Agent"), agent_available: bool }),
  input({ revision: id, changes: input({}, { ...agent,
    args: array(bytes({ ...string, pattern: "^[^\\u0000]*$" }, 4096), { maxItems: 64 }),
    env: map(bytes({ ...string, pattern: "^[^\\u0000]*$" }, 8192),
      { maxProperties: 64, propertyNames: { ...id, pattern: "^[^=\\u0000]+$" } }),
    viewer: input({}, viewer) }) }), "config.agent.checked");
bind("setup.opencode", row({ ok, opencode: record, actions: strings, warnings: strings }));
bind("pairing.list", row({ devices: array(ref("Device")) }));
bind("pairing.start", row({ code: id, expires_in_secs: count, machine_id: id, name: string }));
bind("pairing.connect", row({ target: row({ machine_id: id, name: string, url: id, transport: id }) }),
  input({ code: id, target_url: id }, { source_url: nullable(string), transport: id }));
bind("pairing.revoke", row({ ok, machine_id: id, revision: uuid }), input({ machine_id: id, revision: uuid }), "pairing.disconnect");
bind("pairing.revokeAll", row({ ok, revoked: count }));
bind("tailnet.status tailnet.enable tailnet.disable", ref("Direct"));
bind("tailnet.peers", array(record));
bind("tailnet.identity", row({ source_ip: string, serve_name: string, serve_login: string, identity: nullable(record) }, { error: string }));
bind("keys.list", array(row({ public_key: id, label: string })));
bind("audit.list", row({ enabled: bool, events: array(record, { maxItems: 200 }) }));

export const query = {
  "apps.destination": input({ node: moduleId, mount: moduleId, machine: moduleId }),
  "nodes.modules": input({}, { expected_machine: moduleId }),
  "nodes.moduleAccess": input({ after: uuid }, { expected_machine: moduleId }),
  "directories.list": input({}, { path: string }),
  "nodes.directories": input({}, { path: string, expected_machine: moduleId }),
  "pairing.revokeAll": input({}, { rotate: choice("true", "false") }),
  "tailnet.identity": input({}, { ip: id }),
};

export const approval = {
  "products.publisher": { "X-Orqella-Approve": digest },
  "products.package": { "X-Orqella-Approve": digest, "X-Orqella-Revision": uuid, "X-Orqella-Repair": uuid,
    "X-Orqella-Reviewed-Connect": digest },
};
