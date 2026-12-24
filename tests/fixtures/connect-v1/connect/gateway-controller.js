import { createIPN } from "./vendor/pkg.js?v=20261206-8";
import { discoverHubs, focusBookmark, focusIntent, hubCandidates, normalizeHubUrl, probeHub, summarizeNetMap } from "./core.js?v=20261221-1";
import { appRouteFor, isAppHost, mapToHub, proxyRequest, proxyStream, rewriteModuleCsp } from "./gateway-core.js?v=20261221-1";
import { TailnetTransport } from "./transport.js?v=20261220-1";

const PUBLIC = globalThis.__ORQELLA_PUBLIC_GATEWAY__ === true;
const SERVICE_WORKER_URL = PUBLIC ? "/connect-sw.js?v=20261220-2" : "./gateway-sw.js";
const transportId = crypto.randomUUID();
const basePath = PUBLIC ? "/__orqella_shell/" : "/";
const SERVICE_WORKER_SCOPE = PUBLIC ? "/" : "./";
const RETURN_KEY = "orqella.connect.return";
function takeTabValue(key) {
  if (window !== window.top) return;
  try {
    const value = sessionStorage.getItem(key);
    sessionStorage.removeItem(key);
    if (!window.opener && /^[a-f0-9-]{36}$/.test(value)) return value;
  } catch {}
}
const popupId = PUBLIC && takeTabValue("orqella.connect.popup");
const LOGIN_WINDOW_NAME = `orqella-tailscale-login-${popupId || transportId}`;
let tailnetNode;
if (PUBLIC) {
  // Older public-gateway tabs kept the Tailscale node key in sessionStorage.
  // Public module frames share this origin. Never persist key material.
  try {
    for (let index = sessionStorage.length - 1; index >= 0; index -= 1) {
      const key = sessionStorage.key(index);
      if (key?.startsWith("orqella.tailscale.")) sessionStorage.removeItem(key);
    }
  } catch {}
}
const $ = (id) => document.getElementById(id);
const connectTitle = document.title;
let showingFocus = false;
function clearBookmark() {
  if (!showingFocus) return;
  history.replaceState(history.state, "", "/connect/");
  document.title = connectTitle;
  showingFocus = false;
}
Object.defineProperty(window, "__orqellaConnectFrame", { value(frame) {
  if (disconnected || !connectedHub || frame !== $("shell").contentWindow) return null;
  // A WindowProxy survives navigation. A callback from a previous document
  // must not relabel the tab after the user has left Focus for recovery.
  const owner = frame.document;
  clearBookmark();
  function setFocusTarget(target) {
    if (disconnected || frame !== $("shell").contentWindow || frame.document !== owner ||
        frame.OrqellaShell?.descriptor?.product?.id !== "io.orqella.focus") return null;
    const href = target && focusBookmark(location.origin, connectedHub, target);
    if (!href) {
      clearBookmark();
      return null;
    }
    if (location.href !== href) history.replaceState(history.state, "", href);
    document.title = `${owner.title} · Orqella`;
    showingFocus = true;
    return href;
  }
  return Object.freeze({ sharedOrigin: PUBLIC, transportId, basePath, ...(PUBLIC && { setFocusTarget }) });
} });
let ipn = null;
let transport = null;
let hub = "";
let loginUrl = "";
let lastState = "";
let netMapSummary = null;
let loginRequested = false;
let loginWindow = null;
let loginPopupUrl = "";
let discovering = false;
let discoveryPending = false;
let connectedHub = "";
let selection = 0;
const sockets = new Map();
const appSockets = new Map();
const appTransports = new Map();
let serviceWorkerWired = false;
const allowHttp = Boolean(globalThis.__ORQELLA_ALLOW_HTTP__);
// Debug surface for the browser spike and E2E tests. It exposes no secrets.
globalThis.__orqellaGateway = {
  get state() { return lastState; },
  get loginUrl() { return loginUrl; },
  get ipn() { return PUBLIC ? null : ipn; },
};

function showError(error) {
  if (disconnected) return;
  const node = $("error");
  const message = String(error?.message || error || "");
  node.hidden = !message;
  node.textContent = message;
}

let connectBlocked = false;

function setStatus(text) {
  if (connectBlocked) return;
  const status = $("connectStatus");
  const textNode = $("connectStatusText");
  const form = $("connectForm");
  if (textNode) textNode.textContent = text;
  if (status) status.hidden = false;
  if (form) form.hidden = true;
}

function showConnectButton(message) {
  connectBlocked = true;
  const status = $("connectStatus");
  const form = $("connectForm");
  const start = $("start");
  if (status) status.hidden = true;
  if (form) form.hidden = false;
  if (start) {
    start.disabled = false;
    start.textContent = "Continue with Tailscale";
  }
  if (message) showError(message);
}

