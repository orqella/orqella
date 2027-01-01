// Structured-clone messages are a different boundary from the HTTP schemas.
// "?" marks an optional field, never an alternate source of authority.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";

const messages = {};
function define(channel, from, to, definitions) {
  for (const [type, fields] of Object.entries(definitions)) {
    assert.ok(!Object.hasOwn(messages, type), type);
    messages[type] = { channel, from, to, fields };
  }
}
const nonce = { nonce: "string" }, id = { id: "string[1..128]" };
const request = { ...nonce, ...id };
const binding = { ...nonce, module: "ModuleID" };
const surface = { ...binding, node: "string", surface: "page|overview|settings" };
const http = { method: "string", path: "string", headers: "record<string>?", body: "ArrayBuffer|null?" };
const socketData = { kind: "binary|text", data: "base64|string" };
define("window", "host", "sdk", {
  "orqella:ping": nonce,
  "orqella:init": { "$transfer": "MessagePort" },
});
define("window", "sdk", "host", {
  "orqella:frame-ready": { ...nonce, documentId: "uuid?" },
  "orqella:scroll": { ...nonce, atTop: "boolean" },
  "orqella:frame-height": { nonce: "string?", height: "finite-number" },
  "orqella:view-state": { ...nonce, schema: "string[1..96]", version: "positive-integer", "$transfer": "MessagePort" },
});
define("context-port", "sdk", "host", {
  "orqella:context-ready": nonce,
  "orqella:request": { ...request, method: "HostMethod", params: "object" },
  "orqella:nested": { ...request, path: "string[1..8192]" },
  "orqella:nested-cancel": request,
  "orqella:focus": { ...nonce, focused: "boolean" },
  "orqella:recovery": nonce,
});
define("context-port", "host", "sdk", {
  "orqella:context": { context: "ModuleContext", recoveryShortcut: "boolean?", nestedPages: "boolean?" },
  "orqella:response": { ...id, ok: "boolean", result: "value?", error: "string?" },
  "orqella:paused": {}, "orqella:disconnected": {}, "orqella:recovery-cancel": {},
});
define("window", "bootstrap", "host", {
  "orqella:module-bootstrap": { ...surface, path: "string", inline: "boolean", "$transfer": "MessagePort" },
  "orqella:module-bootstrap-error": { ...binding, error: "string" },
});
define("bootstrap-port", "host", "bootstrap", {
  "orqella:module-document": { html: "string" }, "orqella:module-error": { error: "string" },
});
define("window", "bridge", "host", {
  "orqella:module-broker": { ...binding, "$transfer": "MessagePort" },
});
define("broker-port", "bridge", "host", {
  "http.request": { ...id, ...http }, "bundle.request": { ...id, path: "string" }, "request.cancel": id,
  "ws.open": { ...id, path: "string", protocols: "string[]?" }, "ws.send": { ...id, ...socketData },
  "ws.close": { ...id, code: "integer?", reason: "string?" },
});
define("broker-port", "host", "bridge", {
  "orqella:module-broker-error": { error: "string" },
  "http.response": { ...id, status: "integer", headers: "record<string>", body: "ArrayBuffer|null" },
  "bundle.response": { ...id, html: "string?", error: "string?" },
  "ws.event": { ...id, event: "open|message|error|close", variants: {
    open: { protocol: "string" }, message: socketData, error: {}, close: { code: "integer", reason: "string?", clean: "boolean" },
  } },
});
define("service-worker", "bridge", "worker", {
  "orqella-module-register": { ...surface, path: "string?" }, "orqella-module-retire": nonce,
});
define("service-worker", "worker", "bridge", {
  "orqella-module-bridge-ping": {},
  "orqella-module-fetch": { ...nonce, request: http, "$transfer": "MessagePort" },
});
const events = {
  "orqella:shell-ready": "window: usable navigation or actionable recovery",
  "orqella:shell-changed": "window: refresh selection, never reload automatically",
  "orqella:theme-loaded": "document: refreshed module theme",
};
const profiles = {
  core: "Session, protocol negotiation, identity, recovery and official once",
  modules: "Module pages, host dispatch and resource isolation",
  overview: "Module overview cards", settings: "Module settings surfaces",
  apps: "Independent app hosts, handoffs and return navigation",
  remote: "Connected machines and peer-relative addressing",
  workspace: "Dashboard document 3, layouts, pins, recents and Sync",
  build: "Agent workshops and review", administration: "Settings, module lifecycle and permissions",
  fleet: "Multi-machine review and update results",
  "connect-shared-origin": "Explicit opt-in to a tested Connect transport",
};
const adapter = {
  version: 1, clients: ["browser", "desktop", "android", "ios", "connect"],
  operations: ["documentUrl", "resolveApp", "focusApp", "openApp", "registerFrame", "fullscreen", "notify", "settings",
    "openExternal", "download", "disconnect", "switchHub", "openConnectionSettings", "setPullToRefresh",
    "setKeepScreenOn", "setBackgroundKeepAlive", "dashboardChoice", "pagePreference",
    "setFocusTarget", "createFocusShortcut", "rememberedModuleAvailability", "listRememberedModules",
    "statusRememberedModule", "reviewRememberedModule", "confirmRememberedModule", "reconcileRememberedModule",
    "cancelRememberedModule", "openRememberedModule", "forgetRememberedModule", "retryRememberedModuleForget"],
  flags: ["requireIsolation", "moduleOriginSuffix", "sharedOrigin", "transportId", "basePath", "appUnavailable",
    "verifiedHandoff", "appWindows", "rememberedModuleViews", "keepScreenOn", "backgroundKeepAlive", "appLauncher"],
};
const sequences = {
  sdk: ["frame-ready", "init+port", "context", "queued requests and ready callbacks", "context-ready if documentId", "request/response or context updates", "disconnected"],
  verification: ["active", "paused", "fresh session, inventory and grants", "context or disconnected"],
  worker: ["register", "fetch+port", "http.response or error or cancel", "retire"],
  socket: ["ws.open", "open or error", "ordered messages", "close"],
  app: ["resolveApp", "optional verified focusApp before grant", "apps.access",
    "optional handoff load + apps.handoff delivered", "destination", "close"],
  rememberedModule: ["fresh authenticated Home session, revision and machine", "explicit review",
    "confirm same opaque action", "optional reconcile", "focus before grant or explicit duplicate open",
    "D012 Forget with separate local/hub completion", "pending Forget retry"],
  lifecycle: ["preview", "review", "confirm same plan", "verify committed result or reconcile"],
  viewState: ["view-state+port", "verified identity and installation", "restore", "restored outcome",
    "save/discard with sequence ID", "storage acknowledgment or visible error", "retire on withdrawal"],
  updates: ["check target", "review signed release", "apply same target and review", "reconcile or reconnect"],
};
const context = {
  module: { id: "ModuleID", name: "string", version: "string", api_version: "string", description: "string",
    node_scope: "string", permissions: "string[]", granted_permissions: "string[]", pending_permissions: "string[]",
    remote_node: "string?" },
  node: { id: "local", name: "string", online: "boolean?", remote: "true?" },
  nodes: "[node]", surface: "page|overview|settings", config: "ConfigValues",
  client: "browser|desktop|mobile", theme: "light|dark", theme_id: "string", theme_stamp: "sha256?",
  origin: "hub-origin", ws_token: "string", paused: "boolean?",
  standalone: "boolean?", instances: "{navigation:1}?", view_state: "1?",
};
const transitions = {
  session: {
    starting: ["exchanging", "authorized", "locked", "reconnecting"],
    exchanging: ["authorized", "locked", "reconnecting"], authorized: ["locked", "incompatible", "reconnecting"],
    reconnecting: ["authorized", "locked", "reconnecting"], locked: ["starting"],
    incompatible: [], closed: [],
  },
  surface: {
    loading: ["progress", "timeout", "ready", "error"], timeout: ["ready", "error"],
    ready: ["loading", "paused", "replaced", "closed"], paused: ["resumed", "replaced", "closed"],
    resumed: ["ready", "loading"], error: ["loading"], replaced: ["closed"], closed: [],
  },
  terminal: "close/dispose from any state; progress is observational; unavailable may explain closure",
};
export const protocols = {
  sdk: 1, broker: 1, adapter, profiles, messages, events, sequences, transitions, context,
  // Inventory for transport implementers. These private listener paths are
  // never dashboard operations; a shell uses only the adapter.
  gateways: {
    desktop: {
      native: [
        ["GET", "shim/{token}"], ["ANY", "health"], ["POST", "app-origin"], ["POST", "app-view"], ["POST", "notify"],
        ["POST", "settings"], ["POST", "shortcut"], ["POST", "fullscreen"], ["POST", "remembered-modules"],
        ["ANY", "test-download"],
      ].map(([method, name]) => ({
        method, path: `/__orqella/native/${name}`, audience: "client-only",
        id: `desktop.${name.split("/")[0]}`, debugOnly: name === "test-download",
        headers: name === "test-download" || name.startsWith("shim/") ? {} : { "X-Orqella-Native": "<private>" },
      })),
    },
    connect: { shell: "/__orqella_shell/", app: "/__orqella_app/",
      privateQuery: ["__orqella_transport", "__orqella_app", "__orqella_node"] },
    appHost: { local: "/p/{mount}{path}{query}", remote: "/n/{node}/p/{mount}{path}{query}" },
  },
  links: { localModule: "/?module={id}", localCard: "/?card={id}", officialOnce: "/__orqella/ui/embedded", recovery: "/__orqella/recovery",
    selected: "/__orqella/ui/{key}~{revision}", knownGood: "/__orqella/ui/{key}~{revision}~{generation}",
    fragmentProofs: ["orqella_bootstrap", "orqella_native"], privateReturn: ["node", "module"] },
  callbacks: { states: "kit.d.ts#SessionState", handlers: "surfaces.d.ts#HostHandlers", events: "surfaces.d.ts#SurfaceEvent",
    adapter: "kit.d.ts#Adapter", terminal: "AbortSignal.aborted; discard later completions" },
  updates: { shell: "ORQELLA_SHELL_V2.json", daemon: "ORQELLA_UPDATE.json", signatureSuffix: ".minisig",
    signature: "minisign over exact manifest bytes; trusted comment includes version:{version}", feed: "index.json" },
  limits: { sdkPending: 64, nestedPending: 4, brokerPending: 32, sockets: 32, brokerBytes: 33554432,
    shellStartupMs: 10000, surfaceStartupMs: 15000, handoffMs: 15000, brokerTimeoutMs: 30000,
    hostActionMs: 310000, sdkRequestMs: 320000, nestedMs: 15000, sdkNestedMs: 20000 },
};

