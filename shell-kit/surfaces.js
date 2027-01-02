import { HubError, sharedConnect, discoverAdapter } from "./kit.js";
import { createOriginPolicy, cleanPath } from "./origins.js";
import { createModuleBroker, nestedDocument } from "./broker.js";
export { createOriginPolicy, createModuleBroker };
export { cleanModuleInnerPath } from "./broker.js";
export { createMicrophone } from "./recording.js";

// Public protocol-1 inventory. Preflight is for the UI; the target daemon
// independently checks the grants that authorize each RPC.
function policy(route, grants = [], action = null) {
  return Object.freeze({ route, grants: Object.freeze(grants), action });
}
const proxies = policy("rpc", ["node.services"]);
export const hostMethods = Object.freeze({
  "module.info": policy("rpc"),
  "system.info": policy("rpc", ["node.info"]),
  "system.metrics": policy("rpc", ["node.metrics"]),
  "proxy.list": proxies,
  "services.list": proxies,
  "nodes.list": policy("rpc", ["nodes.read"]),
  "modules.list": policy("rpc", ["modules.read"]),
  "storage.get": policy("rpc", ["storage"]),
  "storage.set": policy("rpc", ["storage"]),
  "backend.request": policy("rpc", ["backend"]),
  "media.capability": policy("rpc", ["backend"]),
  "proxy.status": policy("rpc", ["node.proxy:{mount}"]),
  "proxy.configure": policy("rpc", ["node.proxy:{mount}", "node.proxy.manage:{mount}"]),
  "hooks.list": policy("rpc"),
  "hooks.run": policy("rpc", ["agent"]),
  "agent.start": policy("rpc", ["agent"]),
  "agent.status": policy("rpc", ["agent"]),
  "app.open": policy("rpc", ["app.open"], "app.open"),
  "download.prepare": policy("rpc", ["backend", "downloads"], "download"),
  "media.record.start": policy("ui", ["media.record"]),
  "media.record.stop": policy("ui", ["media.record"]),
  "system.pick_directory": policy("ui", ["fs.pick"], "system.pick_directory"),
  "module.open": policy("ui", [], "module.open"),
  "modules.open": policy("ui", [], "modules.open"),
  "instances.pick": policy("ui", [], "instances"),
  "instances.list": policy("ui", ["instances.read"], "instances"),
  "instances.open": policy("ui", ["instances.read"], "instances"),
  "instances.query": policy("ui", ["instances.read", "instances.query"], "instances"),
  "instances.act": policy("ui", ["instances.read", "instances.act"], "instances"),
  "shell.fullscreen": policy("ui", [], "shell.fullscreen"),
  "external.open": policy("ui", [], "external.open"),
});

function identifier(id) {
  if (typeof id !== "string" || !/^[A-Za-z0-9][A-Za-z0-9_.-]{0,95}$/.test(id)) {
    throw new HubError("identifier", "Invalid machine or module ID");
  }
  return encodeURIComponent(id);
}

function externalUrl(value) {
  let url;
  try { if (typeof value === "string") url = new URL(value); } catch {}
  if (!url || !["http:", "https:"].includes(url.protocol) || url.username || url.password) {
    throw new HubError("url", "Invalid external URL.");
  }
  return url;
}

// noopener in window.open returns null even on success. First obtain a
// blank context, sever its opener, then navigate without a Referer.
function launchLink(host, adapter, url) {
  let popup;
  try {
    if (adapter?.openExternal) return adapter.openExternal(url.href) === true;
    popup = host.open("about:blank", "_blank");
    if (!popup || popup.closed) return false;
    popup.opener = null;
    if (popup.opener !== null) throw new Error();
    const anchor = popup.document.createElement("a");
    anchor.href = url.href;
    anchor.rel = "noopener noreferrer";
    anchor.target = "_self";
    popup.document.body.append(anchor);
    anchor.click();
    return true;
  } catch {
    try { popup?.close(); } catch {}
    return false;
  }
}

/** Supply a shell-owned Open button when direct opening is unavailable.
 * A prompt holds one exact destination until used, dismissed or disposed. */
export async function openExternal(value, { signal, frame, offer, host = globalThis, adapter = host.OrqellaClient }) {
  signal.throwIfAborted();
  if (frame && !frame.isConnected) throw new HubError("closed", "The source has closed.");
  const url = externalUrl(value);
  const activated = () => host.navigator.userActivation?.isActive === true;
  // A cross-process frame's click message can arrive before its focus update.
  // Only give an already active gesture time to settle, before any launch.
  if (activated() && frame && host.document.activeElement !== frame) {
    await new Promise(resolve => setTimeout(resolve, 32));
    signal.throwIfAborted();
    if (!frame.isConnected) throw new HubError("closed", "The source has closed.");
  }
  if (activated() && (!frame || host.document.activeElement === frame) && launchLink(host, adapter, url)) {
    return { ok: true };
  }
  let live = true;
  let cleanup;
  function dismiss() {
    if (!live) return;
    live = false;
    signal.removeEventListener("abort", dismiss);
    cleanup?.();
  }
  function open() {
    if (!live || signal.aborted || (frame && !frame.isConnected)) return false;
    // Clients without a userActivation API can still use the shell's button.
    if (host.navigator.userActivation && !activated()) return false;
    if (!launchLink(host, adapter, url)) return false;
    dismiss();
    return true;
  }
  cleanup = offer(Object.freeze({ host: url.host, open, dismiss }));
  if (!live) cleanup?.();
  else if (signal.aborted) dismiss();
  else signal.addEventListener("abort", dismiss, { once: true });
  return { ok: false, pending: live };
}

/** Serialize native and DOM transitions. A document can only release its
 * own request, and a late successful entry after disposal is undone. */
export function createFullscreen({ host = globalThis, changed = () => {} } = {}) {
  const doc = host.document;
  const element = () => doc.fullscreenElement || doc.webkitFullscreenElement;
  let owner;
  let disposed = false;
  let queue = Promise.resolve();
  function forget() {
    if (!owner) return;
    owner.signal.removeEventListener("abort", owner.release);
    owner = null;
    changed(false);
  }
  const exited = () => { if (!owner?.native && !element()) forget(); };
  doc.addEventListener("fullscreenchange", exited);
  doc.addEventListener("webkitfullscreenchange", exited);
  async function transition(enabled, signal) {
    if (enabled && (disposed || signal.aborted)) return false;
    if (owner && owner.signal !== signal) return false;
    if (!!owner === enabled) return true;
    const native = enabled ? host.OrqellaClient?.fullscreen?.bind(host.OrqellaClient) : owner.native;
    const release = () => { void set(false, signal); };
    if (enabled) {
      if (!native && element()) return false;
      owner = { signal, native, release };
      signal.addEventListener("abort", release, { once: true });
    }
    let ok = false;
    let operation;
    try {
      if (native) {
        const timeout = AbortSignal.timeout(10000);
        operation = enabled ? AbortSignal.any([timeout, signal]) : timeout;
        ok = await Promise.race([
          native(enabled, operation),
          new Promise(resolve => operation.addEventListener("abort", () => resolve(false), { once: true })),
        ]) === true;
      } else if (enabled) {
        const root = doc.documentElement;
        await (root.requestFullscreen || root.webkitRequestFullscreen).call(root);
        ok = element() === root;
      } else {
        if (element() === doc.documentElement) await (doc.exitFullscreen || doc.webkitExitFullscreen).call(doc);
        ok = true;
      }
    } catch { /* Denied or interrupted. */ }
    // A disconnected response does not prove the client skipped entry.
    if (enabled && (operation?.aborted || disposed || signal.aborted)) {
      release();
      return false;
    }
    if (!enabled || !ok) forget();
    else if (!signal.aborted) changed(true);
    return ok && !signal.aborted;
  }
  function set(enabled, signal) {
    const result = queue.then(() => transition(enabled, signal));
    queue = result.catch(() => {});
    return result;
  }
  return Object.freeze({
    async request({ enabled }, { signal, documentSignal = signal }) {
      if (typeof enabled !== "boolean") throw new HubError("field", "Expected a fullscreen boolean.");
      return { ok: await set(enabled, documentSignal) };
    },
    dispose() {
      disposed = true;
      doc.removeEventListener("fullscreenchange", exited);
      doc.removeEventListener("webkitfullscreenchange", exited);
      owner?.release();
    },
  });
}