function beginConnect() {
  connectBlocked = false;
  showError("");
  setStatus("Connecting to Tailscale…");
}

function requestLogin() {
  if (loginRequested || !ipn) return;
  loginRequested = true;
  try { ipn.login(); } catch (error) { showError(String(error?.message || error)); }
}

function safeLoginUrl(value) {
  try {
    const url = new URL(value);
    if (url.protocol === "https:") return url.toString();
    if (url.protocol === "http:" && ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname)) {
      return url.toString();
    }
  } catch {}
  return "";
}

function needsLogin(state = lastState) {
  return state === "NeedsLogin" || state === "NeedsMachineAuth";
}

function openLoginPopup() {
  loginPopupUrl = "";
  // The header Connect button pre-opens this named window while it still has
  // the user's click activation. Reusing it here avoids a popup blocker on
  // the automatically started login flow.
  let popup = null;
  try { popup = window.open("", LOGIN_WINDOW_NAME); } catch {}
  if (!popup) {
    popup = window.open(
      "about:blank",
      LOGIN_WINDOW_NAME,
      "popup,width=520,height=760",
    );
  }
  if (!popup) return null;
  // The login page is third-party. Keep a handle for navigation, but sever
  // the reverse `opener` reference before it loads.
  try { popup.opener = null; } catch {}
  try {
    popup.document.write(
      "<!doctype html><meta charset=\"utf-8\"><title>Tailscale</title>"
      + "<body style=\"margin:0;display:grid;place-items:center;height:100vh;"
      + "background:#1f1f1f;color:#ccc;font:14px system-ui,sans-serif\">"
      + "Connecting to Tailscale…</body>",
    );
    popup.document.close();
  } catch {}
  return popup;
}

function closeLoginPopup() {
  try {
    if (loginWindow && !loginWindow.closed) loginWindow.close();
  } catch {}
  loginWindow = null;
  loginPopupUrl = "";
}

function showLoginUrl(url) {
  if (!loginWindow || loginWindow.closed) loginWindow = openLoginPopup();
  if (!loginWindow) {
    showConnectButton("Allow popups for orqella.io, then click Continue with Tailscale.");
    return;
  }
  try {
    loginWindow.location.href = url;
    loginPopupUrl = url;
  } catch (error) {
    showError(String(error?.message || error));
  }
}

function setState(state) {
  if (disconnected) return;
  lastState = state;
  if (needsLogin(state)) {
    $("start").disabled = !loginUrl;
    $("start").textContent = "Continue with Tailscale";
    setStatus(
      loginUrl || (loginWindow && !loginWindow.closed)
        ? "Continue in the Tailscale login window…"
        : "Connecting to Tailscale…",
    );
    return;
  }
  if (state === "Running") {
    loginUrl = "";
    loginRequested = false;
    connectBlocked = false;
    showError("");
    $("start").disabled = true;
    $("start").textContent = "Connected";
    setStatus("Loading your dashboard…");
    closeLoginPopup();
    return;
  }
  $("start").disabled = true;
  $("start").textContent = "Connecting…";
  setStatus("Connecting to Tailscale…");
}

async function registerServiceWorker() {
  if (!("serviceWorker" in navigator)) throw new Error("this browser does not support service workers");
  const registration = await navigator.serviceWorker.register(SERVICE_WORKER_URL, {
    scope: SERVICE_WORKER_SCOPE,
    ...(PUBLIC ? {} : { type: "module" }),
  });
  if (!registration.installing && !registration.waiting) await registration.update().catch(() => {});
  if (PUBLIC) {
    await waitForGateway(registration);
    tailnetNode = await workerLease("orqella.controller.ready", takeTabValue(RETURN_KEY));
    return;
  }
  await navigator.serviceWorker.ready;
  if (!navigator.serviceWorker.controller) {
    await new Promise((resolve) => {
      navigator.serviceWorker.addEventListener("controllerchange", resolve, { once: true });
      setTimeout(resolve, 1500);
    });
  }
}

// During a rollout or rollback, ready can still refer to the outgoing
// controller. Only the new document may bind, and only to its own worker.
function waitForGateway(registration) {
  const worker = registration.installing || registration.waiting || registration.active;
  const container = navigator.serviceWorker;
  const changed = new Error("Gateway changed. Reload Connect to reconnect.");
  if (worker?.scriptURL !== new URL(SERVICE_WORKER_URL, location.href).href) throw changed;
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => finish(false), 3000);
    function finish(ready) {
      clearTimeout(timer);
      worker.removeEventListener("statechange", check);
      container.removeEventListener("controllerchange", check);
      if (ready) resolve();
      else reject(changed);
    }
    function check() {
      if (worker.state === "redundant") finish(false);
      else if (worker.state === "activated" && container.controller === worker) finish(true);
    }
    worker.addEventListener("statechange", check);
    container.addEventListener("controllerchange", check);
    check();
  });
}

