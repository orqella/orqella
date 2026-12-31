// Orqella Shell Kit 0.1.12 · MIT · browser ES module, no runtime dependencies.
export const version = "0.1.12";
export const recovery = "/__orqella/recovery";

/** Call after rendering usable navigation, before waiting for optional peers. */
export function shellReady() {
  window.dispatchEvent(new Event("orqella:shell-ready"));
}

export class HubError extends Error {
  constructor(code, message, status = 0, details = null) {
    super(message);
    this.name = "HubError";
    this.code = code;
    this.status = status;
    this.details = details;
  }
}

function failure(response, data) {
  const { status } = response;
  const wireCode = [response.headers.get("X-Orqella-Error"), data?.code]
    .find(value => typeof value === "string" && /^[a-z][a-z0-9_]{0,63}$/.test(value));
  const fallback = { 400: "invalid_request", 401: "unauthorized", 403: "forbidden", 404: "unavailable",
    405: "unsupported", 408: "request_timeout", 409: "conflict", 413: "size", 422: "invalid_request",
    428: "review_required", 429: "rate_limited", 502: "target_unavailable", 504: "target_timeout" };
  const message = typeof data === "string" ? data : typeof data?.error === "string" ? data.error : "";
  return new HubError(wireCode || fallback[status] || "http", message || `HTTP ${status}`, status, data);
}

export function discoverAdapter(host = globalThis) {
  const adapter = host.OrqellaClient;
  if (adapter == null) return Object.freeze({ version: 1, client: "browser" });
  if (adapter.version !== 1 || !["browser", "desktop", "android", "ios", "connect"].includes(adapter.client)) {
    throw new HubError("adapter", "Unsupported client adapter");
  }
  return adapter;
}

// Shared hosting is an explicit transport capability, never a URL preference.
export function sharedConnect(adapter, host = globalThis) {
  return adapter?.version === 1 && adapter.client === "connect" && adapter.sharedOrigin === true &&
    adapter === host.OrqellaClient && Object.isFrozen(adapter) && host.parent && host.parent !== host &&
    typeof adapter.documentUrl === "function" && !!adapter.transportId;
}

// Absence only counts in a complete machine list from the hub. A failed
// probe or a 401 from an individual peer is not a withdrawal.
export function targetWithdrawal(nodes, id) {
  if (id === "local") return;
  try { checkedMachines(nodes); } catch { return; }
  const peer = nodes.find(n => n.id === id);
  if (!peer) return "removed";
  if (peer.access_denied === true) return "denied";
}

/** Private presentation state only. The daemon owns shared documents. */
export function createPreferences({ product, hub, installation = globalThis.OrqellaShell?.installation,
  target = "", area = "local" }, host = globalThis) {
  const valid = value => typeof value === "string" && value.length > 0 && value.length <= 256;
  if (!valid(product) || (target !== "" && !valid(target)) || !["local", "session"].includes(area)) {
    throw new HubError("scope", "Invalid preference scope");
  }
  // A missing machine identity must never share a fallback namespace.
  const prefix = valid(hub) && valid(installation) ?
    `orqella.preferences.v1:${[product, installation, hub, target].map(encodeURIComponent).join(":")}:` : null;
  const memory = new Map();
  const listeners = new Set();
  let closed = false;
  const store = () => host[area + "Storage"];
  function check(key) {
    if (!valid(key)) throw new HubError("identifier", "Invalid preference key");
  }
  function write(key, value) {
    check(key);
    if (closed) return false;
    if (prefix) try {
      if (value === null) store().removeItem(prefix + key);
      else store().setItem(prefix + key, value);
      memory.delete(key);
      return true;
    } catch { /* Keep a tab-only overlay, including pending deletions. */ }
    memory.set(key, value);
    return false;
  }
  function changed(event) {
    if (closed || !prefix || (event.key !== null && !event.key.startsWith(prefix))) return;
    try { if (event.storageArea !== store()) return; } catch { return; }
    // Invalidation only: another document may have written again already.
    const key = event.key === null ? null : event.key.slice(prefix.length);
    for (const listener of listeners) {
      try { listener(key); } catch { console.error("Preference listener failed"); }
    }
  }
  return Object.freeze({
    getItem(key) {
      check(key);
      if (closed) return null;
      if (memory.has(key)) return memory.get(key);
      if (prefix) try { return store().getItem(prefix + key); } catch {}
      return null;
    },
    setItem(key, value) {
      if (typeof value !== "string") throw new HubError("field", "Expected a preference string");
      return write(key, value);
    },
    removeItem: key => write(key, null),
    subscribe(listener) {
      if (closed || !prefix) return () => {};
      if (!listeners.size) host.addEventListener("storage", changed);
      listeners.add(listener);
      return () => {
        if (listeners.delete(listener) && !listeners.size) host.removeEventListener("storage", changed);
      };
    },
    close() {
      closed = true;
      if (listeners.size) host.removeEventListener("storage", changed);
      listeners.clear();
      memory.clear();
    },
  });
}

/** Read-only resolution. The daemon checks approval and content again at launch. */
export async function shellChoice(registry, adapter, host = globalThis, signal) {
  const preference = `orqella.shell.choice.v1:${adapter.client}:${registry.hub}`;
  let raw, preferred;
  const official = registry.products.find(p => p.key === registry.official_key && !p.revoked &&
    p.releases[0].approved && p.releases[0].compatible);
  try {
    // A WebView's origin can change on every connection. Never fall back to
    // an unrelated origin's storage when the app owns the preference.
    raw = adapter.dashboardChoice ? await adapter.dashboardChoice(registry.hub, undefined, signal)
      : host.localStorage.getItem(preference);
    const choice = JSON.parse(raw);
    preferred = choice?.key === "embedded" ? official?.key || "embedded" :
      registry.products.find(p => !p.revoked && p.key === choice?.key && p.approval === choice.approval)?.key;
  } catch { /* Missing storage or malformed preference: follow the hub. */ }
  const key = (registry.overrides && preferred) || registry.default;
  const item = registry.products.find(p => p.key === key && !p.revoked);
  const shared = adapter.client === "connect" && adapter.sharedOrigin;
  const supports = (product, attested) => product.clients.includes(adapter.client) &&
    (!shared || (attested === true && product.profiles.includes("connect-shared-origin")));
  const release = item?.releases[0];
  const allowed = key === "embedded" || !!(release?.approved && release.compatible &&
    supports(release.product, release.connect_attested));
  return { preference, raw, preferred, official: official?.key, supports, key, allowed };
}