const permissionDescriptions = new Map(Object.entries({
  "node.info": "Reads the machine name, operating system and architecture",
  "node.metrics": "Reads CPU and memory use, running processes, disks and network statistics",
  "node.services": "Lists configured services and application mounts",
  "nodes.read": "Lists this computer and other connected machines",
  "modules.read": "Lists installed modules on this computer and connected machines",
  "instances.read": "Lists approved machines with this module for its custom interface",
  "instances.query": "Requests named summaries from other copies of this module",
  "instances.act": "Requests confirmed actions on other copies of this module",
  storage: "Stores this module’s data on its machine",
  agent: "Runs your chosen coding agent, which can read and change files as you",
  backend: "Runs the module’s background program on the selected machine",
  downloads: "Saves files from this module's sidecar to your device",
  "app.open": "Opens a full app surface",
  "fs.pick": "Asks you to choose a folder and receives its path",
  "media.record": "Records audio using this device’s microphone",
  mcp: "Exposes this module's declared tools to Orqella MCP clients",
}));

/** Snapshot exactly what the user is reviewing. Never refresh the revision
 * behind a visible sheet, including after a failed or ambiguous write. */
export function permissionReview(target, module) {
  const { id, permission_revision: revision, permission_changes: changes } = module;
  identifier(id);
  identifier(target.id);
  if ((module.remote_node || "local") !== target.id) {
    throw new HubError("target", "Module belongs to another machine.");
  }
  const declared = new Set(module.permissions);
  const sidecar = module.backend === "sidecar";
  const unsupported = module.backend_supported === false;
  const unavailable = name => unsupported && (name === "backend" || name === "mcp" || name.startsWith("instances.export:"));
  const backendNotice = unsupported && (sidecar || declared.has("backend") || declared.has("mcp"))
    ? `No compatible backend on ${module.backend_platform || "this platform"}. Backend and MCP access require a supported version and fresh approval.`
    : "";
  const sandbox = sidecar ? module.backend_sandbox_effective ?? null : null;
  const unsandboxed = !unsupported && declared.has("backend") && sandbox !== true;
  const rows = Array.from(declared, name => {
    const proxy = /^node\.proxy(\.manage)?:(.+)$/.exec(name);
    const description = proxy ? `${proxy[1] ? "Changes the upstream URL for" : "Uses"} the ${proxy[2]} app proxy`
      : name.startsWith("instances.export:") ? `Allows other copies to request ${name.slice(17)} (${module.instances?.exports?.find(op => op.name === name.slice(17))?.kind || "operation"})`
      : permissionDescriptions.get(name) || "";
    return Object.freeze({
      name, description, unavailable: unavailable(name), granted: module.granted_permissions?.includes(name) === true,
      pending: module.pending_permissions?.includes(name) === true,
      added: changes?.added?.includes(name) === true,
      mount: proxy?.[2] ?? null, managesProxy: !!proxy?.[1],
    });
  });
  const tools = module.mcp?.enabled ? (module.mcp.tools || []).map(({ name, description, mutating }) =>
    Object.freeze({ name, description, mutating: mutating === true })) : [];
  const readOnly = typeof revision !== "string" || !/^[a-f0-9]{64}$/.test(revision)
    ? "Update Orqella on this machine to save permissions with verified review."
    : rows.some(row => !row.description) ? "Update this dashboard to review unknown permissions." : "";
  return Object.freeze({
    target: target.id, id, readOnly, backendNotice, rows: Object.freeze(rows), tools: Object.freeze(tools),
    removed: Object.freeze([...(changes?.removed || [])]),
    policyChanged: changes?.backend_policy_changed === true,
    sandboxRequested: sidecar ? module.backend_sandbox !== false : null,
    sandboxEffective: sandbox, unsandboxed,
    command: Object.freeze([...(module.backend_command || [])]),
    readPaths: Object.freeze([...(module.backend_read_paths || [])]),
    networkRequested: module.backend_network === true,
    async save(permissions, { acknowledgeUnsandboxed = false, signal } = {}) {
      if (readOnly) throw new HubError("unsupported", readOnly);
      if (!Array.isArray(permissions) || permissions.some(p => !declared.has(p)) ||
          new Set(permissions).size !== permissions.length) throw new HubError("permissions", "Invalid permission selection.");
      if (permissions.some(unavailable)) throw new HubError("unsupported", backendNotice);
      const warn = unsandboxed && permissions.includes("backend");
      if (warn && acknowledgeUnsandboxed !== true) throw new HubError("sandbox", "Acknowledge unsandboxed execution first.");
      signal?.throwIfAborted();
      return target.savePermissions(id, {
        permissions: [...permissions], permission_revision: revision, sandbox_acknowledged: warn,
      }, signal);
    },
  });
}

export function documentPath(target, id, surface, path = "/") {
  const prefix = (target === "local" ? "" : `/n/${identifier(target)}`) + `/m/${identifier(id)}`;
  if (surface === "overview" || surface === "settings") return `${prefix}/${surface}`;
  if (surface !== "page" || typeof path !== "string" || !path.startsWith("/") || path.includes("#")) {
    throw new HubError("path", "Expected a module page path");
  }
  if (!cleanPath(path)) throw new HubError("path", "Path leaves the module scope");
  return prefix + path;
}

// Icons are untrusted peer metadata. Return a URL for an image element only;
// no arbitrary schemes, encoded separators or traversal.
export function moduleIconUrl(module, adapter = discoverAdapter()) {
  const icon = typeof module?.icon === "string" ? module.icon.trim() : "";
  if (!/^[A-Za-z0-9._ /-]+\.(svg|png|jpe?g|gif|webp|ico)$/i.test(icon)) return "";
  const parts = icon.split("/");
  if (parts.some(part => !part || part === "." || part === "..")) return "";
  let href;
  try {
    href = documentPath(module.remote_node || "local", module.id, "page", "/" + parts.map(encodeURIComponent).join("/"));
  } catch { return ""; }
  return adapter.documentUrl?.(href) ?? href;
}

