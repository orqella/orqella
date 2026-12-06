import { createIPN } from "./vendor/pkg.js";
import { normalizeHubUrl, stateLabel, summarizeNetMap } from "./core.js";
import { appRouteFor, isAppHost, mapToHub, proxyRequest, proxyStream } from "./gateway-core.js";
import { TailnetTransport } from "./transport.js";

const $ = (id) => document.getElementById(id);
let ipn = null;
let transport = null;
let hub = "";
let loginUrl = "";
let lastState = "";
let netMapSummary = null;
let loginRequested = false;
const sockets = new Map();
const appSockets = new Map();
const appTransports = new Map();
let serviceWorkerWired = false;
const allowHttp = Boolean(globalThis.__ORQELLA_ALLOW_HTTP__);
// Debug surface for the browser spike and E2E tests. It exposes no secrets.
globalThis.__orqellaGateway = {
  get state() { return lastState; },
  get loginUrl() { return loginUrl; },
  get ipn() { return ipn; },
};

function showError(error) {
  const node = $("error");
  const message = String(error?.message || error || "");
  node.hidden = !message;
  node.textContent = message;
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

function setState(state) {
  lastState = state;
  $("state").textContent = stateLabel(state);
  const needsLogin = state === "NeedsLogin" || state === "NeedsMachineAuth";
  $("login").hidden = !needsLogin;
  $("loginLink").hidden = !(needsLogin && loginUrl);
  if (loginUrl) {
    $("loginLink").href = loginUrl;
    $("loginLink").textContent = "Open the Tailscale login URL";
  }
}

async function registerServiceWorker() {
  if (!("serviceWorker" in navigator)) throw new Error("this browser does not support service workers");
  await navigator.serviceWorker.register("./gateway-sw.js", {
    scope: "./",
    type: "module",
  });
  await navigator.serviceWorker.ready;
  if (!navigator.serviceWorker.controller) {
    await new Promise((resolve) => {
      navigator.serviceWorker.addEventListener("controllerchange", resolve, { once: true });
      setTimeout(resolve, 1500);
    });
  }
}

function wireServiceWorker() {
  if (serviceWorkerWired) return;
  serviceWorkerWired = true;
  navigator.serviceWorker.addEventListener("message", async (event) => {
    if (event.data?.type !== "orqella.request" && event.data?.type !== "orqella.stream") return;
    const port = event.ports[0];
    if (!port) return;
    if (!transport || !hub) {
      port.postMessage({ type: "error", error: "Tailscale gateway is not running" });
      return;
    }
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
          transport,
          hub,
          event.data.request,
          send,
          { signal: abort.signal },
        );
      } finally {
        port.onmessage = null;
        port.close?.();
      }
      return;
    }
    try {
      const response = await proxyRequest(transport, hub, event.data.request);
      port.postMessage({ reached: true, ...response }, [response.body]);
    } catch (error) {
      port.postMessage({ ok: false, error: String(error?.message || error) });
    }
  });
}

async function probeIdentity() {
  const address = netMapSummary?.selfAddress?.split("/")[0];
  if (!address || !transport || !hub) return;
  try {
    const identityUrl = `${hub}/api/v1/tailnet/identity?ip=${encodeURIComponent(address)}`;
    let response = await transport.request(identityUrl);
    if (response.status === 401) {
      // The shell grants a read-only session when it is loaded. The identity
      // probe runs first so the UI can show the verified browser identity;
      // seed that session, then retry once.
      await transport.request(`${hub}/`);
      response = await transport.request(identityUrl);
    }
    const body = await response.json();
    const identity = body.identity;
    $("identity").textContent = identity
      ? `${identity.display_name || identity.login_name || identity.hostname}${identity.login_name ? ` <${identity.login_name}>` : ""}`
      : body.error || "unknown";
  } catch (error) {
    $("identity").textContent = String(error?.message || error);
  }
}