/** Observe normal launches without writing preferences or activating a product. */
export function watchShell(hub, info, render) {
  const current = window.OrqellaShell;
  const id = info.config?.machine_id;
  if (!current || !id || !info.platform?.features?.includes("shell.products")) return () => {};
  const { adapter } = hub;
  const events = new AbortController();
  let active, previous, offered, preference;
  function destination(registry, choice) {
    preference = choice.preference;
    if (registry.development) {
      if (adapter.client === "connect" && adapter.sharedOrigin) return ["recovery", "Shells and recovery"];
      return [current.development ? "current" : "development", "Development preview"];
    }
    if (!choice.allowed) return [`blocked:${choice.key}`, "Shells and recovery"];
    if (choice.key === "embedded") {
      const same = !current.development && !current.generation && current.version === registry.embedded_version;
      return [same ? "current" : `embedded:${registry.embedded_version}`, `Official · embedded ${registry.embedded_version}`];
    }
    const item = registry.products.find(p => p.key === choice.key);
    const { product, generation, version } = item.releases[0];
    const source = item.origin.kind === "local" ? "local" : `${item.origin.repository} · ${item.signer.slice(0, 12)}`;
    return [generation === current.generation ? "current" : `${item.key}:${generation}`,
      `${product.name} ${version} · ${source}`];
  }
  function hide() {
    if (offered) render(null);
    offered = undefined;
  }
  async function check(expected) {
    if (events.signal.aborted || document.hidden || hub.state.phase !== "authorized") return false;
    active?.abort();
    const request = active = new AbortController();
    try {
      const registry = await hub.request("/api/v1/shell/products", { signal: request.signal });
      if (request.signal.aborted || document.hidden || hub.state.phase !== "authorized") return false;
      if (registry.hub !== id) return false;
      const choice = await shellChoice(registry, adapter, window, request.signal);
      if (request.signal.aborted || document.hidden || hub.state.phase !== "authorized" ||
        (adapter.dashboardChoice && choice.raw === undefined)) return false;
      const [key, label] = destination(registry, choice);
      // A deliberate temporary launch can differ from the normal destination
      // from the start. Notify only about a subsequent change to that choice.
      const before = previous;
      previous = key;
      if (key !== before) {
        hide();
        if (before !== undefined && key !== "current") {
          const notice = Object.freeze({
            label,
            later() { if (offered === notice) hide(); },
            async reload() {
              if (offered !== notice || !await check(notice) || offered !== notice) return false;
              window.location.reload();
              return true;
            },
          });
          offered = notice;
          render(notice);
        }
      }
      return !!expected && expected === offered;
    } catch {
      // A transient outage is not a change of selection. Never navigate
      // using the last successful response.
      return false;
    } finally { if (request === active) active = undefined; }
  }
  const refresh = () => { void check(); };
  const options = { signal: events.signal };
  const timer = setInterval(refresh, 30000);
  const unsubscribe = hub.subscribe(({ phase }) => {
    if (["locked", "incompatible", "closed"].includes(phase)) stop();
  });
  function stop() {
    clearInterval(timer);
    unsubscribe();
    events.abort();
    active?.abort();
    hide();
  }
  window.addEventListener("storage", event => {
    if (!preference || event.key === null || event.key === preference) refresh();
  }, options);
  for (const event of ["focus", "online", "orqella:shell-changed"]) window.addEventListener(event, refresh, options);
  document.addEventListener("visibilitychange", refresh, options);
  window.addEventListener("pagehide", event => {
    if (event.persisted) active?.abort();
    else stop();
  }, options);
  window.addEventListener("pageshow", refresh, options);
  refresh();
  return stop;
}

async function readBytes(response, limit, signal, consume) {
  if (Number(response.headers.get("content-length")) > limit) {
    void response.body?.cancel().catch(() => {});
    throw new HubError("size", "Hub response exceeds the limit", response.status);
  }
  if (!response.body) return 0;
  const reader = response.body.getReader();
  const cancel = () => { void reader.cancel().catch(() => {}); };
  signal.addEventListener("abort", cancel, { once: true });
  let size = 0;
  try {
    for (;;) {
      const { value, done } = await reader.read();
      signal.throwIfAborted();
      if (done) break;
      size += value.byteLength;
      if (size > limit) {
        throw new HubError("size", "Hub response exceeds the limit", response.status);
      }
      const ready = consume(value, signal);
      if (ready?.then) {
        // Backpressure belongs to the consumer but it cannot extend the deadline.
        await new Promise((resolve, reject) => {
          const abort = () => reject(signal.reason);
          if (signal.aborted) abort();
          else signal.addEventListener("abort", abort, { once: true });
          Promise.resolve(ready).then(resolve, reject).finally(() => signal.removeEventListener("abort", abort));
        });
      }
    }
    return size;
  } catch (error) {
    cancel();
    throw error;
  } finally {
    signal.removeEventListener("abort", cancel);
    reader.releaseLock();
  }
}

async function decode(response, limit, signal, stream) {
  const type = response.headers.get("content-type")?.split(";")[0].trim().toLowerCase();
  if (stream && response.ok) {
    const range = response.headers.get("content-range");
    const interval = /^bytes (\d+)-(\d+)\/(\d+|\*)$/.exec(range);
    const start = Number(interval?.[1]), end = Number(interval?.[2]);
    const validRange = stream.range && response.status === 206 && start === stream.range.start &&
      Number.isSafeInteger(end) && end >= start && (stream.range.end === undefined || end <= stream.range.end) &&
      (interval[3] === "*" || Number(interval[3]) > end);
    if ((stream.zip && type !== "application/zip") || !response.body ||
        (stream.range ? !validRange : response.status !== 200 || range !== null)) {
      void response.body?.cancel().catch(() => {});
      throw new HubError("invalid_response", "Unexpected file representation", response.status);
    }
    const size = await readBytes(response, limit, signal, async chunk => {
      try { await stream.onChunk(chunk, signal); }
      catch { throw new HubError("sink", "File consumer failed"); }
    });
    if ((stream.range && size !== end - start + 1) ||
        (!response.headers.has("content-encoding") && response.headers.has("content-length") &&
          Number(response.headers.get("content-length")) !== size)) {
      throw new HubError("invalid_response", "Incomplete file response", response.status);
    }
    return Object.freeze({ size, type: type || "application/octet-stream", range, status: response.status });
  }
  if (stream) {
    // File errors may include a private URL. Do not echo or buffer the body.
    void response.body?.cancel().catch(() => {});
    return null;
  }
  if (response.status === 204 || !response.body) return null;
  if (response.ok && type !== "application/json" && !type?.endsWith("+json")) {
    void response.body.cancel().catch(() => {});
    throw new HubError("invalid_response", "Expected JSON from the hub", response.status);
  }
  const decoder = new TextDecoder();
  let text = "";
  await readBytes(response, limit, signal, value => {
    text += decoder.decode(value, { stream: true });
  });
  text += decoder.decode();
  if (!text) return null;
  try { return JSON.parse(text); } catch {
    if (!response.ok) return text;
    throw new HubError("invalid_response", "Expected JSON from the hub", response.status);
  }
}