export function moduleFrameUrl(policy, module, surface, path, nonce, adapter = discoverAdapter()) {
  const url = documentPath(module.remote_node || "local", module.id, surface, path);
  if (!nonce || !policy.usable(module)) throw new HubError("isolation", "Cannot start this module document");
  if (policy.originFor(module)) return policy.frameSrc(module, surface, path, nonce);
  // A fragment alone does not start a new document or reinitialize the SDK.
  const token = encodeURIComponent(nonce);
  const href = `${url}${url.includes("?") ? "&" : "?"}__orqella_reload=${token}#__orqella_frame=${token}`;
  return adapter.documentUrl?.(href) ?? href;
}

export function moduleContext({ module, node, surface, theme, client, isolated = false, instances = false, instanceTabs = false, standalone = false, viewState = false }) {
  const { id, name, version, api_version, description, node_scope } = module;
  const remote = node.id !== "local";
  const current = { id: "local", name: node.name, online: node.online, ...(remote && { remote: true }) };
  const strings = values => Array.isArray(values) ? values.filter(v => typeof v === "string") : [];
  return {
    module: { id, name, version, api_version, description, node_scope,
      permissions: strings(module.permissions), granted_permissions: strings(module.granted_permissions),
      pending_permissions: strings(module.pending_permissions),
      // Files uses this route segment for peer media. Never trust a module's
      // own remote_node or copy the hub's other machines into this view.
      ...(remote && { remote_node: node.id }) },
    node: current, nodes: [current], config: module.config || {}, surface,
    ...(instances && surface === "page" && module.instances?.navigation === 1 &&
      { instances: { navigation: 1, ...(instanceTabs && { tabs: 1 }) } }),
    ...(standalone && { standalone: true }),
    ...(viewState && { view_state: 1 }),
    client: ["ios", "android"].includes(client) ? "mobile" : client === "desktop" ? "desktop" : "browser",
    theme: theme?.color_scheme === "light" ? "light" : "dark", theme_id: theme?.id || "nocturne",
    ...(/^[0-9a-f]{64}$/.test(theme?.stamp) && { theme_stamp: theme.stamp }),
    origin: location.origin, ws_token: isolated ? "" : module.ws_token || "",
  };
}

/** Bind only after checking frame-ready's source, origin and nonce. Each
 * document owns one private port, request budget and cancellation signal. */
export function openModuleChannel({ frame, nonce, origin, isCurrent, request, onReady, onFocus, onShortcut, transport }) {
  if (!nonce || !frame.isConnected || !frame.contentWindow ||
      (origin !== "null" && (new URL(origin).origin !== origin ||
        (origin === location.origin && !sharedConnect(globalThis.OrqellaClient))))) {
    throw new HubError("frame", "Invalid module channel");
  }
  const { port1, port2 } = new MessageChannel();
  const control = new AbortController();
  const { signal } = control;
  const pending = new Set();
  let access = new AbortController();
  // Each permission has a document-local lifetime. No grant identity goes
  // across the port. In particular a recording's Start and Stop share an
  // owner, but an unrelated grant change must not stop the recording.
  const leases = new Map();
  function refreshLeases(permissions = [], ids) {
    const current = new Set(permissions);
    for (const [name, lease] of leases) {
      if (current.has(name) && lease.id === ids?.[name]) continue;
      leases.delete(name);
      lease.control.abort(new HubError("permission", "Module access changed during this request."));
    }
    for (const name of current) {
      if (!leases.has(name)) leases.set(name, { id: ids?.[name], control: new AbortController() });
    }
  }
  function requestSignal({ method, params }) {
    const grants = Object.hasOwn(hostMethods, method) && hostMethods[method].grants;
    if (!grants?.length) return access.signal;
    const signals = grants.map(name => {
      if (name.includes("{mount}") && typeof params?.mount === "string") {
        name = name.replace("{mount}", params.mount);
      }
      return leases.get(name)?.control.signal ?? access.signal;
    });
    return signals.length === 1 ? signals[0] : AbortSignal.any(signals);
  }
  let nestedScope;
  const nested = new Map();
  const offerRecovery = globalThis.OrqellaShell?.offerRecovery;
  const live = () => !signal.aborted && frame.isConnected && isCurrent();
  let acknowledged = false;
  function close() {
    if (signal.aborted) return;
    control.abort();
    access.abort();
    refreshLeases();
    pending.clear();
    port1.postMessage({ type: "orqella:disconnected" });
    port1.close();
  }
  function pause() {
    if (signal.aborted || access.signal.aborted) return;
    access.abort();
    refreshLeases();
    for (const id of pending) port1.postMessage({ type: "orqella:response", id, ok: false, error: "Hub connection paused." });
    pending.clear();
    nested.clear();
    port1.postMessage({ type: "orqella:paused" });
  }
  port1.onmessage = async ({ data }) => {
    if (signal.aborted || data?.nonce !== nonce) return;
    const current = access.signal;
    if (current.aborted && ["orqella:request", "orqella:nested"].includes(data.type)) {
      if (typeof data.id === "string" && data.id.length <= 128) {
        port1.postMessage({ type: "orqella:response", id: data.id, ok: false, error: "Hub connection paused." });
      }
      return;
    }
    if (!live()) return;
    if (data.type === "orqella:recovery") {
      if (offerRecovery?.(frame, signal, () => {
        if (live()) port1.postMessage({ type: "orqella:recovery-cancel" });
      })) onShortcut?.("recovery");
      return;
    }
    if (data.type === "orqella:focus") {
      if (typeof data.focused === "boolean") onFocus?.(data.focused);
      return;
    }
    if (data.type === "orqella:context-ready") {
      if (!acknowledged) {
        acknowledged = true;
        onReady?.();
      }
      return;
    }
    if (data.type === "orqella:nested-cancel") {
      nested.get(data.id)?.abort();
      return;
    }
    if (data.type === "orqella:nested") {
      const { id, path } = data;
      if (typeof id !== "string" || !id || id.length > 128 || pending.has(id)) return;
      const response = { type: "orqella:response", id };
      const fail = () => port1.postMessage({ ...response, ok: false, error: "Nested module page unavailable." });
      if (!nestedScope || nested.size >= 4 || pending.size >= 64 || typeof path !== "string" || path.length > 8192) return fail();
      const job = new AbortController();
      pending.add(id);
      nested.set(id, job);
      try {
        const html = await nestedDocument(nestedScope, path,
          AbortSignal.any([current, job.signal, AbortSignal.timeout(15000)]), transport);
        if (live() && !current.aborted && !job.signal.aborted) port1.postMessage({ ...response, ok: true, result: html });
      } catch {
        if (live() && !current.aborted && !job.signal.aborted) fail();
      } finally {
        if (!current.aborted) {
          nested.delete(id);
          pending.delete(id);
        }
      }
      return;
    }
    if (data.type !== "orqella:request" || typeof data.method !== "string" ||
        typeof data.id !== "string" || !data.id || data.id.length > 128 || pending.has(data.id)) return;
    const response = { type: "orqella:response", id: data.id };
    if (pending.size >= 64) return port1.postMessage({ ...response, ok: false, error: "Too many pending requests" });
    pending.add(data.id);
    const operation = requestSignal(data);
    try {
      const result = await request(data, operation);
      operation.throwIfAborted();
      if (!current.aborted && live()) port1.postMessage({ ...response, ok: true, result });
    } catch (error) {
      if (!current.aborted && live()) port1.postMessage({ ...response, ok: false,
        error: operation.aborted ? "Module access changed during this request." : error?.message || "Module request failed" });
    } finally { if (!current.aborted) pending.delete(data.id); }
  };
  try {
    frame.contentWindow.postMessage({ type: "orqella:init" }, origin === "null" ? "*" : origin, [port2]);
  } catch (error) { close(); throw error; }
  return Object.freeze({
    nonce, signal, close, pause,
    resume() {
      if (!signal.aborted && access.signal.aborted) access = new AbortController();
    },
    update(context, grantIds) {
      if (access.signal.aborted || !live()) return;
      refreshLeases(context.module.granted_permissions, grantIds);
      if (origin === "null" && !nestedScope) {
        const { id, remote_node } = context.module;
        identifier(id);
        if (remote_node) identifier(remote_node);
        nestedScope = { id, remote_node };
      }
      port1.postMessage({ type: "orqella:context", context, recoveryShortcut: !!offerRecovery,
        nestedPages: !!nestedScope });
    },
  });
}