async function workerLease(type, ticket) {
  const worker = navigator.serviceWorker.controller;
  if (!worker || disconnected) throw new Error("Reload Connect to activate the gateway.");
  return new Promise((resolve, reject) => {
    const channel = new MessageChannel();
    const timer = setTimeout(() => {
      channel.port1.close();
      reject(new Error("Gateway changed. Reload Connect to reconnect."));
    }, 3000);
    channel.port1.onmessage = ({ data }) => {
      if (data?.transportId !== transportId) return;
      clearTimeout(timer);
      channel.port1.close();
      if (data.bound === true && worker === navigator.serviceWorker.controller && !disconnected) resolve(data.node);
      else reject(new Error("Gateway changed. Reload Connect to reconnect."));
    };
    worker.postMessage({ type, transportId, ticket }, [channel.port2]);
  });
}

let checkingLease;
function checkLease() {
  // The service worker can be stopped without a controllerchange. Never
  // re-register this transport in a new worker or send sockets around it.
  checkingLease ??= workerLease("orqella.controller.check")
    .then(() => !disconnected, () => { disconnect(); return false; })
    .finally(() => { checkingLease = undefined; });
  return checkingLease;
}

function wireServiceWorker() {
  if (serviceWorkerWired) return;
  serviceWorkerWired = true;
  if (PUBLIC) {
    const worker = navigator.serviceWorker.controller;
    const post = worker.postMessage.bind(worker);
    navigator.serviceWorker.addEventListener("controllerchange", disconnect);
    window.addEventListener("pagehide", event => {
      // Only leave an opaque, single-use ticket in the departing tab. Each
      // new page still needs a new transport, hub session and app grants.
      if (event.isTrusted && lastState === "Running" &&
          tailnetNode?.state.size && worker === navigator.serviceWorker.controller) {
        try {
          const ticket = crypto.randomUUID();
          sessionStorage.setItem(RETURN_KEY, ticket);
          post({ type: "orqella.controller.park", transportId, ticket, node: tailnetNode });
        } catch {}
      }
      disconnect();
    }, { once: true });
    window.addEventListener("pageshow", event => {
      // Back/Forward cache can restore a torn-down transport and WASM VM.
      if (event.persisted) location.reload();
    });
    const resume = () => { if (!document.hidden && !disconnected) void checkLease(); };
    window.addEventListener("focus", resume);
    document.addEventListener("visibilitychange", resume);
  }
  navigator.serviceWorker.addEventListener("message", async (event) => {
    if (event.data?.type !== "orqella.request" && event.data?.type !== "orqella.stream") return;
    if (PUBLIC && (event.source !== navigator.serviceWorker.controller ||
        event.data.transportId !== transportId || disconnected)) return;
    const port = event.ports[0];
    if (!port) return;
    if (!transport || !connectedHub) {
      port.postMessage({ type: "error", error: "Tailscale gateway is not running" });
      return;
    }
    const appOptions = typeof event.data.appOrigin === "string" && event.data.appOrigin
      ? { appOrigin: event.data.appOrigin, sameOriginApp: true }
      : { sharedOrigin: PUBLIC };
    const scoped = appOptions.appOrigin ? appTransport(appOptions.appOrigin) : transport;
    if (event.data.type === "orqella.stream") {
      const abort = new AbortController();
      port.onmessage = (streamMessage) => {
        if (streamMessage.data?.type === "cancel") abort.abort();
      };
      const send = (message) => {
        try {
          port.postMessage(message);
        } catch {}
      };
      try {
        await proxyStream(
          scoped,
          hub,
          event.data.request,
          send,
          { ...appOptions, signal: abort.signal },
        );
      } finally {
        port.onmessage = null;
        port.close?.();
      }
      return;
    }
    let response;
    try {
      response = rewriteModuleCsp(
        await proxyRequest(scoped, hub, event.data.request, appOptions),
        event.data.request.path,
        location.origin,
        PUBLIC && !appOptions.appOrigin,
      );
      if (disconnected) throw new Error("Connection lost");
      port.postMessage({ reached: true, ...response }, [response.body]);
    } catch (error) {
      if (response?.body instanceof ReadableStream) await response.body.cancel();
      port.postMessage({ ok: false, error: String(error?.message || error) });
    }
  });
}

