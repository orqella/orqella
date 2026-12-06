import {
  hubCheckLabel,
  normalizeHubUrl,
  stateLabel,
  summarizeNetMap,
} from "./core.js";
import { TailnetTransport } from "./transport.js";

const $ = (id) => document.getElementById(id);
const VENDOR_VERSION = "1.105.194-ta967b7d81-ged5f6de49";

let ipn = null;
let loginUrl = "";
let currentHub = "";
let lastState = "";
let wasmModule = null;
let transport = null;
let netMapSummary = null;
let loginRequested = false;

function showError(error) {
  const node = $("error");
  const message = String(error?.message || error || "");
  node.hidden = !message;
  node.textContent = message;
}

function setBusy(busy) {
  $("start").disabled = busy;
  $("start").textContent = busy ? "Starting…" : "Start Tailscale";
}

function requestLogin() {
  if (loginRequested || !ipn) return;
  loginRequested = true;
  try { ipn.login(); } catch (error) { showError(String(error?.message || error)); }
}

function renderState(state) {
  lastState = state;
  $("state").textContent = stateLabel(state);
  const needsLogin = state === "NeedsLogin" || state === "NeedsMachineAuth";
  $("login").hidden = !needsLogin;
  $("loginHint").hidden = !needsLogin;
  if (needsLogin) requestLogin();
}

function renderNetMap(value) {
  const summary = summarizeNetMap(value);
  $("self").textContent = summary.self
    ? `${summary.self}${summary.selfAddress ? ` · ${summary.selfAddress}` : ""}`
    : "—";
  $("peers").textContent = summary.peerCount
    ? `${summary.peerCount} visible · ${summary.onlineCount} online`
    : "—";
}

function openLogin() {
  if (!loginUrl) {
    showError("Tailscale has not returned a login URL yet. Wait for NeedsLogin, then try again.");
    return;
  }
  const popup = window.open(loginUrl, "orqella-tailscale-login", "popup,width=520,height=760");
  if (!popup) {
    showError(`The login popup was blocked. Open this URL manually:\n${loginUrl}`);
  }
}

async function loadCreateIPN() {
  if (wasmModule) return wasmModule;
  const module = await import("./vendor/pkg.js");
  if (typeof module.createIPN !== "function") {
    throw new Error("the vendored Tailscale package does not export createIPN");
  }
  wasmModule = module;
  return module;
}

async function probeHub() {
  if (!ipn || !currentHub) return;
  $("hub").textContent = "checking…";
  try {
    if (typeof ipn.dialTLS === "function") {
      transport = new TailnetTransport({ ipn });
      const health = await transport.request(`${currentHub}/healthz`);
      let detail = hubCheckLabel(health);
      // Requesting "/" mints the read-only Orqella session cookie. The
      // transport then replays that cookie on the info request.
      await transport.request(`${currentHub}/`);
      const info = await transport.request(`${currentHub}/api/v1/info`);
      if (info.ok) {
        const body = await info.json();
        detail += ` · Orqella ${body.version || "unknown"}`;
      } else {
        detail += ` · info HTTP ${info.status}`;
      }
      $("hub").textContent = detail;
      const address = netMapSummary?.selfAddress?.split("/")[0];
      if (address) {
        const identity = await transport.request(
          `${currentHub}/api/v1/tailnet/identity?ip=${encodeURIComponent(address)}`,
        );
        if (identity.ok) {
          const body = await identity.json();
          const user = body.identity?.display_name || body.serve_name || body.serve_login;
          $("identity").textContent = user
            ? `${user}${body.identity?.login_name ? ` <${body.identity.login_name}>` : ""}`
            : body.error || "unknown";
        } else {
          $("identity").textContent = `HTTP ${identity.status}`;
        }
      }
    } else {
      const response = await ipn.fetch(`${currentHub}/healthz`);
      $("hub").textContent = `${hubCheckLabel(response)} · stock GET-only client`;
      const text = await response.text();
      if (text) $("hub").textContent += ` · ${text.slice(0, 120)}`;
    }
  } catch (error) {
    $("hub").textContent = `failed: ${String(error?.message || error)}`;
  }
}

async function start() {
  showError("");
  $("loginHint").hidden = true;
  $("hub").textContent = "—";
  currentHub = normalizeHubUrl($("hubUrl").value);
  sessionStorage.setItem("orqella.tailscale.hub", currentHub);

  const authKey = $("authKey").value.trim();
  const controlURL = $("controlUrl").value.trim();
  setBusy(true);
  try {
    const { createIPN } = await loadCreateIPN();
    const wasmURL = new URL("./vendor/main.wasm", import.meta.url).href;
    const config = {
      wasmURL,
      hostname: `orqella-browser-${Math.random().toString(36).slice(2, 8)}`,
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
        setBusy(false);
      },
    };
    if (authKey) config.authKey = authKey;
    if (controlURL) config.controlURL = controlURL;

    ipn = await createIPN(config);
    loginRequested = false;
    window.__orqellaTailscaleSpike = {
      config: { ...config, authKey: authKey ? "[redacted]" : "" },
      get state() {
        return lastState;
      },
      get ipn() {
        return ipn;
      },
      get transport() {
        return transport;
      },
      probeHub,
    };
    ipn.run({
      notifyState(state) {
        renderState(state);
        if (state === "Running") {
          $("login").hidden = true;
          $("loginHint").hidden = true;
          void probeHub();
        }
      },
      notifyNetMap(value) {
        netMapSummary = summarizeNetMap(value);
        renderNetMap(value);
        if (lastState === "Running") void probeHub();
      },
      notifyBrowseToURL(url) {
        loginUrl = String(url || "");
        try {
          if (new URL(loginUrl).protocol !== "https:") throw new Error("not https");
        } catch (_) {
          showError("Tailscale returned an unsafe login URL");
          return;
        }
        $("login").hidden = false;
        $("loginHint").hidden = false;
      },
      notifyPanicRecover(error) {
        showError(`Tailscale recovered from a panic: ${error}`);
      },
    });
    // Interactive login is initiated explicitly after the IPN reaches
    // NeedsLogin. If an auth key was supplied, the node should go straight to
    // Starting/Running.
    setTimeout(() => {
      if (lastState === "NeedsLogin") requestLogin();
    }, 250);
  } catch (error) {
    showError(
      `Could not start the browser Tailscale client. Run \`npm run vendor\` in web-tailscale-spike first.\n${error?.message || error}`,
    );
    setBusy(false);
  }
}

$("connectForm").addEventListener("submit", (event) => {
  event.preventDefault();
  void start();
});
$("login").addEventListener("click", openLogin);

const params = new URLSearchParams(location.search);
const hub = params.get("hub") || sessionStorage.getItem("orqella.tailscale.hub") || "";
if (hub) $("hubUrl").value = hub;
const controlURL = params.get("controlURL") || "";
if (controlURL) $("controlUrl").value = controlURL;

// Surface the pinned package version in the UI/debug surface. This is not a
// secret and helps correlate spike results with the vendored artifact.
document.documentElement.dataset.tailscaleConnectVersion = VENDOR_VERSION;