function requireGrant(module, permission) {
  if (!module.permissions?.includes(permission) || !module.granted_permissions?.includes(permission)) {
    throw new HubError("permission", `Missing ${permission} permission`);
  }
}

// The sheet belongs to the host, never to an opaque frame. Machine names,
// permission labels and versions are peer data, not HTML or route keys.
let instanceSheet;
function sheet(title, signal, render) {
  signal.throwIfAborted();
  if (instanceSheet?.isConnected) throw new Error("Machine selection already open");
  const dialog = instanceSheet = document.createElement("dialog");
  dialog.setAttribute("aria-label", title);
  dialog.style.cssText = "width:min(25rem,86vw);max-height:78dvh;overflow:auto;background:var(--panel);color:var(--ink);border:1px solid var(--line);border-radius:var(--radius);padding:1rem;overflow-wrap:anywhere";
  const add = (tag, text, parent = dialog) => {
    const element = document.createElement(tag);
    element.textContent = text;
    parent.append(element);
    return element;
  };
  add("strong", title);
  return new Promise((resolve, reject) => {
    const finish = value => {
      signal.removeEventListener("abort", cancel);
      dialog.close();
      dialog.remove();
      resolve(value);
    };
    const cancel = () => finish(null);
    const button = (label, action) => {
      const b = add("button", label);
      b.className = "button";
      b.style.cssText = "display:block;width:100%;min-height:44px;height:auto;white-space:normal;text-align:start;margin-top:.6rem;overflow-wrap:anywhere";
      b.onclick = event => { if (event.isTrusted && !signal.aborted) action(); };
      return b;
    };
    try {
      render({ add, button, finish });
      button("Cancel", cancel).autofocus = true;
      dialog.oncancel = event => { event.preventDefault(); cancel(); };
      signal.addEventListener("abort", cancel, { once: true });
      document.body.append(dialog);
      dialog.showModal();
    } catch (error) {
      signal.removeEventListener("abort", cancel);
      dialog.remove();
      reject(error);
    }
  });
}

function machineLabel(row, rows) {
  return rows.some(other => other !== row && other.name === row.name) ? `${row.name} · ${row.node}` : row.name;
}

export function pickInstance(rows, current, signal) {
  return sheet("Choose machine", signal, ({ add, button, finish }) => {
    if (!rows.length) add("p", "No approved machines are available.");
    if (rows.some(row => row.review_required)) {
      add("p", "Some installations changed. In Orqella, open this module → Add to Home Screen → Manage. Recheck those machines and approve the existing icon.");
    }
    const source = rows.find(row => row.node === current);
    for (const row of rows) {
      const active = row.node === current;
      const unavailable = row.state !== "online";
      const status = row.review_required ? " · Review changes" : unavailable ? " · Unavailable" : "";
      const b = button(`${active ? "✓ " : ""}${machineLabel(row, rows)}${status}`,
        () => finish(row));
      b.disabled = active || unavailable;
      if (active) b.setAttribute("aria-current", "true");
      if (!active && !unavailable && source && !samePublisher(source, row)) {
        add("small", row.signer ? `Different publisher · ${row.signer}` : "Private installation");
      }
    }
  });
}

function samePublisher(source, row) {
  return /^ml-dsa-65:[a-f0-9]{64}$/.test(source.signer) && row.signer === source.signer;
}

export function matchesInstance(module, expected) {
  return !expected || (module?.instances?.navigation === 1 && module.instance_id === expected.instance &&
    Object.keys(module.grant_ids || {}).length === Object.keys(expected.grants).length &&
    Object.entries(expected.grants).every(([key, id]) => module.grant_ids?.[key] === id));
}

/** Create once per mounted surface. References never survive a new document
 * or a grant change, and are never interpreted as a URL or a peer route. */
export function createInstanceHost(request, open, { choose = pickInstance, approved = false } = {}) {
  let refs = new Map(), generation, selecting = false;
  return async ({ op, params, module, nonce }, { signal, target: node }) => {
    const source = { node, module: module.id, instance: module.instance_id, grants: module.grant_ids };
    const stamp = JSON.stringify([nonce, source]);
    if (generation !== stamp) { generation = stamp; refs.clear(); }
    async function call(action, extra = {}) {
      const reply = await request("/api/v1/instances", { method: "POST", signal, timeoutMs: 35000,
        body: { ...source, action, ...extra } });
      signal.throwIfAborted();
      if (generation !== stamp) throw new Error("Stale instance");
      return reply;
    }
    const roster = async action => {
      const { members } = await call(action);
      if (!members.some(m => m.node === node) || new Set(members.map(m => m.node)).size !== members.length) throw new Error();
      return members;
    };
    if (op === "list") {
      // Clear before awaiting discovery, even when the new review is
      // cancelled. An older response cannot replace a newer selection.
      const listing = refs = new Map();
      const members = await roster(op);
      if (listing !== refs) throw new Error("Superseded list");
      const current = members.find(m => m.node === node);
      const privateCopies = members.filter(m => m.node !== node && !samePublisher(current, m));
      if (!approved && privateCopies.length && !await sheet("Share machine names?", signal, ({ add, button, finish }) => {
        add("p", `These copies of ${module.id} do not share a verified publisher. Include them for this document?`);
        for (const m of privateCopies) add("p", `${m.name} · ${m.node} · ${m.version}`);
        button("Include these machines", () => finish(true));
      })) return [];
      signal.throwIfAborted();
      if (generation !== stamp || listing !== refs) throw new Error("Stale document");
      return members.map(m => {
        const ref = crypto.randomUUID();
        refs.set(ref, m);
        const matches = members.filter(other => other.name === m.name);
        const name = matches.length > 1 ? `${m.name} (${matches.indexOf(m) + 1})` : m.name;
        return { ref, name, current: m.node === node, state: m.state };
      });
    }
    let row = refs.get(params.ref);
    if (op !== "pick" && !row) throw new Error("Stale selection");
    if (op === "query" || op === "act") {
      const action = op === "act" ? "action" : "query";
      const operation = module.instances.exports?.find(item => item.name === params.operation && item.kind === action);
      if (!operation || row.node === node) throw new Error("Unsupported export");
      if (op === "act" && !await sheet("Confirm remote action", signal, ({ add, button, finish }) => {
        add("p", `${module.id} · ${row.name} (${row.node})`);
        add("p", `${operation.name} · ${JSON.stringify(params.input ?? {})}`);
        button("Run once", () => finish(true));
      })) throw new Error("Cancelled");
      if (refs.get(params.ref) !== row) throw new Error("Stale selection");
      const result = await call(action, { target: row.node, revision: row.revision,
        operation: operation.name, input: params.input ?? {} });
      return result.result;
    }
    if (selecting) throw new Error("Selection in progress");
    selecting = true;
    try {
      const members = op === "pick" ? await roster(op) : [row];
      row = await choose(members, node, signal);
      signal.throwIfAborted();
      if (!row) return { cancelled: true };
      if (!members.includes(row) || row.node === node || generation !== stamp ||
          (op === "open" && refs.get(params.ref) !== row)) throw new Error("Invalid selection");
      const expected = await call("open", { target: row.node, revision: row.revision });
      if (!expected.ok || !expected.instance || !expected.grants) throw new Error();
      await open({ module: module.id, node: row.node, path: "/", expected, revision: row.revision }, { signal });
      return { ok: true };
    } finally { selecting = false; }
  };
}