function segment(value) {
  if (typeof value !== "string" || !value || value === "." || value === ".." || /[/\\%\p{Cc}]/u.test(value)) {
    throw new HubError("identifier", "Invalid target identifier");
  }
  return encodeURIComponent(value);
}

function apiParts(value) {
  if (typeof value !== "string" || !/^\d+(\.\d+){0,2}$/.test(value)) return;
  const parts = value.split(".").map(Number);
  if (parts.every(Number.isSafeInteger)) return [...parts, 0, 0].slice(0, 3);
}

function before(a, b) {
  const first = a.findIndex((part, i) => part !== b[i]);
  return first !== -1 && a[first] < b[first];
}

function contains(values, name) {
  return Array.isArray(values) && values.includes(name);
}

// A diagnostic, never a reusable authorization. Check the descriptor attached
// to this HTML response, not the next selection returned by /info.
function documentSupport(descriptor, adapter, platform, current, profile) {
  const product = descriptor?.product;
  const min = apiParts(descriptor?.api_min), max = apiParts(descriptor?.api_max);
  if (!product || !min || !max) return "unknown";
  if (before(current, min) || before(max, current) || product.adapter !== adapter.version ||
      product.adapter !== platform.adapter || product.sdk !== platform.local?.sdk ||
      product.broker !== platform.local?.broker || !contains(product.clients, adapter.client) ||
      (adapter.client === "connect" && adapter.sharedOrigin && !contains(product.profiles, "connect-shared-origin")) ||
      !contains(product.profiles, profile) || !contains(platform.profiles, profile)) return "unsupported";
  return "available";
}

function checkedInventory(modules, id) {
  if (!Array.isArray(modules) || modules.some(item => typeof item?.id !== "string" || !item.id ||
      (item.remote_node ?? "local") !== id) || new Set(modules.map(item => item.id)).size !== modules.length) {
    throw new HubError("invalid_response", "Invalid target inventory");
  }
  return modules;
}

/** One navigation cursor per view. Independent cards never cancel one another. */
export function createInventory(hub) {
  let active, generation = 0, closed = false;
  function invalidate() {
    active?.abort();
    active = undefined;
  }
  const unsubscribe = hub.subscribe(state => {
    if (state.phase !== "authorized") invalidate();
  });
  return Object.freeze({
    async select(id, signal) {
      if (closed) throw new HubError("closed", "Inventory closed");
      const target = hub.target(id);
      invalidate();
      active = new AbortController();
      const token = ++generation;
      const current = signal ? AbortSignal.any([signal, active.signal]) : active.signal;
      const modules = await target.modules(current);
      if (current.aborted || token !== generation) throw new HubError("stale", "Selection changed");
      checkedInventory(modules, id);
      return Object.freeze({ target, modules, generation: token, signal: current });
    },
    close() {
      if (closed) return;
      closed = true;
      invalidate();
      unsubscribe();
    },
  });
}

function checkedMachines(nodes) {
  const ids = new Set();
  if (!Array.isArray(nodes)) throw new HubError("invalid_response", "Invalid machine inventory");
  for (const node of nodes) {
    if (!node || typeof node.name !== "string" || typeof node.online !== "boolean" || ids.has(node.id) ||
        (node.access_denied !== undefined && typeof node.access_denied !== "boolean")) {
      throw new HubError("invalid_response", "Ambiguous machine inventory");
    }
    segment(node.id);
    ids.add(node.id);
  }
  if (!ids.has("local")) throw new HubError("invalid_response", "Incomplete machine inventory");
  return nodes;
}

export function machineLabels(nodes) {
  return checkedMachines(nodes).map(node => Object.freeze({ ...node, label: `${node.name} · ${node.id}` }));
}

/** A session owns its checks and requests. No proof is retained between calls. */

const scopedUuid = value => typeof value === "string"
  && /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(value)
  && value !== "00000000-0000-0000-0000-000000000000";
const scopeIdentifier = /^[A-Za-z0-9][A-Za-z0-9._-]{0,95}$/;
const scopeBoard = /^(?!\.{1,2}$)[A-Za-z0-9._-]{1,80}$/;
const exactKeys = (value, keys) => value && typeof value === "object" && !Array.isArray(value)
  && Object.keys(value).length === keys.length && keys.every(key => Object.hasOwn(value, key));
function scopedRecoveryScope(value) {
  if (!exactKeys(value, ["version", "installation", "approval", "generation", "device", "destination"])
      || value.version !== 1 || !scopedUuid(value.installation) || !scopedUuid(value.approval)
      || !scopedUuid(value.generation) || !scopedUuid(value.device)
      || !exactKeys(value.destination, ["kind", "id"])
      || !["module", "app", "board"].includes(value.destination.kind)
      || typeof value.destination.id !== "string"
      || !(value.destination.kind === "board" ? scopeBoard : scopeIdentifier).test(value.destination.id)) {
    throw new HubError("scope", "Invalid scoped approval recovery scope.");
  }
  return Object.freeze({
    version: 1, installation: value.installation, approval: value.approval,
    generation: value.generation, device: value.device,
    destination: Object.freeze({ kind: value.destination.kind, id: value.destination.id }),
  });
}
const sameRecoveryScope = (a, b) => a.version === b.version
  && a.installation === b.installation && a.approval === b.approval
  && a.generation === b.generation && a.device === b.device
  && a.destination.kind === b.destination.kind && a.destination.id === b.destination.id;
