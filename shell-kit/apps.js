import { discoverAdapter, HubError, sharedConnect } from "./kit.js";

function invalid() {
  throw new HubError("app", "Invalid application destination.");
}

function root(value) {
  let url;
  try { url = new URL(value); } catch { invalid(); }
  if (!["http:", "https:"].includes(url.protocol) || url.username || url.password ||
      url.pathname !== "/" || url.hash) invalid();
  return url;
}

function route(base, path) {
  if (typeof path !== "string" || !path.startsWith("/") || path.startsWith("//") ||
      /[\\\x00-\x1f\x7f]/.test(path) || path.split(/[?#]/, 1)[0].split("/").some(
        part => /^(?:\.|%2e){1,2}$/i.test(part))) invalid();
  const url = new URL(path, base);
  if (url.origin !== base.origin || url.searchParams.has("__orqella_tunnel") ||
      url.searchParams.has("__orqella_access")) invalid();
  const token = base.searchParams.get("__orqella_tunnel");
  if (token) url.search += `${url.search ? "&" : "?"}__orqella_tunnel=${encodeURIComponent(token)}`;
  return url.href;
}

// Keep transport parameters and one-use URLs out of errors. An unresponsive
// adapter must never cause a second launch through a browser fallback.
async function clientCall(signal, work, retain = false) {
  signal.throwIfAborted();
  const controller = new AbortController();
  const cancel = () => controller.abort();
  signal.addEventListener("abort", cancel, { once: true });
  const timer = setTimeout(cancel, 15000);
  let active = false;
  try {
    const result = await Promise.race([
      new Promise((_, reject) => controller.signal.addEventListener("abort", () =>
        reject(new HubError("timeout", "Application client did not respond.")), { once: true })),
      new Promise(resolve => resolve(work(controller.signal))),
    ]);
    active = retain && result === true;
    return result;
  } catch (error) {
    signal.throwIfAborted();
    if (controller.signal.aborted) throw new HubError("timeout", "Application client did not respond.");
    if (error?.code === "handoff_timeout") throw new HubError("handoff_timeout", "Sign-in did not finish within 15 seconds.");
    if (error?.code === "handoff_failed") throw new HubError("handoff_failed", "The hub could not verify sign-in delivery.");
    throw new HubError("adapter", "The client could not open this application.");
  } finally {
    clearTimeout(timer);
    if (!active) {
      signal.removeEventListener("abort", cancel);
      controller.abort();
    }
  }
}

export async function resolveApp(payload, { adapter = discoverAdapter(), signal, location = globalThis.location }) {
  signal.throwIfAborted();
  const { mount, node, host, title } = payload;
  for (const id of [mount, node]) {
    if (typeof id !== "string" || !/^[a-zA-Z0-9_-]{1,96}$/.test(id)) invalid();
  }
  const canonical = root(payload.url);
  if (canonical.hostname !== host || canonical.search) invalid();
  let base;
  if (adapter.appUnavailable === "webview_update") {
    throw new HubError("unsupported", "Update Android System WebView to open apps with isolated storage.");
  }
  if (adapter.resolveApp) {
    const value = await clientCall(signal, child => adapter.resolveApp({ mount, node, host }, child));
    signal.throwIfAborted();
    base = root(value);
  } else {
    if (adapter.client !== "browser") throw new HubError("unsupported", "No application resolver on this client.");
    base = root(`${location.protocol}//${host}${location.port ? `:${location.port}` : ""}/`);
  }
  const shared = sharedConnect(adapter);
  if ((base.origin === location.origin) !== shared) invalid();
  function destination(path) {
    const href = route(base, path);
    if (!shared) return href;
    const mapped = new URL(adapter.documentUrl(href, host), base);
    if (mapped.origin !== base.origin) invalid();
    return mapped.href;
  }
  const template = payload.path_template ?? payload.path ?? "";
  if (typeof template !== "string") invalid();
  const key = btoa(base.origin).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "");
  return Object.freeze({
    title: typeof title === "string" && title || mount,
    url: destination(template.replaceAll("{server_key}", key) || "/"),
    handoff: payload.handoff ? destination(payload.handoff) : "",
    origin: base.origin,
  });
}

const absoluteMachine = value => typeof value === "string" &&
  /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,95}$/.test(value) && value !== "local";
const binding = /^[0-9a-f]{64}$/;

function supports(info, feature) {
  const features = info?.platform?.features;
  return Array.isArray(features) && features.includes(feature);
}

function requireDestinations(info) {
  if (!supports(info, "apps.destinations.v1")) {
    throw new HubError("unsupported", "Update this hub to verify application destinations.");
  }
}

function ordinaryRoot(payload) {
  return !payload.handoff && !payload.path_template &&
    (payload.path == null || payload.path === "" || payload.path === "/") &&
    payload.duplicate !== true;
}