/** Native setup only. A saved group can be edited from any member's page,
 * including when another reviewed machine is temporarily unavailable. */
export async function reviewInstances(request, target, signal) {
  const { machine, module, node } = target;
  const access = (action, fields = {}) => request("/api/v1/instances/access",
    { method: "POST", body: { machine, module, action, ...fields }, signal });
  const { members, groups } = await access("review");
  const group = await sheet("Add to Home Screen", signal, ({ button, finish }) => {
    button("This machine only", () => finish("single"));
    button("Choose machines", () => finish("new"));
    for (const saved of groups) button(`Manage · ${Object.values(saved.names).join(", ")} · ${saved.id.slice(0, 6)}`, () => finish(saved));
  });
  if (!group || group === "single") return group;
  const saved = group === "new" ? null : group;
  const selection = await sheet("Choose machines", signal, ({ add, button, finish }) => {
    add("p", "Each installation uses its own permissions. Check the publisher before including private copies.");
    const rows = [...members];
    for (const [id, receipt] of Object.entries(saved?.members || {})) {
      if (!rows.some(m => m.node === id)) rows.push({ node: id, name: saved.names[id], receipt, state: "unavailable" });
    }
    const boxes = rows.map(m => {
      const label = add("label", "");
      label.style.cssText = "display:block;margin:.8rem 0;cursor:pointer";
      const box = add("input", "", label);
      box.type = "checkbox";
      box.checked = saved ? saved.members[m.node] === m.receipt : m.node === node;
      const changed = saved?.members[m.node] && !box.checked;
      add("strong", ` ${m.name} · ${m.node}${changed ? " · Review changes" : ""}`, label);
      const details = m.state === "online" ? `${m.version} · ${m.signer || "Private installation"} · ${m.permissions.join(", ") || "No permissions"}` : "Unavailable · keep previous approval";
      add("small", details, label).style.display = "block";
      return { box, m };
    });
    const error = add("p", "");
    error.setAttribute("role", "alert");
    button("Continue", () => {
      const chosen = boxes.filter(b => b.box.checked);
      if (!chosen.length || chosen.length > 17) { error.textContent = "Choose 1–17 machines."; return; }
      finish(Object.fromEntries(chosen.map(({m}) => [m.node, m.receipt])));
    });
    if (saved) button("Disconnect this group", () => {
      if (confirm("Disconnect this group from all its icons?")) finish("delete");
    });
  });
  if (!selection) return null;
  const previous = saved ? { group: saved.id, revision: saved.revision } : {};
  if (selection === "delete") { await access("delete", previous); return null; }
  const same = saved && Object.keys(selection).length === Object.keys(saved.members).length &&
    Object.entries(selection).every(([k, v]) => saved.members[k] === v);
  const grant = same ? await access("restore", previous) : await access("save", { ...previous, members: selection });
  if (![grant.group, grant.revision].every(v => /^[a-f0-9]{32}$/.test(v)) ||
      (saved && saved.id !== grant.group) || Object.keys(selection).length !== Object.keys(grant.members).length ||
      !Object.entries(selection).every(([k, v]) => grant.members[k] === v)) throw new Error("Group changed");
  return { grant, mount: `instances:${module}:${grant.group}:${grant.revision}` };
}

// Existing settings pages send a layout hint without a nonce. The caller
// must still verify the source window and origin. It never authorizes RPC.
export function settingsHeight(message, nonce) {
  if (message?.type !== "orqella:frame-height" || !Number.isFinite(message.height) ||
      (message.nonce !== undefined && message.nonce !== nonce)) return null;
  return Math.max(200, Math.min(20000, Math.round(message.height)));
}

async function moduleLink(target, params, invoke, signal) {
  const requested = params.node ?? "local";
  identifier(requested);
  const link = { module: params.module, path: params.path || "/", wake: params.wake === true };
  if (requested === "local" || target.id === "local") {
    return invoke("modules.open", { ...link, node: requested === "local" ? target.id : requested });
  }
  // A peer route ID is meaningful only to its owner. Do not try it in the
  // hub's namespace, even if an ID or display name happens to match there.
  const conflict = () => new HubError("target", "Cannot verify this link. Select the machine manually.");
  const resolve = async () => {
    const result = await target.launchTarget({ action: "resolve", node: requested }, signal);
    if (result?.live !== true) throw conflict();
    identifier(result.node);
    return result.node;
  };
  let node;
  let woke = false;
  try {
    node = await resolve();
  } catch (error) {
    signal.throwIfAborted();
    if (!link.wake || error.status !== 409) throw error;
    const cached = await target.launchTarget({ action: "prepare_wake", node: requested }, signal);
    if (cached?.live !== false || cached.node === "local" || cached.node === target.id) throw conflict();
    identifier(cached.node);
    let started = false, completed = false;
    const start = async child => {
      if (started) throw conflict();
      signal.throwIfAborted();
      started = true;
      const result = await target.launchTarget({ action: "wake", node: requested, expected: cached.node },
        child ? AbortSignal.any([signal, child]) : signal);
      if (!result?.ok || result.node !== cached.node) throw conflict();
      completed = true;
      return result;
    };
    if (await invoke("modules.wake", { node: cached.node, start }) !== true || !completed) {
      throw new HubError("cancelled", "Wake cancelled or machine still offline.");
    }
    signal.throwIfAborted();
    node = await resolve();
    if (node !== cached.node) throw conflict();
    woke = true;
  }
  return invoke("modules.open", { ...link, node, wake: false, woke });
}