let disconnected = false;
function disconnect({ signedOut = false } = {}) {
  if (disconnected) return;
  const previous = connectedHub && new URL(connectedHub).host;
  if (signedOut) clearBookmark();
  disconnected = true;
  connectBlocked = true;
  connectedHub = "";
  hub = "";
  closeLoginPopup();
  navigator.serviceWorker.controller?.postMessage({ type: "orqella.controller.closed", transportId });
  for (const { socket } of sockets.values()) socket?.close();
  sockets.clear();
  for (const client of [transport, ...appTransports.values()]) {
    client?.close?.();
    client?.cookies?.clear();
  }
  appTransports.clear();
  $("shell").src = "about:blank";
  $("shellSection").hidden = true;
  document.body.classList.remove("orqella-connected");
  $("connectStatus").hidden = true;
  $("connectForm").hidden = $("machinesSection").hidden = $("advanced").hidden = true;
  $("error").hidden = false;
  $("error").textContent = signedOut
    ? "Signed out of Connect in this tab."
    : `This tab’s connection${previous ? ` to ${previous}` : ""} ended. Reconnect this tab and verify the computer. Other tabs have separate connections. Keep your browser data.`;
  const reload = document.createElement("button");
  reload.className = "button";
  reload.textContent = "Reconnect";
  reload.onclick = () => location.reload();
  $("error").append(" ", reload);
}

async function start() {
  if (disconnected) return;
  beginConnect();
  if (needsLogin()) {
    if (!loginWindow || loginWindow.closed) loginWindow = openLoginPopup();
    if (!loginWindow) {
      showConnectButton("Allow popups for orqella.io, then click Continue with Tailscale.");
      return;
    }
    setStatus("Continue in the Tailscale login window…");
    if (loginUrl) {
      if (loginPopupUrl !== loginUrl) {
        try {
          loginWindow.location.href = loginUrl;
          loginPopupUrl = loginUrl;
        } catch (error) {
          showError(String(error?.message || error));
        }
      }
      try { loginWindow.focus(); } catch {}
    } else {
      loginRequested = false;
      requestLogin();
    }
    return;
  }
  if (ipn) {
    if (lastState === "Running" && !connectedHub) void discoverAndConnect();
    return;
  }
  $("start").disabled = true;
  $("start").textContent = "Connecting…";
  document.body.classList.remove("orqella-connected");
  $("shellSection").hidden = true;
  $("machinesSection").hidden = true;
  $("advanced").hidden = true;
  $("machines").replaceChildren();
  hub = "";
  netMapSummary = null;
  connectedHub = "";
  // Reuse a window prepared by a first-time Connect click. A blocked
  // popup must never prevent the node from trying its existing login.
  if (popupId || !PUBLIC) loginWindow = openLoginPopup();
  try {
    await wireServiceWorkerAfterReady();
    // Test hook: exercise the interactive-login state machine without a real
    // Tailscale node. Production never sets this global.
    const testLogin = globalThis.__ORQELLA_TEST_LOGIN__;
    if (testLogin) {
      ipn = {
        dialTLS: () => Promise.reject(new Error("test login has no transport")),
        run(callbacks) {
          callbacks.notifyState("NeedsLogin");
          if (testLogin.url) callbacks.notifyBrowseToURL(testLogin.url);
        },
        login() {
          globalThis.__ORQELLA_TEST_LOGIN_CALLS =
            (globalThis.__ORQELLA_TEST_LOGIN_CALLS || 0) + 1;
        },
      };
      loginUrl = "";
      loginRequested = false;
      setState("NeedsLogin");
      ipn.run({
        notifyState(state) {
          setState(state);
          if (needsLogin(state)) requestLogin();
        },
        notifyBrowseToURL(url) {
          const safe = safeLoginUrl(url);
          if (!safe) {
            showError("Tailscale returned an unsafe login URL");
            return;
          }
          loginUrl = safe;
          showLoginUrl(safe);
          setStatus("Continue in the Tailscale login window…");
          setState(lastState || "NeedsLogin");
        },
        notifyNetMap() {},
        notifyPanicRecover(error) { showError(String(error)); },
      });
      return;
    }
    // Automated browser tests inject a raw dialer and netmap so the gateway,
    // service workers, app origins, SSE, and WebSockets can be exercised
    // without a Tailscale login. Production runs never set these globals.
    const testDial = globalThis.__ORQELLA_TEST_DIAL__;
    if (typeof testDial === "function") {
      ipn = { dialTLS: testDial };
      netMapSummary = summarizeNetMap(
        globalThis.__ORQELLA_TEST_NETMAP__ || { selfAddress: "100.64.0.1/32" },
      );
      setState("Running");
      await discoverAndConnect();
      return;
    }
    tailnetNode ??= { hostname: `orqella-gateway-${crypto.randomUUID().slice(0, 6)}`, state: new Map() };
    const { hostname, state } = tailnetNode;
    const config = {
      wasmURL: new URL("./vendor/main.wasm", location.href).href,
      hostname,
      stateStorage: {
        getState(id) {
          if (PUBLIC) return state.get(id) || "";
          return sessionStorage.getItem(`orqella.tailscale.${id}`) || "";
        },
        setState(id, value) {
          if (PUBLIC) state.set(id, value);
          else sessionStorage.setItem(`orqella.tailscale.${id}`, value);
        },
      },
      panicHandler(error) {
        showError(`Tailscale WASM stopped: ${error}`);
      },
    };
    ipn = await createIPN(config);
    loginUrl = "";
    loginRequested = false;
    ipn.run({
      notifyState(state) {
        if (disconnected) {
          if (needsLogin(state) || state === "Stopped") tailnetNode = null;
          return;
        }
        setState(state);
        if (needsLogin(state)) {
          // The browser gateway needs an explicit login() to move from
          // NeedsLogin to the interactive Tailscale flow. Calling it from the
          // state callback works whether the state arrives before or after the
          // 250ms fallback below.
          requestLogin();
        }
        if (state === "Running") void discoverAndConnect();
      },
      notifyNetMap(value) {
        netMapSummary = summarizeNetMap(value);
        if (lastState === "Running") void discoverAndConnect();
      },
      notifyBrowseToURL(url) {
        if (disconnected) return;
        const safe = safeLoginUrl(url);
        if (!safe) {
          showError("Tailscale returned an unsafe login URL");
          return;
        }
        loginUrl = safe;
        showLoginUrl(safe);
        setState(lastState || "NeedsLogin");
      },
      notifyPanicRecover(error) {
        showError(`Tailscale recovered from a panic: ${error}`);
      },
    });
    setTimeout(() => {
      if (lastState === "NeedsLogin") requestLogin();
    }, 250);
  } catch (error) {
    closeLoginPopup();
    showConnectButton(String(error?.message || error));
  }
}