// Resolve the current descriptor before focusing or issuing a grant. A mismatch
// or verification failure must never fall back to a legacy launch.
async function verifyDestination(payload, { hub, info, signal }) {
  signal.throwIfAborted();
  const expectedMachine = payload.expected?.machine ??
    (payload.node === "local" ? info?.config?.machine_id : payload.node);
  if (!absoluteMachine(expectedMachine)) invalid();
  const hubMachine = info?.config?.machine_id;
  if (!absoluteMachine(hubMachine)) invalid();
  const query = new URLSearchParams({ node: payload.node, mount: payload.mount, machine: expectedMachine });
  const response = await hub.request(`/api/v1/apps/destination?${query}`, { signal, limit: 4096 });
  signal.throwIfAborted();
  if (!response || typeof response !== "object" || Array.isArray(response)) invalid();
  const canonical = root(payload.url);
  if (canonical.hostname !== payload.host || canonical.search) invalid();
  const responseUrl = root(response.url);
  if (response.node !== payload.node || response.mount !== payload.mount ||
      response.host !== payload.host || response.host !== responseUrl.hostname ||
      responseUrl.href !== canonical.href) invalid();
  const fresh = response.expected;
  if (!fresh || typeof fresh !== "object" || Array.isArray(fresh) ||
      !absoluteMachine(fresh.machine) || fresh.machine !== expectedMachine ||
      typeof fresh.binding !== "string" || !binding.test(fresh.binding)) invalid();
  if (payload.expected != null &&
      (fresh.machine !== payload.expected.machine || fresh.binding !== payload.expected.binding)) invalid();
  if (payload.node === "local" && fresh.machine !== hubMachine) invalid();
  return {
    destination: Object.freeze({
      hub: hubMachine, node: payload.node, machine: fresh.machine,
      mount: payload.mount, host: payload.host, binding: fresh.binding,
    }),
    expected: Object.freeze({ machine: fresh.machine, binding: fresh.binding }),
  };
}

function load(frame, url, signal, handoff) {
  signal.throwIfAborted();
  return new Promise((resolve, reject) => {
    const finish = error => {
      clearTimeout(timer);
      signal.removeEventListener("abort", cancel);
      frame.removeEventListener("load", loaded);
      frame.removeEventListener("error", failed);
      if (error) reject(error);
      else resolve();
    };
    const cancel = () => finish(signal.reason);
    const loaded = () => finish();
    const failed = () => finish(new HubError("app_load", "Application did not load."));
    // Handoff load and confirmation share one deadline in presentApp.
    const timer = handoff ? undefined : setTimeout(() => finish(), 7000);
    signal.addEventListener("abort", cancel, { once: true });
    frame.addEventListener("load", loaded);
    frame.addEventListener("error", failed);
    try {
      frame.src = url;
      if (handoff) document.body.append(frame);
    } catch { failed(); }
  });
}

async function authorizeResolved(payload, app, expected, { hub, info, signal, adapter }) {
  signal.throwIfAborted();
  if (!supports(info, "apps.access")) {
    throw new HubError("unsupported", "Update this hub to enable isolated application access.");
  }
  if (app.handoff && (!supports(info, "apps.handoff") ||
      (adapter.openApp && adapter.verifiedHandoff !== true))) {
    throw new HubError("unsupported", "Update the hub and client to verify application sign-in.");
  }
  const { mount, host, node } = payload;
  if (expected && !supports(info, "apps.destinations.v1")) {
    throw new HubError("unsupported", "Update this hub to verify application destinations.");
  }
  const grant = await hub.request("/api/v1/apps/access", {
    method: "POST", body: { host, mount, node, ...(expected && { expected }),
      ...(app.handoff && { handoff: true }) }, signal, limit: 4096,
  });
  signal.throwIfAborted();
  if (!/^[0-9a-f]{32}$/.test(grant?.code) || root(grant.origin).hostname !== host) invalid();
  const first = app.handoff ? "handoff" : "url";
  const launch = new URL(app[first]);
  launch.search = `?__orqella_access=${grant.code}${launch.search ? "&" + launch.search.slice(1) : ""}`;
  if (app.handoff && !/^[0-9a-f]{32}$/.test(grant.handoff_id)) invalid();
  let used = false;
  async function confirmHandoff(child) {
    if (used || !app.handoff) return false;
    used = true;
    const active = AbortSignal.any([signal, child]);
    active.throwIfAborted();
    const result = await hub.request("/api/v1/apps/handoff", {
      method: "POST", body: { handoff_id: grant.handoff_id }, signal: active, limit: 4096,
    });
    active.throwIfAborted();
    return result?.delivered === true;
  }
  return Object.freeze({ ...app, [first]: launch.href, ...(app.handoff && { confirmHandoff }) });
}

/** Redeem on the first navigation only. The daemon removes the code before
 * forwarding the untouched path/query to the application. */
export async function authorizeApp(payload, { hub, info, signal, adapter = discoverAdapter() }) {
  const focusApp = adapter.focusApp;
  const hasFocus = typeof focusApp === "function";
  if (hasFocus) requireDestinations(info);
  const app = await resolveApp(payload, { signal, adapter });
  let expected = payload.expected;
  if (hasFocus) expected = (await verifyDestination(payload, { hub, info, signal })).expected;
  return authorizeResolved(payload, app, expected, { hub, info, signal, adapter });
}