function downloadTicket(path, node) {
  if (typeof path !== "string" || path.length > 4096) return;
  const match = /^\/api\/v1\/(?:nodes\/([^/]+)\/)?downloads\/([a-f0-9]{32})(?:\/([^/?#\\]+))?$/.exec(path);
  if (!match || match[1] !== (node === "local" ? undefined : identifier(node))) return;
  try {
    if (new URL(path, "https://hub.invalid").pathname !== path ||
        /[/\\\x00-\x1f\x7f]/.test(decodeURIComponent(match[3] || ""))) return;
    return match[2];
  } catch { return; }
}

// A positive answer means the client accepted delivery, not that the user
// saved the file. Never retry a native refusal through another transport.
export function createDownload(host = globalThis) {
  const adapter = discoverAdapter(host);
  const native = typeof adapter.download === "function";
  if (!native && (["ios", "android"].includes(adapter.client) || !host.document?.body)) return;
  return (file, { target, signal }) => {
    signal.throwIfAborted();
    if (!downloadTicket(file?.url, target)) return false;
    if (native) return adapter.download(file.url, file.filename) === true;
    const href = adapter.documentUrl?.(file.url) ?? file.url;
    const url = new URL(href, host.location.origin);
    if (url.origin !== host.location.origin || url.pathname !== file.url ||
        url.username || url.password || url.hash) return false;
    const { document } = host;
    const anchor = document.createElement("a");
    anchor.href = href;
    anchor.referrerPolicy = "no-referrer";
    anchor.hidden = true;
    // Desktop intercepts top-level attachments. Other clients use a hidden
    // child so a failed transfer cannot replace the current dashboard.
    if (adapter.client !== "desktop") {
      const frame = document.createElement("iframe");
      anchor.target = frame.name = `orqella-download-${host.crypto.randomUUID()}`;
      frame.hidden = true;
      frame.tabIndex = -1;
      frame.setAttribute("aria-hidden", "true");
      document.body.appendChild(frame);
      host.setTimeout(() => frame.remove(), 30 * 60 * 1000);
    }
    document.body.appendChild(anchor);
    try { anchor.click(); } finally { anchor.remove(); }
    return true;
  };
}

export async function dispatchModuleRequest(options) {
  const { signal: documentSignal, timeoutMs = 310000 } = options;
  documentSignal.throwIfAborted();
  if (!Number.isSafeInteger(timeoutMs) || timeoutMs < 1 || timeoutMs > 310000) {
    throw new HubError("options", "Invalid host action timeout");
  }
  const deadline = new AbortController();
  const signal = AbortSignal.any([documentSignal, deadline.signal]);
  const timer = setTimeout(() => deadline.abort(new HubError("timeout",
    "Host action timed out. Check the result before retrying.")), timeoutMs);
  let cancel;
  try {
    const cancelled = new Promise((_, reject) => {
      cancel = () => reject(signal.reason);
      signal.addEventListener("abort", cancel, { once: true });
    });
    return await Promise.race([dispatch({ ...options, signal, documentSignal }), cancelled]);
  } finally {
    clearTimeout(timer);
    signal.removeEventListener("abort", cancel);
  }
}

async function dispatch({ target, module, request, handlers = {}, signal, documentSignal, microphone }) {
  signal.throwIfAborted();
  if (!module.enabled || (module.remote_node || "local") !== target.id) {
    throw new HubError("scope", "Module is unavailable on this machine");
  }
  const { method, params = {} } = request;
  if (typeof method !== "string" || !Object.hasOwn(hostMethods, method)) {
    throw new HubError("unsupported", "Unknown module API method");
  }
  const { route, grants, action } = hostMethods[method];
  if (!params || typeof params !== "object" || Array.isArray(params)) {
    throw new HubError("arguments", "Expected a parameter object");
  }
  if (method === "hooks.run" && !["agent.prompt", "conversation.open"].includes(params.name)) {
    throw new HubError("unsupported", "Unknown module hook");
  }
  if (method === "proxy.status" || method === "proxy.configure") identifier(params.mount);
  // Stop must always release active tracks, even after withdrawal. The
  // recorder checks the initiating grant again before returning any data.
  if (method !== "media.record.stop") {
    for (const name of grants) requireGrant(module, name.includes("{mount}") ? name.replace("{mount}", params.mount) : name);
  }
  if (action && typeof handlers[action] !== "function") {
    throw new HubError("unsupported", `Unsupported action: ${action}`);
  }
  const invoke = async (name, payload) => {
    signal.throwIfAborted();
    if (typeof handlers[name] !== "function") throw new HubError("unsupported", `Unsupported action: ${name}`);
    // Native and UI callbacks may include transport details in their replies
    // or exceptions. Only return documented fields to the module.
    try {
      const result = await handlers[name](payload, { module: module.id, target: target.id, signal, documentSignal });
      if (name === "external.open") return result?.ok === true ? { ok: true } : { ok: false, pending: result?.pending === true };
      if (name === "shell.fullscreen") return { ok: result?.ok === true };
      if (name === "module.open" || name === "modules.open") {
        if (result?.ok !== true) throw new Error();
        if (name === "module.open") return { ok: true, module: module.id, path: payload.path };
        return { ok: true, module: payload.module, node: payload.node, path: payload.path, woke: result.woke === true };
      }
      if (name === "system.pick_directory" && result?.path && typeof result.path !== "string") throw new Error();
      return result;
    } catch {
      signal.throwIfAborted();
      if (method === "instances.act") throw new HubError("action", "Action cancelled or outcome unknown. Check the destination before retrying.");
      throw new HubError("action", `Could not complete ${name}.`);
    }
  };
  if (route === "ui") {
    if (action === "instances") {
      if (module.instances?.navigation !== 1 || !module.instance_id || !module.has_page) {
        throw new HubError("unsupported", "Instance navigation is unavailable.");
      }
      const op = method.slice("instances.".length);
      const fields = ["act", "query"].includes(op) ? ["ref", "operation", "input"] : op === "open" ? ["ref"] : [];
      if (Object.keys(params).some(key => !fields.includes(key)) ||
          (fields.length && typeof params.ref !== "string") ||
          (fields.length > 1 && typeof params.operation !== "string")) throw new HubError("arguments", "Invalid instance selection.");
      return invoke("instances", { op, params, module, nonce: request.nonce });
    }
    const [permission] = grants;
    async function checkGrant(checkSignal = signal) {
      signal.throwIfAborted();
      requireGrant(module, permission);
      const current = await target.detail(module.id, checkSignal);
      signal.throwIfAborted();
      if (!current.enabled || current.manifest.id !== module.id || current.manifest.version !== module.version ||
          current.instance_id !== module.instance_id) {
        throw new HubError("disabled", "Module is disabled or changed");
      }
      requireGrant({ ...current.manifest, granted_permissions: current.granted_permissions }, permission);
      if (module.grant_ids?.[permission] !== current.grant_ids?.[permission]) {
        throw new HubError("permission", `${permission} access changed during this request.`);
      }
    }
    if (permission === "media.record") {
      if (!microphone) throw new HubError("unsupported", "Microphone recording unavailable");
      return method === "media.record.start" ? microphone.start(documentSignal, checkGrant, signal) : microphone.stop(documentSignal);
    }
    if (permission) await checkGrant();
    if (method === "system.pick_directory") {
      const destination = params.node || "local";
      if (target.id !== "local" && !["local", target.id].includes(destination)) {
        throw new HubError("scope", "A peer can only pick a folder on its own machine");
      }
      const node = target.id === "local" ? destination : target.id;
      identifier(node);
      const chosen = await invoke(method, { node, verify: checkGrant,
        title: typeof params.title === "string" ? params.title : "",
        start: typeof params.start === "string" ? params.start : "" });
      if (chosen?.path) await checkGrant();
      return chosen?.path ? { path: chosen.path } : { cancelled: true };
    }
    if (method === "external.open") {
      return invoke(method, { url: externalUrl(params.url).href });
    }
    if (method === "module.open" || method === "modules.open") {
      const id = method === "module.open" ? module.id : params.module;
      const path = params.path ?? "/";
      documentPath(target.id, id, "page", path);
      if (method === "modules.open") {
        return moduleLink(target, params, invoke, signal);
      }
      if (!module.has_page) throw new HubError("unsupported", "This module has no page.");
      return invoke(method, { path });
    }
    if (typeof params.enabled !== "boolean") throw new HubError("field", "Expected a fullscreen boolean.");
    return invoke(method, { enabled: params.enabled });
  }
  if (method === "app.open") {
    identifier(params.mount);
    identifier(params.node ?? "local");
  }
  const rpc = () => target.rpc(module.id, method, params, signal, module.grant_ids, module.instance_id);
  if (method === "download.prepare") {
    try {
      const { result, error } = await rpc();
      const { url, filename, size, content_type } = result;
      const id = downloadTicket(url, target.id);
      if (error || !id || id !== result.id || typeof filename !== "string" || !filename.trim() ||
          filename.length > 360 || /[/\\\x00-\x1f\x7f]/.test(filename) || filename.includes(id) ||
          (size != null && (!Number.isSafeInteger(size) || size < 0)) ||
          (content_type != null && (typeof content_type !== "string" || content_type.length > 1024 ||
            /[\x00-\x1f\x7f]/.test(content_type) || content_type.includes(id)))) throw new Error();
      if (await invoke("download", { url, filename, size, content_type }) !== true) throw new Error();
      return { filename, size, content_type };
    } catch {
      signal.throwIfAborted();
      throw new Error("Could not start the download.");
    }
  }
  const { result, error } = await rpc();
  signal.throwIfAborted();
  if (error) throw new Error(error);
  if (method === "app.open") {
    if (result?.mount !== params.mount || !result.node ||
        ((params.node || "local") === "local" && result.node !== target.id) ||
        (target.id === "local" && result.node !== (params.node || "local"))) {
      throw new HubError("scope", "Unexpected application destination.");
    }
    await invoke("app.open", result);
    return { ok: true };
  }
  if (method === "hooks.run" && result?.open) {
    try {
      if (await invoke("hook.open", result.open) === false) throw new Error();
    } catch {
      signal.throwIfAborted();
      // Opening is secondary. Don't turn an accepted job into a failed
      // submission or disclose the destination on an adapter failure.
      const { open, ...job } = result;
      return { ...job, open_error: "Could not open the conversation viewer." };
    }
  }
  return result;
}

// A live instance belongs to a single daemon process. Only a peer inventory
// can additionally attest continuity of an enabled installation across boots.
export function sameModuleDocument(previous, next) {
  if (!previous?.enabled || !next?.enabled || previous.id !== next.id ||
      previous.version !== next.version || (previous.remote_node || "local") !== (next.remote_node || "local")) return false;
  if (previous.instance_id === next.instance_id) return true;
  return !!previous.instance_id && !!next.instance_id && !!previous.remote_node && previous.remote_node !== "local" &&
    typeof previous.resume_id === "string" && /^[a-f0-9]{64}$/.test(previous.resume_id) &&
    next.resume_id === previous.resume_id && next.browser_origin_id === previous.browser_origin_id &&
    JSON.stringify(next.permissions) === JSON.stringify(previous.permissions) &&
    JSON.stringify(next.frame_origins) === JSON.stringify(previous.frame_origins);
}

// Never attach a new installation's credentials to a running document, even
// for a same-version reinstall. A disconnected view may still contain edits.
export function observeModule(target, module, surface, { grants, replaced, unavailable, paused }) {
  let offered;
  let suspended = false;
  let closed = false;
  const stop = target.watchPermissions?.(module, (current, unverified, withdrawal) => {
    if (closed) return;
    if (!current) {
      closed = true;
      return unavailable(withdrawal);
    }
    const uncertain = suspended && (unverified || !module.instance_id || !current.instance_id || !current.access_revision);
    suspended = false;
    if (uncertain || !sameModuleDocument(module, current) || offered) {
      if (offered && offered.instance_id === current.instance_id && offered.version === current.version) return;
      offered = current;
      replaced({
        version: current.version,
        async review(signal) {
          const items = await target.modules(signal);
          signal?.throwIfAborted();
          const next = items.find(item => item.id === module.id);
          if (closed || offered !== current || !next?.enabled || next.instance_id !== current.instance_id ||
              next.version !== current.version || (next.remote_node || "local") !== target.id) {
            throw new HubError("stale", "The module changed again. Check the latest version.");
          }
          if (!next[`has_${surface}`]) throw new HubError("unavailable", `This version has no ${surface} view.`);
          return next;
        },
      });
      return;
    }
    module = current;
    grants(current);
  }, () => {
    if (closed || offered || suspended) return;
    suspended = true;
    paused?.();
  });
  return () => { closed = true; stop?.(); };
}

/** One deadline per navigation. A load, ping or announcement is not a receipt.
 * Timing out doesn't discard user input or prevent a late acknowledgement. */
export function surfaceStartup(notify, timeout = 15000) {
  if (!Number.isSafeInteger(timeout) || timeout < 1 || timeout > 2147483647) {
    throw new HubError("options", "Invalid module startup timeout");
  }
  let timer, state = "idle";
  function stop() {
    clearTimeout(timer);
    state = "idle";
  }
  return Object.freeze({
    start() {
      stop();
      state = "loading";
      timer = setTimeout(() => { state = "timeout"; notify({ type: "timeout" }); }, timeout);
      notify({ type: "loading" });
    },
    progress(stage) {
      if (state === "loading") notify({ type: "progress", stage });
    },
    ready() {
      if (state === "idle") return;
      stop();
      notify({ type: "ready" });
    },
    failed() {
      if (state === "idle") return;
      stop();
      notify({ type: "error", code: "bootstrap" });
    },
    stop,
  });
}

/** One handle per document container, including duplicate cards on different targets. */
export function mount(container, { hub, module, node, surface = "page", theme, path = "/", standalone = false,
  instanceTabs = false, viewState = false, handlers = {}, microphone, transport, onEvent: listener = () => {}, timeout = 15000 }) {
  const failed = () => console.error("Module surface listener failed");
  function onEvent(event) {
    try { Promise.resolve(listener(event)).catch(failed); } catch { failed(); }
  }
  const startup = surfaceStartup(onEvent, timeout);
  const target = hub.target(node.id);
  const id = module.id;
  if ((module.remote_node || "local") !== target.id) throw new HubError("scope", "Module target mismatch");
  let scoped = { ...module, remote_node: target.id === "local" ? undefined : target.id };
  const policy = createOriginPolicy(hub.adapter);
  if (!policy.usable(scoped)) throw new HubError("isolation", "This client requires an isolated origin");
  const origin = policy.originFor(scoped);
  if (transport && !origin) throw new HubError("isolation", "Custom module transport requires an isolated origin");
  const messageOrigin = policy.messageOrigin(scoped);
  const frame = document.createElement("iframe");
  frame.title = `${module.name} · ${node.name} · ${surface}`;
  frame.sandbox = policy.sandbox(!!origin);
  frame.allow = "clipboard-write; fullscreen";
  let nonce;
  let channel;
  let broker;
  let documentId;
  let unregister;
  let disposed = false;
  let disconnected = false;
  let paused = false;
  let unwatch;
  function resetChannel() {
    channel?.close();
    channel = null;
    documentId = null;
  }
  function sendContext() {
    channel?.update(moduleContext({ module, node, surface, theme, client: hub.adapter.client, isolated: !!origin,
      instances: !!handlers.instances, instanceTabs, standalone, viewState }), module.grant_ids);
  }
  function receive(event) {
    if (disposed || disconnected || paused || !frame.isConnected || event.source !== frame.contentWindow || event.origin !== messageOrigin ||
        hub.state.phase !== "authorized") return;
    if (surface === "settings") {
      const height = settingsHeight(event.data, nonce);
      if (height !== null) return onEvent({ type: "height", height });
    }
    if (event.data?.nonce !== nonce) return;
    if (origin && ["orqella:module-bootstrap", "orqella:module-broker"].includes(event.data.type)) {
      if (event.data.type === "orqella:module-bootstrap" && channel) {
        resetChannel();
        startup.start();
      }
      return broker.receive(event.data, event.ports[0]);
    }
    if (origin && event.data.type === "orqella:module-bootstrap-error") {
      return startup.failed();
    }
    if (event.data.type === "orqella:scroll") return onEvent({ type: "scroll", atTop: !!event.data.atTop });
    if (event.data.type !== "orqella:frame-ready") return;
    if (documentId && event.data.documentId === documentId) return;
    const reloading = !!channel;
    resetChannel();
    if (reloading) startup.start();
    startup.progress("announced");
    documentId = event.data.documentId;
    channel = openModuleChannel({
      frame, nonce, origin: messageOrigin, transport,
      isCurrent: () => !disposed && (paused || hub.state.phase === "authorized"),
      request: (request, signal) => dispatchModuleRequest({ target, module, request, handlers, signal, microphone }),
      onReady: documentId ? startup.ready : undefined,
      onFocus: focused => onEvent({ type: "focus", focused }),
      onShortcut: action => onEvent({ type: "shortcut", action }),
    });
    sendContext();
    startup.progress("context");
    if (!documentId) startup.ready(); // Earlier protocol 1 SDKs have no receipt.
  }
  function navigate(next = "/") {
    if (disposed || disconnected || paused || hub.state.phase !== "authorized") throw new HubError("closed", "Surface is not active");
    if (!module.enabled || !module[`has_${surface}`]) throw new HubError("unavailable", `No ${surface} surface`);
    const fresh = crypto.randomUUID();
    const url = moduleFrameUrl(policy, scoped, surface, next, fresh, hub.adapter);
    resetChannel();
    broker?.close();
    nonce = fresh;
    if (origin) {
      broker = createModuleBroker({
        module: scoped, origin, surface, nonce, transport,
        isCurrent: () => !disposed && frame.isConnected && (paused || hub.state.phase === "authorized"),
      });
    }
    frame.src = url;
    startup.start();
  }
  function update(changes) {
    if (disposed || disconnected) return;
    if (changes.module) {
      const next = changes.module;
      if (!next[`has_${surface}`] || !sameModuleDocument(module, next) ||
          (!module.instance_id && (next.ws_token !== module.ws_token ||
            JSON.stringify(next.grant_ids) !== JSON.stringify(module.grant_ids) ||
            JSON.stringify(next.granted_permissions) !== JSON.stringify(module.granted_permissions))) ||
          next.browser_origin_id !== module.browser_origin_id ||
          (next.remote_node || "local") !== target.id ||
          JSON.stringify(next.frame_origins) !== JSON.stringify(module.frame_origins) ||
          JSON.stringify(next.permissions) !== JSON.stringify(module.permissions)) {
        dispose();
        return;
      }
      module = next;
      onEvent({ type: "access", module });
      scoped = { ...next, remote_node: scoped.remote_node };
      if (!paused) broker?.updateSocketToken(module.ws_token);
    }
    theme = changes.theme ?? theme;
    if (changes.node) {
      if (changes.node.id !== target.id) return dispose();
      node = changes.node;
    }
    sendContext();
  }
  function dispose() {
    if (disposed) return;
    disposed = true;
    startup.stop();
    resetChannel();
    broker?.close();
    unwatch?.();
    unregister?.();
    unsubscribe();
    window.removeEventListener("message", receive);
    frame.onload = null;
    frame.remove();
    onEvent({ type: "closed" });
  }
  const unsubscribe = hub.subscribe(state => {
    if (!["authorized", "reconnecting"].includes(state.phase)) dispose();
  });
  window.addEventListener("message", receive);
  frame.onload = () => {
    frame.contentWindow?.postMessage({ type: "orqella:ping", nonce }, origin || "*");
    startup.progress("loaded");
  };
  try {
    navigate(path);
    container.append(frame);
    unregister = hub.adapter.registerFrame?.({ frame, kind: "module", origin: messageOrigin });
    unwatch = observeModule(target, module, surface, {
      paused() {
        paused = true;
        channel?.pause();
        broker?.pause();
        onEvent({ type: "paused" });
      },
      grants(next) {
        const resuming = paused;
        paused = false;
        if (resuming) {
          broker?.resume();
          channel?.resume();
        }
        update({ module: next });
        if (resuming && !disposed) {
          onEvent({ type: "resumed" });
          frame.contentWindow?.postMessage({ type: "orqella:ping", nonce }, origin || "*");
        }
      },
      replaced(offer) {
        disconnected = true;
        startup.stop();
        resetChannel();
        broker?.close();
        unregister?.();
        unregister = null;
        frame.onload = null;
        onEvent({ type: "replaced", ...offer });
      },
      unavailable(withdrawal) {
        dispose();
        onEvent({ type: "unavailable", ...(withdrawal && { withdrawal }) });
      },
    });
  } catch (error) { dispose(); throw error; }
  return Object.freeze({ frame, navigate, update, dispose });
}