// Scope and results are for the calling module. The dashboard may additionally
// receive tickets, host URLs and delivery receipts that must stay on its side.
const policies = {};
function methods(names, scope, result, interaction = "none") {
  for (const name of names.split(" ")) {
    assert.ok(!Object.hasOwn(policies, name), name);
    policies[name] = { scope, result, interaction };
  }
}
methods("module.info", "caller", "id, name, version, node_scope");
methods("system.info", "owner", "hostname, os, arch, local");
methods("system.metrics", "owner-relative-node", "metrics snapshot");
methods("proxy.list services.list", "owner", "public mount summaries, no URL credentials");
methods("nodes.list", "owner", "owner-relative machine list");
methods("modules.list", "owner", "per-machine module summaries and errors");
methods("storage.get storage.set", "caller", "JSON value or null");
methods("backend.request", "caller", "sidecar result without sidecar credentials");
methods("media.capability", "caller", "scoped streaming prefix and lifetime in seconds");
methods("proxy.status", "owner-relative-node", "mount reachability and projected host");
methods("proxy.configure", "owner", "configured mount result");
methods("hooks.list", "owner", "hook descriptions");
methods("hooks.run", "owner-relative-node", "hook result; open_error does not undo acceptance", "present optional viewer");
methods("agent.start agent.status", "caller-lineage", "owned agent job");
methods("app.open", "owner-relative-node", "ok only", "isolated app launch");
methods("download.prepare", "caller", "filename, size and content_type only", "start download");
methods("media.record.start", "document", "ok", "microphone permission");
methods("media.record.stop", "document", "audio, mime, size after grant recheck", "stop tracks even on denial");
methods("system.pick_directory", "hub-selected-or-peer-self", "path or cancelled", "trusted folder picker");
methods("module.open", "caller", "navigation receipt", "open own page");
methods("modules.open", "owner-relative-node", "navigation receipt including woke", "verified navigation; cancel wake");
methods("instances.pick instances.open", "same-module", "ok or cancelled", "trusted machine selection");
methods("instances.list", "same-module", "document references and names", "review private copies");
methods("instances.query", "same-module", "bounded named summary");
methods("instances.act", "same-module", "bounded action result", "confirm target and input");
methods("shell.fullscreen", "document", "ok boolean", "request native fullscreen");
methods("external.open", "document", "ok or pending", "open directly or offer destination host");