const sessionKey = /^[0-9a-f]{64}$/;

export function createSession({ host = globalThis, adapter = discoverAdapter(host), onState = () => {},
  timeout = 15000, transport = host.fetch.bind(host), scopedApproval = false } = {}) {
  if (scopedApproval !== false && scopedApproval !== true) {
    throw new HubError("options", "Invalid scoped approval option.");
  }
  let scopedScope;
  let state = Object.freeze({ phase: "starting", kind: "local" });
  let checking;
  let starting;
  let rechecking;
  let retry;
  let revision;
  let suspended = false;
  let pauseGeneration = 0;
  let adoption;
  let generation = 0;
  let checkedNavigation;
  let verifiedWake;
  let localWatch;
  const watches = new Map();
  const inflight = new Set();
  const listeners = new Set();
  function notify(listener) {
    try { Promise.resolve(listener(state)).catch(() => console.error("Session listener failed")); }
    catch { console.error("Session listener failed"); }
  }
  function cancelAdoption() {
    if (!adoption) return;
    const active = adoption;
    adoption = undefined;
    active.controller.abort();
  }
  function transition(phase, code, kind = state.kind) {
    if (state.phase !== "closed") {
      const previous = state.phase;
      if (adoption && (phase !== "reconnecting" || !suspended)) cancelAdoption();
      state = Object.freeze({ phase, kind, code });
      clearTimeout(retry);
      if (previous === "authorized" && phase !== "authorized") {
        generation++;
        checkedNavigation = undefined;
        verifiedWake = undefined;
        localWatch = undefined;
        for (const control of inflight) control.abort();
      }
      if (phase === "reconnecting" && revision) {
        for (const watch of watches.values()) watch.pause();
        if (!suspended) retry = setTimeout(check, 3000);
      } else if (phase === "authorized" && previous === "reconnecting") {
        for (const watch of watches.values()) watch.resume();
      } else if (phase !== "authorized") {
        for (const watch of watches.values()) watch.stop();
        revision = undefined;
      }
      for (const listener of listeners) notify(listener);
      notify(onState);
    }
    return state;
  }
  async function send(path, { method = "GET", body, signal, headers, stream, limit = 8 * 1024 * 1024, timeoutMs = timeout } = {},
    headerRevision = revision) {
    if (state.phase === "closed") throw new HubError("closed", "The session has closed");
    if (signal?.aborted) throw new HubError("cancelled", "Request cancelled");
    if (!Number.isSafeInteger(limit) || limit < 1 || !Number.isSafeInteger(timeoutMs) || timeoutMs < 1 || timeoutMs > 2147483647) {
      throw new HubError("options", "Invalid request limit or timeout");
    }
    const control = new AbortController();
    inflight.add(control);
    const abort = () => control.abort();
    signal?.addEventListener("abort", abort, { once: true });
    const timer = setTimeout(abort, timeoutMs);
    try {
      const binary = method === "POST" && body instanceof Uint8Array &&
        (path === "/api/v1/modules/import" ? "application/zip" : path === "/api/v1/shell/package" && "application/gzip");
      const pending = transport(path, {
        method, cache: "no-store", credentials: "same-origin", redirect: "error", signal: control.signal,
        headers: { "X-Orqella": "1", ...headers,
          ...(headerRevision && path.startsWith("/api/v1/") && { "X-Orqella-Session-Revision": headerRevision }),
          ...(body === undefined ? {} : { "Content-Type": binary || "application/json" }) },
        body: body === undefined || binary ? body : JSON.stringify(body),
      });
      // Custom clients can ignore cancellation or return synthetic streaming
      // responses. A deadline still settles the caller and retires the read.
      const response = await new Promise((resolve, reject) => {
        const cancelled = () => reject(control.signal.reason);
        if (control.signal.aborted) cancelled();
        else control.signal.addEventListener("abort", cancelled, { once: true });
        Promise.resolve(pending).then(value => {
          control.signal.removeEventListener("abort", cancelled);
          if (control.signal.aborted) void value?.body?.cancel().catch(() => {});
          else resolve(value);
        }, reject);
      });
      if (control.signal.aborted) throw control.signal.reason;
      const data = await decode(response, limit, control.signal, stream);
      if (control.signal.aborted) throw new Error();
      if (!response.ok) throw failure(response, data);
      return data;
    } catch (error) {
      if (error instanceof HubError) throw error;
      if (signal?.aborted || state.phase === "closed" || (control.signal.aborted && state.phase === "locked")) {
        throw new HubError("cancelled", "Request cancelled");
      }
      if (control.signal.aborted) throw new HubError("timeout", "Hub request timed out");
      throw new HubError("network", "Could not reach the hub");
    } finally {
      clearTimeout(timer);
      signal?.removeEventListener("abort", abort);
      inflight.delete(control);
    }
  }
  function status() {
    checking ??= send("/__orqella/session", { limit: 65536 }).then(value => {
      if (typeof value?.privileged !== "boolean") throw new HubError("network", "Session status unavailable");
      return value;
    }).finally(() => { checking = undefined; });
    return checking;
  }
  function authorize(session) {
    if (suspended) return state;
    const next = session.session_revision;
    if (revision && next !== revision) return transition("locked", "session_changed");
    revision = typeof next === "string" && /^[0-9a-f]{64}$/.test(next) ? next : undefined;
    return transition("authorized");
  }
  async function start() {
    const { location, history } = host;
    const params = new URLSearchParams(location.hash.slice(1));
    const native = params.get("orqella_native");
    const proof = params.get("orqella_bootstrap");
    if (native || proof) history.replaceState(null, "", location.pathname + location.search);
    const kind = native || ["android", "ios", "desktop"].includes(adapter.client) ? "native" : "local";
    transition("starting", undefined, kind);
    try {
      const session = await status();
      if (session.dashboard === false) return transition("locked", "dashboard_disabled");
      if (session.privileged) return authorize(session);
      if (session.reconnect_required) return transition("locked", "reconnect_required");
      if (!native && !proof && !session.tailnet) return transition("locked", "proof_required");
      transition("exchanging", undefined, native ? "native" : proof ? "local" : "tailnet");
      await send(`/__orqella/${native ? "native-session" : proof ? "bootstrap" : "tailnet-session"}`, {
        method: "POST", headers: proof && !native ? { "X-Orqella-Bootstrap": proof } : {},
        body: native ? { code: native } : undefined, limit: 65536,
      });
      const verified = await status();
      if (verified.dashboard === false) return transition("locked", "dashboard_disabled");
      if (!verified.privileged) return transition("locked", "cookie");
      return authorize(verified);
    } catch (error) {
      return transition(error.status ? "locked" : "reconnecting", error.code);
    }
  }
  function connect() {
    if (["closed", "incompatible"].includes(state.phase)) return Promise.resolve(state);
    if (rechecking) return rechecking;
    if (state.phase === "authorized" || revision) return check();
    starting ??= start().finally(() => { starting = undefined; });
    return starting;
  }
  async function verify() {
    try {
      const session = await status();
      if (session.dashboard === false) return transition("locked", "dashboard_disabled");
      if (state.phase === "locked" && session.privileged) return state;
      if (session.privileged) return authorize(session);
      return transition("locked", session.reconnect_required ? "reconnect_required" : "expired");
    } catch (error) {
      if (state.phase === "locked") return state;
      if (error.status === 401 || error.status === 403) return transition("locked", error.code);
      if (!revision && state.phase === "authorized") return transition("locked", "continuity_unknown");
      return transition("reconnecting", error.code);
    }
  }
  function check() {
    if (suspended) return Promise.resolve(state);
    if (starting) return starting;
    if (["closed", "incompatible"].includes(state.phase)) return Promise.resolve(state);
    rechecking ??= verify().finally(() => { rechecking = undefined; });
    return rechecking;
  }
  async function exchange(path, options) {
    if (state.phase !== "authorized") throw new HubError("locked", "Verify the hub session first");
    if (!validRequestPath(path)) {
      throw new HubError("path", "Expected a hub API path");
    }
    const current = generation;
    try {
      const result = await send(path, options);
      if (generation !== current) throw new HubError("stale", "Session changed");
      if (path === "/api/v1/info") {
        checkedNavigation = result?.platform?.features?.includes("modules.navigation.checked") === true;
        verifiedWake = contains(result?.platform?.features, "targets.wake.verified");
        localWatch = contains(result?.platform?.local?.features, "modules.permissions.watch");
      }
      return result;
    } catch (error) {
      if (generation === current && (error.status === 401 || error.code === "network" || error.code === "timeout")) await check();
      throw error;
    }
  }
  // Best effort only. This idempotent write may outlive the document, so
  // require both the original layout revision and the verified session.
  function flushLayout(id, profile, base, layout) {
    if (!revision || state.phase !== "authorized" || !["desktop", "mobile"].includes(profile) ||
        !Number.isSafeInteger(base) || base < 0 || !layout || typeof layout !== "object" || Array.isArray(layout)) return;
    try {
      const path = `/api/v1/dashboards/${segment(id)}/layout/${profile}`;
      const body = JSON.stringify({ revision: base, layout });
      if (new TextEncoder().encode(body).byteLength > 65536) return;
      void Promise.resolve(transport(path, {
        method: "PUT", keepalive: true, credentials: "same-origin", cache: "no-store", redirect: "error",
        headers: { "Content-Type": "application/json", "X-Orqella": "1", "X-Orqella-Session-Revision": revision },
        body,
      })).then(response => response.body?.cancel()).catch(() => {});
    } catch { /* Keep the draft until a normal save confirms it. */ }
  }
  async function request(path, { method, body, signal, limit, timeoutMs, review } = {}) {
    const headers = {};
    if (review !== undefined) {
      const uuid = value => typeof value === "string" && /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/.test(value);
      const publisher = path === "/api/v1/shell/publisher" && body &&
        ["product", "repository", "key"].every(key => typeof body[key] === "string" && body[key]);
      const archive = path === "/api/v1/shell/package" && body instanceof Uint8Array;
      if (method !== "POST" || typeof review?.digest !== "string" || !/^[a-f0-9]{64}$/.test(review.digest) ||
          (review.reviewedConnect !== undefined && (!archive || typeof review.reviewedConnect !== "string" ||
            !/^[a-f0-9]{64}$/.test(review.reviewedConnect))) ||
          !(publisher || archive) || (publisher && (review.revision !== undefined || review.repair !== undefined)) ||
          (archive && (!uuid(review.revision) || (review.repair !== undefined && !uuid(review.repair))))) {
        throw new HubError("review", "Invalid dashboard approval");
      }
      headers["X-Orqella-Approve"] = review.digest;
      if (archive) {
        headers["X-Orqella-Revision"] = review.revision;
        if (review.repair) headers["X-Orqella-Repair"] = review.repair;
        if (review.reviewedConnect) headers["X-Orqella-Reviewed-Connect"] = review.reviewedConnect;
      }
    }
    return exchange(path, { method, body, signal, limit, timeoutMs, headers });
  }
  async function stream(path, { onChunk, signal, limit, timeoutMs, range } = {}) {
    const zip = /^\/api\/v1\/(?:nodes\/[^/?]+\/)?modules\/[^/?]+\/export$/.test(path);
    const download = /^\/api\/v1\/(?:nodes\/[^/?]+\/)?downloads\/[^/?]+(?:\/[^/?]+)?$/.test(path);
    if ((!zip && !download) || /%(?:2e|2f|5c)|\/\.{1,2}\//i.test(path) ||
        typeof onChunk !== "function" || !Number.isSafeInteger(limit)) {
      throw new HubError("options", "Expected a file operation, byte limit and chunk handler");
    }
    const headers = {};
    if (range !== undefined) {
      if (!download || !Number.isSafeInteger(range?.start) || range.start < 0 ||
          (range.end !== undefined && (!Number.isSafeInteger(range.end) || range.end < range.start))) {
        throw new HubError("options", "Invalid download range");
      }
      headers.Range = `bytes=${range.start}-${range.end ?? ""}`;
    }
    return exchange(path, { signal, limit, timeoutMs, headers, stream: { zip, range, onChunk } });
  }
  async function describe() {
    const info = await request("/api/v1/info");
    if (info?.api?.current !== "1.1" || info.sdk_protocol !== 1 || info.broker_protocol !== 1) {
      transition("incompatible", "protocol");
      throw new HubError("protocol", "Unsupported hub protocol");
    }
    return info;
  }
  async function availability({ profile = "core", feature, node, targetFeature, action, module, grants = [] } = {}, signal) {
    const result = (state, reason) => Object.freeze({ state, reason });
    signal?.throwIfAborted();
    if (state.phase !== "authorized") {
      return result(state.phase === "locked" ? "unauthorized" : state.phase === "incompatible" ? "unsupported" : "unavailable",
        state.code || state.phase);
    }
    if (((targetFeature || module) && !node) || (grants.length && !module)) throw new HubError("scope", "Specify the target and module");
    if (node !== undefined) segment(node);
    if (module !== undefined) segment(module);
    const original = generation;
    let stage = "hub";
    try {
      const info = await request("/api/v1/info", { signal });
      const current = apiParts(info?.api?.current);
      const platform = info?.platform;
      if (!current || !platform?.local || !Array.isArray(platform.features)) return result("unknown", stage);
      if (current[0] !== 1 || current[1] !== 1 || info.sdk_protocol !== 1 || info.broker_protocol !== 1) {
        return result("unsupported", "protocol");
      }
      if (info.node?.dashboard === false) return result("unavailable", "dashboard_disabled");
      const supported = documentSupport(host.OrqellaShell?.descriptor, adapter, platform, current, profile);
      if (supported !== "available") return result(supported, "document");
      if (feature && !contains(platform.features, feature)) return result("unsupported", "hub_feature");
      if (profile === "workspace" && info.dashboard_document?.current !== 3) return result("unsupported", "workspace");
      if (profile === "apps" && adapter.appUnavailable) return result("unavailable", adapter.appUnavailable);
      if (feature === "apps.handoff" && adapter.openApp && !adapter.verifiedHandoff) return result("unsupported", "handoff");
      if (action && (typeof adapter[action] !== "function" || !Object.hasOwn(adapter, action))) return result("unsupported", "adapter");
      if (node !== undefined) {
        stage = "target";
        const machine = target(node);
        if (node !== "local" && !contains(platform.features, "targets.capabilities")) return result("unknown", stage);
        const caps = node === "local" ? { node, state: "known", support: platform.local } : await machine.capabilities(signal);
        const support = caps?.support;
        const api = apiParts(support?.api);
        if (caps?.state !== "known" || caps.node !== node || !Array.isArray(support?.features) || !api) return result("unknown", stage);
        if (api[0] !== 1 || (targetFeature && !contains(support.features, targetFeature))) {
          return result("unsupported", "target_feature");
        }
        if (module !== undefined) {
          stage = "module";
          if (support.sdk !== 1 || support.broker !== 1) return result("unsupported", "module_protocol");
          const inventory = await machine.modules(signal);
          if (!Array.isArray(inventory)) return result("unknown", stage);
          const matches = inventory.filter(item => item?.id === module);
          if (!matches.length) return result("unavailable", "missing_module");
          const [entry] = matches;
          if (matches.length !== 1 || (entry.remote_node || "local") !== node || !Array.isArray(entry.granted_permissions)) {
            return result("unknown", stage);
          }
          if (entry.enabled !== true) return result("unavailable", "disabled_module");
          if (!grants.every(grant => entry.granted_permissions.includes(grant))) return result("unauthorized", "grant");
        }
      }
      return original === generation ? result("available", "supported") : result("unavailable", "stale");
    } catch (error) {
      signal?.throwIfAborted();
      if (error.status === 401 || error.status === 403 || error.code === "target_unauthorized") return result("unauthorized", stage);
      if (error.code === "unsupported") return result("unsupported", stage);
      if (error.code === "invalid_response" || error.code === "invalid_target_response" || error.status === 405 ||
          (error.status === 404 && error.code !== "unknown_target")) return result("unknown", stage);
      return result("unavailable", stage);
    }
  }
  // One bounded read per active machine, even with duplicate cards. Each
  // subscriber starts from its own inventory cursor (possibly a cached one).
  function watchPermissions(id, module, changed, paused) {
    if ((module.remote_node || "local") !== id) throw new HubError("scope", "Module target mismatch");
    if (!module.enabled) return () => {};
    if (state.phase !== "authorized") throw new HubError("locked", "Verify the hub session first");
    const item = { module, changed, paused };
    let watch = watches.get(id);
    if (!watch) {
      const items = new Set();
      let control = new AbortController();
      const machine = target(id);
      let timer, supported = false, verifying = false;
      let inspectAt = Date.now() + 8000;
      function stop() {
        clearTimeout(timer);
        control.abort();
        items.clear();
        watches.delete(id);
      }
      function pause() {
        if (control.signal.aborted) return;
        clearTimeout(timer);
        control.abort();
        suspend();
      }
      function suspend() {
        supported = false;
        if (verifying) return;
        verifying = true;
        for (const entry of items) {
          try { entry.paused?.(); } catch { console.error("Module pause callback failed"); }
        }
      }
      function resume() {
        if (!control.signal.aborted) return;
        control = new AbortController();
        timer = setTimeout(checkAccess, 0);
      }
      async function inspectPeer(signal) {
        const nodes = checkedMachines(await request("/api/v1/nodes", { signal }));
        if (signal.aborted) return;
        const reason = targetWithdrawal(nodes, id);
        if (reason) {
          const retired = [...items];
          stop();
          for (const entry of retired) {
            try { entry.changed(null, false, reason); }
            catch { console.error("Module access callback failed"); }
          }
          return;
        }
        const peer = Array.isArray(nodes) && nodes.find(n => n?.id === id);
        if (!peer) throw new HubError("invalid_response", "Incomplete machine inventory");
        inspectAt = Date.now() + 8000;
        if (peer.online === false) suspend();
      }
      async function peerWatchFeatures(signal) {
        const caps = await machine.capabilities(signal);
        const support = caps?.support;
        if (caps?.node !== id || caps.state !== "known" ||
            typeof support?.api !== "string" || !/^1\.\d+$/.test(support.api) ||
            support.sdk !== 1 || support.broker !== 1 ||
            !contains(support.features, "modules.permissions.watch")) return null;
        return support.features;
      }
      async function checkAccess() {
        const { signal } = control;
        if (signal.aborted) return;
        let delay = 100;
        try {
          const modern = [...items].some(entry => entry.module.instance_id && entry.module.access_revision);
          if (id !== "local" && (verifying || Date.now() >= inspectAt)) {
            await inspectPeer(signal);
            if (signal.aborted) return;
          }
          if (!supported) {
            if (!verifying && !modern) {
              if (id !== "local") delay = 8000;
              return;
            }
            if (localWatch === undefined) await request("/api/v1/info", { signal });
            const available = localWatch && (id === "local" || await peerWatchFeatures(signal));
            if (signal.aborted) return;
            if (!available && !verifying) {
              if (id !== "local") delay = 8000;
              return;
            }
            supported = !!available;
          }
          if (signal.aborted) return;
          const after = items.values().next().value.module.access_revision;
          if (!verifying && after && [...items].every(entry => entry.module.access_revision === after)) {
            const result = await request(`/api/v1/nodes/${segment(id)}/module-access?after=${encodeURIComponent(after)}`,
              { signal, timeoutMs: 10000, limit: 256 });
            if (result?.revision === after && [...items].every(entry => entry.module.access_revision === after)) return;
          }
          // New subscribers may have a newer snapshot than an already
          // in-flight inventory request. Never roll them back to its answer.
          const reviewing = [...items];
          const inventory = await machine.modules(signal);
          if (signal.aborted) return;
          if (inventory.some(entry => typeof entry.enabled !== "boolean")) {
            throw new HubError("invalid_response", "Incomplete module inventory");
          }
          // A boot may have changed peer support. Recheck once for this
          // entire batch before accepting continuity across live instances.
          const resuming = id !== "local" && reviewing.some(({ module }) =>
            module.resume_id && inventory.some(m => m.id === module.id &&
              m.instance_id !== module.instance_id && m.resume_id === module.resume_id));
          if (resuming) {
            const features = await peerWatchFeatures(signal);
            if (signal.aborted) return;
            if (!contains(features, "modules.surfaces.resume")) {
              for (const entry of inventory) delete entry.resume_id;
            }
          }
          for (const entry of reviewing) {
            if (!items.has(entry)) continue;
            const previous = entry.module;
            const current = inventory.find(m => m.id === previous.id);
            const active = current?.enabled && (current.remote_node || "local") === id;
            if (!active) items.delete(entry);
            else {
              entry.module = current;
              if (!verifying && current.instance_id === previous.instance_id && current.version === previous.version &&
                  current.config_revision === previous.config_revision &&
                  current.permission_revision === previous.permission_revision && current.ws_token === previous.ws_token) continue;
            }
            try { entry.changed(active ? current : null, verifying && !supported); }
            catch { console.error("Module permission callback failed"); }
          }
          verifying = false;
          if (!items.size) stop();
          else if (!supported && id !== "local") delay = 8000;
        } catch {
          // Retry reads only. A transport failure isn't evidence of removal.
          delay = 3000;
          if (!signal.aborted && id !== "local" && !verifying) {
            suspend();
            try { await inspectPeer(signal); } catch { /* Still unverified. */ }
          }
        } finally {
          if (!signal.aborted && (supported || delay > 100)) timer = setTimeout(checkAccess, delay);
        }
      }
      watch = { items, stop, pause, resume };
      watches.set(id, watch);
      timer = setTimeout(checkAccess, 0);
    }
    watch.items.add(item);
    return () => {
      if (watch.items.delete(item) && !watch.items.size) watch.stop();
    };
  }
  function target(id) {
    const root = `/api/v1/nodes/${segment(id)}`;
    const modules = root + "/modules";
    return Object.freeze({
      id, modules: async signal => checkedInventory(await request(modules, { signal }), id),
      watchPermissions: (module, changed, paused) => watchPermissions(id, module, changed, paused),
      savePermissions: (module, body, signal) => request(`${modules}/${segment(module)}/permissions/reviewed`,
        { method: "POST", body, signal, timeoutMs: 300000 }),
      saveConfig: (module, body, signal) => request(`${modules}/${segment(module)}/config/checked`,
        { method: "POST", body, signal, timeoutMs: 300000 }),
      capabilities: signal => request(`${root}/capabilities`, { signal, limit: 65536 }),
      probe: async signal => checkedMachines(await request(`${root}/probe`, { method: "POST", body: {}, signal })),
      async launchTarget(body, signal) {
        if (checkedNavigation === undefined) await request("/api/v1/info", { signal });
        if (!checkedNavigation) throw new HubError("unsupported", "Update the hub or select the machine manually.");
        return request(`${root}/launch-target`, {
          method: "POST", body, signal, limit: 4096, timeoutMs: body.action === "wake" ? 65000 : 15000,
        });
      },
      async detail(module, signal) {
        if (id === "local") return request(`/api/v1/modules/${segment(module)}`, { signal });
        const inventory = checkedInventory(await request(modules, { signal }), id);
        const entry = inventory.find(item => item.id === module);
        if (!entry) throw new HubError("unavailable", "Module not found on this machine");
        return { enabled: entry.enabled, manifest: entry, instance_id: entry.instance_id,
          granted_permissions: entry.granted_permissions, grant_ids: entry.grant_ids,
          pending_permissions: entry.pending_permissions, config: entry.config, config_schema: entry.config_schema,
          config_revision: entry.config_revision, config_changes: entry.config_changes };
      },
      async rpc(module, method, params = {}, signal, grant_ids, instance_id) {
        const reply = await request(`${modules}/${segment(module)}/rpc`,
          { method: "POST", body: { method, params, grant_ids, instance_id }, signal, timeoutMs: 300000 });
        if (reply?.ok === true && Object.hasOwn(reply, "result") ||
            reply?.ok === false && typeof reply.error === "string") return reply;
        throw new HubError("invalid_response", "Invalid module reply");
      },
      async wake(signal) {
        if (id === "local") throw new HubError("scope", "Select a connected machine");
        if (verifiedWake === undefined) await request("/api/v1/info", { signal });
        if (!verifiedWake) throw new HubError("unsupported", "Update the hub before waking a machine.");
        const outcome = await request(`${root}/wake`, { method: "POST", signal, timeoutMs: 60000 });
        if (outcome?.ok !== true || outcome.node !== id || typeof outcome.online !== "boolean") {
          throw new HubError("unconfirmed", "Could not confirm the wake destination.");
        }
        return outcome;
      },
    });
  }

  function validRequestPath(path) {
    return typeof path === "string" && path.startsWith("/api/v1/") && !/[\\#\p{Cc}]/u.test(path) &&
      !path.split("?", 1)[0].split("/").some(part => /^(?:\.|%2e){1,2}$|%(?:2f|5c|00)/i.test(part));
  }
  function establishScopedApproval(input) {
    if (!scopedApproval) throw new HubError("scope", "Scoped approval identity is not enabled.");
    if (!exactKeys(input, ["scope"])) throw new HubError("options", "Invalid scoped approval scope.");
    if (scopedScope) throw new HubError("scope", "Scoped approval identity is already established.");
    if (state.phase !== "authorized") throw new HubError("locked", "Authorize the initial scoped session first.");
    if (!sessionKey.test(revision)) throw new HubError("scope", "Scoped session revision is unavailable.");
    if (pauseGeneration !== 0 || adoption) {
      throw new HubError("stale", "Scoped approval must be established on the initial connection.");
    }
    scopedScope = scopedRecoveryScope(input.scope);
  }
  async function adoptScopedRevision(input) {
    if (!scopedApproval || !scopedScope) {
      throw new HubError("scope", "Scoped approval identity is not established.");
    }
    if (!exactKeys(input, ["expectedRevision", "revision", "pauseGeneration", "approvalScope", "validate"])
        || !sessionKey.test(input.expectedRevision) || !sessionKey.test(input.revision)
        || !Number.isSafeInteger(input.pauseGeneration) || typeof input.validate !== "function") {
      throw new HubError("options", "Invalid scoped session adoption.");
    }
    if (state.phase !== "reconnecting" || !suspended) {
      throw new HubError("locked", "Suspend this scoped session before adopting a revision.");
    }
    if (adoption) throw new HubError("busy", "Scoped session adoption is already in progress.");
    if (revision !== input.expectedRevision || pauseGeneration !== input.pauseGeneration) {
      throw new HubError("stale", "Scoped session adoption preconditions changed.");
    }
    let approvalScope;
    try { approvalScope = scopedRecoveryScope(input.approvalScope); }
    catch { throw new HubError("scope", "Invalid approved recovery scope."); }
    if (!sameRecoveryScope(approvalScope, scopedScope)) {
      throw new HubError("scope", "Approved recovery scope changed.");
    }
    const token = {
      controller: new AbortController(), expectedRevision: input.expectedRevision,
      revision: input.revision, pauseGeneration,
    };
    adoption = token;
    const live = () => {
      if (adoption !== token || token.controller.signal.aborted || state.phase !== "reconnecting" ||
          !suspended || pauseGeneration !== token.pauseGeneration || revision !== token.expectedRevision) {
        throw new HubError("stale", "Scoped session adoption was superseded.");
      }
    };
    const verifyCandidate = async () => {
      const session = await send("/__orqella/session", { limit: 65536, signal: token.controller.signal });
      live();
      if (typeof session?.privileged !== "boolean") throw new HubError("network", "Session status unavailable");
      if (session.privileged !== true || session.dashboard !== true || session.reconnect_required === true ||
          !sessionKey.test(session.session_revision) || session.session_revision !== token.revision) {
        throw new HubError("rejected", "Scoped session revision was not freshly verified.");
      }
    };
    try {
      await verifyCandidate();
      const request = async (path, options = {}) => {
        live();
        if (!validRequestPath(path)) throw new HubError("path", "Expected a hub API path");
        if (!options || typeof options !== "object" || Array.isArray(options)) {
          throw new HubError("options", "Invalid scoped validation request.");
        }
        const keys = ["method", "body", "signal", "limit", "timeoutMs"];
        if (!Object.keys(options).every(key => keys.includes(key))) {
          throw new HubError("options", "Invalid scoped validation request.");
        }
        const { method = "GET", body, signal, limit, timeoutMs } = options;
        const read = method === "GET" && body === undefined;
        const recovery = method === "POST" && path === "/api/v1/views/module/recovery";
        if (!read && !recovery) throw new HubError("options", "Scoped validation requests are read-only.");
        if (signal !== undefined && !(signal instanceof AbortSignal)) {
          throw new HubError("options", "Invalid scoped validation signal.");
        }
        const combined = signal ? AbortSignal.any([token.controller.signal, signal]) : token.controller.signal;
        const result = await send(path, { method, body, signal: combined, limit, timeoutMs }, token.revision);
        live();
        return result;
      };
      let accepted;
      try {
        accepted = await input.validate(Object.freeze({
          signal: token.controller.signal, expectedRevision: token.expectedRevision,
          revision: token.revision, pauseGeneration: token.pauseGeneration,
          approvalScope: scopedScope, request,
        }));
      } catch (error) {
        live();
        throw error instanceof HubError ? error : new HubError("rejected", "Scoped session validation failed.");
      }
      live();
      if (accepted !== true) throw new HubError("rejected", "Scoped session validation was not accepted.");
      await verifyCandidate();
      live();
      adoption = undefined;
      token.controller.abort();
      suspended = false;
      revision = token.revision;
      return transition("authorized");
    } catch (error) {
      const superseded = token.controller.signal.aborted || state.phase !== "reconnecting" || !suspended ||
        pauseGeneration !== token.pauseGeneration || revision !== token.expectedRevision;
      if (adoption === token) adoption = undefined;
      token.controller.abort();
      if (superseded) throw new HubError("stale", "Scoped session adoption was superseded.");
      throw error;
    }
  }
  return Object.freeze({
    adapter, get state() { return state; },
    get revision() { return revision ?? null; },
    get pauseGeneration() { return pauseGeneration; },
    connect, check, describe, availability, request, stream, flushLayout, target,
    establishScopedApproval, adoptScopedRevision,
    suspend() {
      if (state.phase !== "authorized" && state.phase !== "reconnecting") return state;
      cancelAdoption();
      pauseGeneration++;
      suspended = true;
      return transition("reconnecting", "suspended");
    },
    resume() {
      cancelAdoption();
      pauseGeneration++;
      suspended = false;
      return check();
    },
    subscribe(listener) {
      if (state.phase !== "closed") listeners.add(listener);
      return () => listeners.delete(listener);
    },
    nodes: async signal => checkedMachines(await request("/api/v1/nodes", { signal })),
    close() {
      cancelAdoption();
      pauseGeneration++;
      generation++;
      for (const control of inflight) control.abort();
      transition("closed");
      listeners.clear();
    },
  });
}