async function wireServiceWorkerAfterReady() {
  await registerServiceWorker();
  wireServiceWorker();
}

const hubIssues = {
  "api-only": "API-only — enable the dashboard on this hub.",
  "update-required": "Update required — this gateway needs Orqella API 1.",
  invalid: "That address did not return a valid Orqella health check.",
  unavailable: "Hub unavailable. Check the Serve URL and tailnet access.",
};

// Append in completion order. Keep existing buttons (and their focus) in
// place when another peer responds or Tailscale refreshes the network map.
const machineRows = new Map();
function updateMachine(entry) {
  const previous = machineRows.get(entry.url);
  if (previous?.status === entry.status) return;
  if (!["ready", "api-only", "update-required"].includes(entry.status)) {
    previous?.row.remove();
    machineRows.delete(entry.url);
    return;
  }
  const row = document.createElement("div");
  row.className = "machine";
  const copy = document.createElement("div");
  const name = document.createElement("b");
  name.textContent = entry.name || new URL(entry.url).hostname;
  const detail = document.createElement("small");
  detail.textContent = hubIssues[entry.status] || entry.url;
  copy.append(name, detail);
  row.append(copy);
  if (entry.status === "ready") {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "button ghost";
    button.textContent = "Connect";
    button.addEventListener("click", async () => {
      button.disabled = true;
      button.textContent = "Connecting…";
      await connectToHub(entry.url);
      button.textContent = "Connect";
      button.disabled = false;
    });
    row.append(button);
  }
  if (previous) previous.row.replaceWith(row);
  else $("machines").append(row);
  machineRows.set(entry.url, { status: entry.status, row });
}