export async function verifyProtocols(hostMethods, rpc) {
  const source = file => readFile(new URL(`../../${file}`, import.meta.url), "utf8");
  const gateway = await source("client/crates/orqella-desktop-gateway/src/lib.rs");
  const shim = await source("client/crates/orqella-desktop-gateway/src/adapter.js");
  const listener = gateway.slice(gateway.indexOf("async fn spawn_shell_listener("), gateway.indexOf("async fn spawn_app_listener("));
  const routes = [...listener.matchAll(/\.route\(\s*"([^"]+)",\s*(\w+)\(/g)];
  const { native } = protocols.gateways.desktop;
  assert.equal(routes.length, [...listener.matchAll(/\.route\s*\(/g)].length);
  assert.deepEqual(routes.map(([, path, verb]) => [verb.toUpperCase(), path]),
    native.map(op => [op.method, op.path]), "Unclassified Desktop gateway route");
  assert.deepEqual([...shim.matchAll(/post\("([^"]+)"/g)].map(m => m[1]).sort(),
    native.filter(op => op.method === "POST").map(op => op.path).sort(), "Desktop adapter route drift");
  assert.match(shim, /"X-Orqella-Native": nativeToken/);
  const daemon = await source("src/http.rs");
  for (const pattern of Object.values(protocols.gateways.appHost)) {
    assert.ok(daemon.includes(`format!("${pattern}")`), "App host mapping drift");
  }
  const cli = await source("src/main.rs");
  assert.ok(cli.includes(protocols.links.localModule.replace("{id}", "{}")), "CLI module link drift");
  assert.ok(cli.includes(protocols.links.localCard.replace("{id}", "{}")), "CLI card link drift");
  assert.ok(cli.includes(`#${protocols.links.fragmentProofs[0]}={}`), "CLI bootstrap link drift");
  const desktop = await source("client/desktop/src-tauri/src/lib.rs");
  assert.ok(desktop.includes(`url.push_str("#${protocols.links.fragmentProofs[1]}=")`), "Desktop launch link drift");
  const sources = await Promise.all(["src/assets/sdk.js", "web-client/module-sw.js", "web-client/module-bootstrap.js",
    "web-client/module-bridge.js", "shell-kit/surfaces.js", "shell-kit/broker.js", "shell-kit/kit.js"].map(source));
  const literals = new Set(sources.flatMap(text =>
    [...text.matchAll(/["'`](orqella[:\-][\w:-]+|(?:ws|http|bundle|request)\.[a-z]+)["'`]/g)].map(match => match[1])));
  assert.deepEqual([...literals].sort(), [...Object.keys(messages), ...Object.keys(events)].sort(), "Unclassified or stale wire message");
  const types = (await source("shell-kit/kit.d.ts")).split("export interface Adapter {")[1].split("\n}")[0];
  const members = [...types.matchAll(/^  (?:readonly )?(\w+)\?[:(]/gm)].map(match => match[1]);
  assert.deepEqual(members.sort(), [...adapter.operations, ...adapter.flags].sort(), "Adapter contract drift");
  const capabilities = await source("src/http/capabilities.rs");
  const published = capabilities.match(/"profiles": (\[[^\]]+\])/);
  assert.deepEqual(JSON.parse(published[1]).sort(), Object.keys(profiles).sort(), "Profile contract drift");
  for (const [file, product] of [["src/shells.rs", "shell"], ["src/update.rs", "daemon"]]) {
    const code = await source(file);
    const manifest = protocols.updates[product];
    for (const suffix of ["", protocols.updates.signatureSuffix]) {
      assert.ok(code.includes(`"${manifest}${suffix}"`), `Manifest name drift: ${product}`);
    }
  }
  assert.deepEqual(Object.keys(policies).sort(), Object.keys(hostMethods).sort(), "Missing method projection");
  const lease = rpc.slice(rpc.indexOf("fn rpc_lease("), rpc.indexOf("async fn rpc("));
  const grants = {};
  for (const [, names, required] of lease.matchAll(/^        ("[\w.]+"(?: \| "[\w.]+")*) => &(\[[^\]]*\])/gm)) {
    for (const name of names.split(" | ")) grants[JSON.parse(name)] = JSON.parse(required);
  }
  assert.match(lease, /"proxy\.status" \| "proxy\.configure" =>/);
  assert.match(lease, /let read = format!\("node\.proxy:\{mount\}"\)/);
  assert.match(lease, /"proxy\.configure" \{\s+checked\(&\[&read, &format!\("node\.proxy\.manage:\{mount\}"\)\]\)\s+} else \{\s+checked\(&\[&read\]\)/);
  grants["proxy.status"] = ["node.proxy:{mount}"];
  grants["proxy.configure"] = ["node.proxy:{mount}", "node.proxy.manage:{mount}"];
  assert.match(lease, /"hooks\.run" => match[\s\S]*AGENT_PROMPT \| crate::hooks::CONVERSATION_OPEN => &\["agent"\]/);
  grants["hooks.run"] = ["agent"];
  for (const [method, policy] of Object.entries(hostMethods)) {
    if (policy.route === "rpc") assert.deepEqual(grants[method]?.sort(), [...policy.grants].sort(), `RPC grant drift: ${method}`);
  }
  return Object.fromEntries(Object.entries(hostMethods).map(([method, policy]) => [method, {
    ...policy, ...policies[method], surfaces: method.startsWith("instances.") ? ["page"] : ["page", "overview", "settings"],
    caller: "active module document", failure: "reject with error; withhold late results after disposal",
  }]));
}