// Keep only an opaque marker in the joint browser history. The iframe's
// internal navigations come after this entry. Forward cannot relaunch an app.
function watchBack(signal, onReturn) {
  const id = crypto.randomUUID();
  const previous = history.state;
  history.pushState({ ...previous, orqellaApp: id }, "");
  function back() {
    if (history.state?.orqellaApp === id || signal.aborted) return;
    removeEventListener("popstate", back);
    onReturn();
  }
  addEventListener("popstate", back);
  signal.addEventListener("abort", () => {
    removeEventListener("popstate", back);
    if (history.state?.orqellaApp === id) history.replaceState(previous, "");
  }, { once: true });
}

/** The launch signal must outlive the originating module, and be aborted on
 * navigation, session loss or replacement. Retry by remounting the launcher. */
export async function presentApp(payload, { hub, info, adapter = discoverAdapter(), signal, show, onNative, onReturn }) {
  const focusApp = adapter.focusApp;
  const hasFocus = typeof focusApp === "function";
  let authorized, destination;
  if (hasFocus) {
    requireDestinations(info);
    const resolved = await resolveApp(payload, { signal, adapter });
    const verified = await verifyDestination(payload, { hub, info, signal });
    destination = verified.destination;
    if (ordinaryRoot(payload)) {
      const focused = await clientCall(signal, child => focusApp.call(adapter, destination, child));
      signal.throwIfAborted();
      if (focused === true) {
        // Focusing transfers no new ownership or close callback. Keep the
        // launcher document intact for the native owner's next Home selection.
        return;
      }
      if (focused !== false) throw new HubError("adapter", "The client could not focus this application.");
    }
    authorized = await authorizeResolved(payload, resolved, verified.expected, { hub, info, signal, adapter });
  } else {
    authorized = await authorizeApp(payload, { hub, info, signal, adapter });
  }
  const { origin, title, url, handoff, confirmHandoff } = authorized;
  signal.throwIfAborted();
  if (adapter.openApp) {
    let accepted;
    let closed = false;
    try {
      accepted = await clientCall(signal, async child => {
        let verified = !handoff;
        const close = () => {
          if (closed || child.aborted || signal.aborted) return;
          closed = true;
          onReturn?.();
        };
        const result = await adapter.openApp({ title, url, handoff, ...(destination && { destination }) },
          child, close, handoff ? async () => {
            if (closed || child.aborted || signal.aborted) return false;
            verified = await confirmHandoff(child);
            return verified && !closed;
          } : undefined);
        if (closed) return false;
        if (result === true && !verified) throw new HubError("handoff_failed");
        return result;
      }, true);
    } catch (error) {
      if (handoff && error.code === "timeout") {
        throw new HubError("handoff_timeout", "Sign-in did not finish within 15 seconds.");
      }
      throw error;
    }
    if (closed) return;
    signal.throwIfAborted();
    if (accepted !== true) throw new HubError("adapter", "Application launch was declined.");
    onNative?.({ title, origin });
    return;
  }
  const frame = show({ title, origin });
  signal.throwIfAborted();
  if (onReturn) watchBack(signal, onReturn);
  frame.title = title;
  frame.referrerPolicy = "no-referrer";
  frame.allow = ["fullscreen", "microphone", "camera", "display-capture", "clipboard-read", "clipboard-write"]
    .map(feature => `${feature} ${origin}`).join("; ");
  let unregister;
  const close = () => {
    signal.removeEventListener("abort", close);
    try { unregister?.(); } catch { /* Still retire the browsing context. */ }
    frame.removeAttribute("allow");
    // Retire the browsing context, including its app and login history.
    const parent = frame.parentNode, next = frame.nextSibling;
    frame.remove();
    frame.src = "about:blank";
    parent?.insertBefore(frame, next);
  };
  signal.addEventListener("abort", close, { once: true });
  try {
    if (handoff) {
      const pending = document.createElement("iframe");
      pending.hidden = true;
      pending.referrerPolicy = "no-referrer";
      try {
        await clientCall(signal, async child => {
          await load(pending, handoff, child, true);
          if (!await confirmHandoff(child)) throw new HubError("handoff_failed");
        });
      } catch (error) {
        if (error.code === "timeout") throw new HubError("handoff_timeout", "Sign-in did not finish within 15 seconds.");
        throw error;
      }
      finally { pending.remove(); }
    }
    signal.throwIfAborted();
    try {
      unregister = adapter.registerFrame?.({ frame, origin, kind: "app" });
    } catch {
      throw new HubError("adapter", "The client could not register this application.");
    }
    // Registration can synchronously change views and retire this launch.
    if (signal.aborted) {
      try { unregister?.(); } catch { /* The launch is already cancelled. */ }
      signal.throwIfAborted();
    }
    await load(frame, url, signal, false);
  } catch (error) {
    if (!signal.aborted) close();
    throw error;
  }
}