async function connectToHub(candidate) {
  if (disconnected || connectedHub) return false;
  // A later explicit choice wins even if an earlier health check finishes last.
  const attempt = ++selection;
  showError("");
  let url;
  try {
    url = normalizeHubUrl(candidate, { allowHttp });
  } catch (error) {
    showError(String(error?.message || error));
    return false;
  }
  if (!transport) transport = new TailnetTransport({ ipn, allowHttp });
  const status = await probeHub(transport, url, { focus: pageIntent?.hub === url });
  if (disconnected || attempt !== selection) return false;
  if (status !== "ready") {
    showError(status === "update-required" && pageIntent?.hub === url
      ? "Update this hub to open Focus bookmarks." : hubIssues[status]);
    return false;
  }
  if (PUBLIC && !await checkLease()) return false;
  if (disconnected || connectedHub || attempt !== selection) return false;
  hub = url;
  connectedHub = url;
  if ($("tabHub")) $("tabHub").textContent = `This tab · ${new URL(url).host}`;
  document.body.classList.add("orqella-connected");
  $("shellSection").hidden = false;
  $("machinesSection").hidden = true;
  $("advanced").hidden = true;
  $("start").textContent = "Connected";
  $("start").disabled = true;
  const shell = $("shell");
  let target = PUBLIC ? `${basePath}?__orqella_transport=${transportId}` : basePath;
  if (pageIntent?.hub === url) target += `${PUBLIC ? "&" : "?"}${pageIntent.query}`;
  if (pageIntent && !pageIntent.invalid) history.replaceState(history.state, "", "/connect/");
  pageIntent = null;
  if (shell.getAttribute("src") !== target) {
    shell.src = target;
  }
  return true;
}


async function discoverAndConnect() {
  if (!ipn || disconnected) return;
  if (discovering) {
    discoveryPending = true;
    return;
  }
  if (hub && connectedHub === hub) return;
  discovering = true;
  try {
    if (!transport) transport = new TailnetTransport({ ipn, allowHttp });
    const candidates = hubCandidates(netMapSummary);
    // A manually selected Serve port can differ from the discovery default.
    // Only auto-open it for a machine present in this tab's own tailnet.
    if (pageIntent?.hub && !selection && candidates.some(entry =>
      new URL(entry.url).hostname === new URL(pageIntent.hub).hostname && entry.url !== pageIntent.hub)) {
      if (await connectToHub(pageIntent.hub)) return;
    }
    $("machinesSection").hidden = false;
    $("connectStatus").hidden = true;
    $("advanced").hidden = false;
    const active = new Set(candidates.map(entry => entry.url));
    for (const [url, { row }] of machineRows) {
      if (active.has(url)) continue;
      row.remove();
      machineRows.delete(url);
    }
    const hint = $("machinesHint");
    let checked = 0;
    hint.textContent = `Checking ${candidates.length} tailnet machine${candidates.length === 1 ? "" : "s"}…`;
    const { hubs } = await discoverHubs(transport, candidates, entry => {
      if (connectedHub || disconnected) return;
      updateMachine(entry);
      hint.textContent = `Checked ${++checked} of ${candidates.length} machines…`;
    });
    if (connectedHub || disconnected) return;
    // Don't auto-open from a superseded list. Repeated notifications for
    // the same set of peers shouldn't delay opening a single hub, though.
    if (discoveryPending) {
      const latest = hubCandidates(netMapSummary);
      if (latest.length !== active.size || latest.some(entry => !active.has(entry.url))) return;
    }
    if (!hubs.length) {
      hint.textContent = "No hubs on 9443 with a compatible dashboard. Check Direct and your tailnet ACLs, or enter a Serve URL.";
    } else if (pageIntent && !selection) {
      // Never change the intended machine based on who answered first.
      if (hubs.some(entry => entry.url === pageIntent.hub)) {
        await connectToHub(pageIntent.hub);
      } else {
        hint.textContent = "The requested hub is unavailable. Choose another machine to open its dashboard instead.";
      }
    } else if (hubs.length === 1 && !selection && !$("advanced").open) {
      hint.textContent = "Found one Orqella hub. Opening it…";
      const connected = await connectToHub(hubs[0].url);
      if (!connected && !disconnected && !connectedHub) {
        hint.textContent = "Try again or enter a different Serve URL.";
      }
    } else {
      hint.textContent = "Choose a machine or enter a Serve URL.";
    }
  } finally {
    discovering = false;
    if (discoveryPending) {
      discoveryPending = false;
      void discoverAndConnect();
    }
  }
}

function appTransport(origin) {
  if (!appTransports.has(origin)) {
    const scoped = new TailnetTransport({ ipn, allowHttp });
    // The first navigation redeems a host-bound launch code. No dashboard
    // cookies belong in this jar, even before the app has set its own.
    appTransports.set(origin, scoped);
  }
  return appTransports.get(origin);
}

function isAppOrigin(origin) {
  try {
    const url = new URL(origin);
    return isAppHost(url.hostname) && url.port === location.port;
  } catch {
    return false;
  }
}