async function start() {
  showError("");
  $("start").disabled = true;
  $("start").textContent = "Starting…";
  try {
    hub = normalizeHubUrl($("hubUrl").value, { allowHttp });
  } catch (error) {
    showError(String(error?.message || error));
    $("start").disabled = false;
    $("start").textContent = "Start gateway";
    return;
  }
  $("hub").textContent = hub;
  $("shellSection").hidden = true;
  const authKey = $("authKey").value.trim();
  const controlURL = $("controlUrl").value.trim();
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
          if (state === "NeedsLogin" || state === "NeedsMachineAuth") requestLogin();
        },
        notifyBrowseToURL(url) {
          const safe = safeLoginUrl(url);
          if (!safe) {
            showError("Tailscale returned an unsafe login URL");
            return;
          }
          loginUrl = safe;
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
      netMapSummary = globalThis.__ORQELLA_TEST_NETMAP__ || { selfAddress: "100.64.0.1/32" };
      setState("Running");
      await onRunning();
      return;
    }
    const { createIPN } = await import("./vendor/pkg.js");
    const config = {
      wasmURL: new URL("./vendor/main.wasm", location.href).href,
      hostname: `orqella-gateway-${Math.random().toString(36).slice(2, 8)}`,
      stateStorage: {
        getState(id) {
          return sessionStorage.getItem(`orqella.tailscale.${id}`) || "";
        },
        setState(id, value) {
          sessionStorage.setItem(`orqella.tailscale.${id}`, value);
        },
      },
      panicHandler(error) {
        showError(`Tailscale WASM stopped: ${error}`);
      },
    };
    if (authKey) config.authKey = authKey;
    if (controlURL) config.controlURL = controlURL;
    ipn = await createIPN(config);
    loginUrl = "";
    loginRequested = false;
    ipn.run({
      notifyState(state) {
        setState(state);
        if (state === "NeedsLogin" || state === "NeedsMachineAuth") {
          // The browser gateway needs an explicit login() to move from
          // NeedsLogin to the interactive Tailscale flow. Calling it from the
          // state callback works whether the state arrives before or after the
          // 250ms fallback below.
          requestLogin();
        }
        if (state === "Running") void onRunning();
      },
      notifyNetMap(value) {
        netMapSummary = summarizeNetMap(value);
        if (lastState === "Running") void probeIdentity();
      },
      notifyBrowseToURL(url) {
        const safe = safeLoginUrl(url);
        if (!safe) {
          showError("Tailscale returned an unsafe login URL");
          return;
        }
        loginUrl = safe;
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
    showError(String(error?.message || error));
    $("start").disabled = false;
    $("start").textContent = "Start gateway";
  }
}

async function wireServiceWorkerAfterReady() {
  await registerServiceWorker();
  wireServiceWorker();
}

async function onRunning() {
  if (transport) return;
  transport = new TailnetTransport({ ipn, allowHttp });
  const health = await transport.request(`${hub}/healthz`).catch((error) => {
    showError(`hub check failed: ${error?.message || error}`);
    return null;
  });
  if (health) $("hub").textContent = `${hub} · HTTP ${health.status}`;
  await probeIdentity();
  $("shellSection").hidden = false;
  const shell = $("shell");
  if (shell.getAttribute("src") !== "/") {
    shell.src = "/";
  }
  $("start").textContent = "Connected";
}

function appTransport(origin) {
  if (!appTransports.has(origin)) {
    const scoped = new TailnetTransport({ ipn, allowHttp });
    // Share the shell session cookie with app origins, but keep app-set
    // cookies isolated in this transport's own jar.
    if (transport) {
      for (const [key, jar] of transport.cookies) {
        scoped.cookies.set(key, new Map(jar));
      }
    }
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

window.addEventListener("message", async (event) => {
  if (event.origin !== location.origin) {
    if (isAppOrigin(event.origin)) await handleAppMessage(event);
    return;
  }
  if (event.source !== $("shell").contentWindow) return;
  const message = event.data;
  if (!message) return;
  if (message.type === "orqella.ws.open") {
    if (!transport) {
      postWs(message.id, { event: "error" });
      return;
    }
    try {
      const socket = await transport.connectWebSocket(wsUrlFor(message.url), message.protocols || []);
      sockets.set(message.id, socket);
      socket.addEventListener("open", () => {
        postWs(message.id, { event: "open", protocol: socket.protocol || "" });
      });
      socket.addEventListener("message", (event) => {
        postWs(message.id, { event: "message", data: event.data });
      });
      socket.addEventListener("error", () => {
        postWs(message.id, { event: "error" });
      });
      socket.addEventListener("close", (event) => {
        sockets.delete(message.id);
        postWs(message.id, {
          event: "close",
          code: event.code || 1006,
          reason: event.reason || "",
          clean: event.wasClean,
        });
      });
    } catch (error) {
      showError(`WebSocket failed: ${error?.message || error}`);
      postWs(message.id, { event: "error" });
      postWs(message.id, { event: "close", code: 1006, clean: false });
    }
  } else if (message.type === "orqella.ws.send") {
    try {
      sockets.get(message.id)?.send(message.data);
    } catch (error) {
      postWs(message.id, { event: "error" });
    }
  } else if (message.type === "orqella.ws.close") {
    sockets.get(message.id)?.close(message.code, message.reason);
  }
});

function postWs(id, event) {
  $("shell").contentWindow?.postMessage(
    { type: "orqella.ws.event", id, ...event },
    location.origin,
  );
}

$("connectForm").addEventListener("submit", (event) => {
  event.preventDefault();
  void start();
});
$("login").addEventListener("click", () => {
  if (!loginUrl) return;
  window.open(loginUrl, "orqella-tailscale-login", "popup,width=520,height=760,noopener");
});
const params = new URLSearchParams(location.search);
if (params.get("hub")) $("hubUrl").value = params.get("hub");
if (params.get("controlURL")) $("controlUrl").value = params.get("controlURL");