async function handleAppMessage(event) {
  const message = event.data;
  if (!message || !isAppOrigin(event.origin)) return;
  if (message.type === "orqella.app.hello") {
    event.source?.postMessage(
      { type: "orqella.app.hello", origin: location.origin },
      event.origin,
    );
    return;
  }
  const scoped = appTransport(event.origin);
  try {
    if (message.type === "orqella.app.load") {
      const response = await proxyRequest(
        scoped,
        hub,
        { path: message.path, headers: [] },
        { appOrigin: event.origin },
      );
      const html = new TextDecoder().decode(response.body);
      event.source?.postMessage(
        { type: "orqella.app.loaded", id: message.id, html },
        event.origin,
      );
      return;
    }
    if (message.type === "orqella.app.request") {
      const response = await proxyRequest(
        scoped,
        hub,
        message.request,
        { appOrigin: event.origin },
      );
      event.source?.postMessage(
        { type: "orqella.app.response", id: message.id, reached: true, ...response },
        event.origin,
        [response.body],
      );
      return;
    }
    if (message.type === "orqella.app.stream") {
      const port = event.ports?.[0];
      if (!port) return;
      const abort = new AbortController();
      port.onmessage = (streamMessage) => {
        if (streamMessage.data?.type === "cancel") abort.abort();
      };
      const send = (streamEvent) => {
        try {
          port.postMessage(streamEvent);
        } catch {}
      };
      try {
        await proxyStream(
          scoped,
          hub,
          message.request,
          send,
          { appOrigin: event.origin, signal: abort.signal },
        );
      } finally {
        port.onmessage = null;
        port.close?.();
      }
      return;
    }
    if (message.type === "orqella.app.ws.open") {
      const route = appRouteFor(event.origin, message.url, hub);
      const target = new URL(route.url);
      target.protocol = target.protocol === "https:" ? "wss:" : "ws:";
      const socket = await scoped.connectWebSocket(
        target.toString(),
        message.protocols || [],
        {},
        { hostHeader: route.hostHeader },
      );
      const key = `${event.origin}|${message.id}`;
      const source = event.source;
      appSockets.set(key, socket);
      socket.addEventListener("open", () => {
        postAppWs(source, event.origin, message.id, {
          event: "open",
          protocol: socket.protocol || "",
        });
      });
      socket.addEventListener("message", (wsEvent) => {
        postAppWs(source, event.origin, message.id, {
          event: "message",
          data: wsEvent.data,
        });
      });
      socket.addEventListener("error", () => {
        postAppWs(source, event.origin, message.id, { event: "error" });
      });
      socket.addEventListener("close", (wsEvent) => {
        appSockets.delete(key);
        postAppWs(source, event.origin, message.id, {
          event: "close",
          code: wsEvent.code || 1006,
          reason: wsEvent.reason || "",
          clean: wsEvent.wasClean,
        });
      });
      return;
    }
    const key = `${event.origin}|${message.id}`;
    if (message.type === "orqella.app.ws.send") {
      appSockets.get(key)?.send(message.data);
    } else if (message.type === "orqella.app.ws.close") {
      appSockets.get(key)?.close(message.code, message.reason);
    }
  } catch (error) {
    showError(`app relay failed: ${error?.message || error}`);
    if (message.type === "orqella.app.load") {
      event.source?.postMessage(
        { type: "orqella.app.loaded", id: message.id, error: String(error?.message || error) },
        event.origin,
      );
    } else if (message.type === "orqella.app.request") {
      event.source?.postMessage(
        { type: "orqella.app.response", id: message.id, ok: false, error: String(error?.message || error) },
        event.origin,
      );
    } else if (message.type === "orqella.app.ws.open") {
      postAppWs(event.source, event.origin, message.id, { event: "error" });
      postAppWs(event.source, event.origin, message.id, {
        event: "close",
        code: 1006,
        reason: "",
        clean: false,
      });
    }
  }
}

function postAppWs(source, origin, id, event) {
  source?.postMessage({ type: "orqella.app.ws.event", id, ...event }, origin);
}

function wsUrlFor(path) {
  const target = new URL(mapToHub(path, hub));
  target.protocol = target.protocol === "https:" ? "wss:" : "ws:";
  return target.toString();
}

function appWsUrlFor(appOrigin, path, hub) {
  const route = appRouteFor(appOrigin, path, hub);
  const target = new URL(route.url);
  target.protocol = target.protocol === "https:" ? "wss:" : "ws:";
  return { url: target.toString(), hostHeader: route.hostHeader };
}

function isGatewayFrame(source) {
  const shell = $("shell").contentWindow;
  if (!source || !shell) return false;
  let current = source;
  for (let depth = 0; depth < 4; depth += 1) {
    if (current === shell) return true;
    try {
      if (!current.parent || current.parent === current) return false;
      current = current.parent;
    } catch {
      return false;
    }
  }
  return false;
}

window.addEventListener("message", async (event) => {
  if (disconnected) return;
  if (event.origin !== location.origin) {
    if (!PUBLIC && isGatewayFrame(event.source) && isAppOrigin(event.origin)) await handleAppMessage(event);
    return;
  }
  // The shell opens its own sockets, and module frames open theirs through
  // the public shim. Both are descendants of the shell frame.
  if (!isGatewayFrame(event.source)) return;
  const message = event.data;
  if (!message) return;
  if (PUBLIC && message.type === "orqella.connection.lost" &&
      message.transportId === transportId && event.source === $("shell").contentWindow) {
    disconnect();
    return;
  }
  if (typeof message.id !== "string" || !message.id || message.id.length > 128) return;
  const owner = sockets.get(message.id);
  if (owner && owner.source !== event.source) return;
  if (message.type === "orqella.ws.open") {
    if (owner) return;
    const lease = { source: event.source, socket: null };
    sockets.set(message.id, lease);
    const post = data => postWs(message.id, lease, data);
    try {
      if (!transport || !connectedHub || sockets.size > 512) throw new Error("unavailable");
      if (PUBLIC && !await checkLease()) return;
      if (disconnected || sockets.get(message.id) !== lease || !isGatewayFrame(lease.source)) return;
      if (!Array.isArray(message.protocols) || message.protocols.length > 32 ||
          message.protocols.some(value => typeof value !== "string" || !/^[!#$%&'*+\-.^_`|~0-9A-Za-z]{1,255}$/.test(value))) {
        throw new Error("invalid protocols");
      }
      const app = typeof message.appOrigin === "string" ? message.appOrigin : "";
      const target = app ? appWsUrlFor(app, message.url, hub) : { url: wsUrlFor(message.url), hostHeader: "" };
      const scoped = app ? appTransport(app) : transport;
      const socket = await scoped.connectWebSocket(
        target.url,
        message.protocols || [],
        {},
        target.hostHeader ? { hostHeader: target.hostHeader } : {},
      );
      if (sockets.get(message.id) !== lease || !isGatewayFrame(lease.source)) {
        post({ event: "close", code: 1006 });
        socket.close();
        return;
      }
      lease.socket = socket;
      socket.addEventListener("open", () => {
        post({ event: "open", protocol: socket.protocol || "" });
      });
      socket.addEventListener("message", (event) => {
        post({ event: "message", data: event.data });
      });
      socket.addEventListener("error", () => {
        post({ event: "error" });
      });
      socket.addEventListener("close", (event) => {
        post({
          event: "close",
          code: event.code || 1006,
          reason: event.reason || "",
          clean: event.wasClean,
        });
      });
    } catch {
      post({ event: "error" });
      post({ event: "close", code: 1006, clean: false });
    }
  } else if (owner && message.type === "orqella.ws.send") {
    try {
      owner.socket?.send(message.data);
    } catch {
      postWs(message.id, owner, { event: "error" });
    }
  } else if (owner && message.type === "orqella.ws.close") {
    if (!owner.socket) return postWs(message.id, owner, { event: "close", code: 1006 });
    try { owner.socket.close(message.code, message.reason); }
    catch { owner.socket.close(); }
  }
});

function postWs(id, owner, event) {
  if (sockets.get(id) !== owner) return;
  if (event.event === "close") sockets.delete(id);
  owner.source.postMessage(
    { type: "orqella.ws.event", id, ...event },
    location.origin,
  );
}

$("connectForm").addEventListener("submit", (event) => {
  event.preventDefault();
  void start();
});
function signOut() {
  tailnetNode = null;
  disconnect({ signedOut: true });
  ipn?.logout?.();
}
$("signOut")?.addEventListener("click", signOut);
$("tabSignOut")?.addEventListener("click", () => {
  if (connectedHub && confirm(`Sign out of ${new URL(connectedHub).host} in this tab? Copy unsaved drafts first. Other tabs stay connected.`)) signOut();
});
$("manualConnect").addEventListener("click", () => {
  showError("");
  if (!ipn || !transport) {
    showError("Start the Tailscale connection first.");
    return;
  }
  void connectToHub($("hubUrl").value.trim());
});
const params = new URLSearchParams(location.search);
if (params.get("hub")) $("hubUrl").value = params.get("hub");
let pageIntent = focusIntent(params);
if (pageIntent?.invalid) {
  history.replaceState(history.state, "", "/connect/");
  showError("Invalid page link. Choose a hub manually.");
}
// The header Connect action is the only click users should need. Start the
// Tailscale flow immediately; if the browser blocks the login window, the
// controller reveals a single fallback button.
setTimeout(() => { void start(); }, 0);
