// Loaded synchronously before the daemon controller or bundle entry point.
(() => {
  "use strict";
  if (window !== window.top || window.OrqellaClient) return;
  const nativeToken = "__NATIVE_TOKEN__";
  const leases = new Set();
  const frames = new Map();
  const post = (path, body, signal) => fetch(path, {
    method: "POST", redirect: "error", cache: "no-store", signal,
    headers: { "Content-Type": "application/json", "X-Orqella-Native": nativeToken },
    body: JSON.stringify(body),
  });
  const windowCommand = (body, signal) => post("/__orqella/native/app-view", body, signal);
  async function openApp({ url, handoff }, signal, onClose, confirmHandoff) {
    signal.throwIfAborted();
    const origin = new URL(url).origin;
    if (!leases.has(origin) || (handoff && new URL(handoff).origin !== origin)) return false;
    const id = crypto.randomUUID();
    const cancel = () => {
      signal.removeEventListener("abort", cancel);
      window.removeEventListener("pagehide", cancel);
      windowCommand({ action: "close", id }).catch(() => {});
    };
    signal.addEventListener("abort", cancel, { once: true });
    window.addEventListener("pagehide", cancel, { once: true });
    let active = false;
    try {
      const response = await windowCommand({ action: "open", id, url, handoff: handoff || null }, signal);
      if (!response.ok) return false;
      // The first byte acknowledges WebKit load. EOF means the app closed.
      const reader = response.body.getReader();
      const first = await reader.read();
      if (first.done || first.value[0] !== 49) return false;
      if (handoff && (!await confirmHandoff() ||
          !(await windowCommand({ action: "confirm", id }, signal)).ok)) {
        throw Object.assign(new Error("Sign-in was not confirmed."), { code: "handoff_failed" });
      }
      signal.throwIfAborted();
      active = true;
      const finish = () => {
        signal.removeEventListener("abort", cancel);
        window.removeEventListener("pagehide", cancel);
        if (!signal.aborted) onClose();
      };
      reader.read().then(finish, finish);
      return true;
    } finally {
      if (!active && !signal.aborted) cancel();
    }
  }
  const adapter = Object.freeze({
    version: 1, client: "desktop",
    ...("__APP_VIEW__" === "yes" ? { openApp, verifiedHandoff: true } : {}),
    async resolveApp({ node, mount, host }, signal) {
      const response = await post("/__orqella/native/app-origin", { node, mount, canonical_host: host }, signal);
      if (!response.ok) throw new Error("Could not allocate application origin.");
      const { origin } = await response.json();
      signal?.throwIfAborted();
      leases.add(new URL(origin).origin);
      return origin;
    },
    registerFrame({ frame, kind, origin }) {
      if (kind !== "app") return () => {};
      if (!leases.has(origin) || !(frame instanceof HTMLIFrameElement) || !frame.isConnected) {
        throw new Error("Unrecognized application frame.");
      }
      const source = frame.contentWindow;
      const entry = { frame, origin };
      frames.set(source, entry);
      return () => { if (frames.get(source) === entry) frames.delete(source); };
    },
    async fullscreen(enabled, signal) {
      return (await post("/__orqella/native/fullscreen", { enabled: !!enabled }, signal)).ok;
    },
    async settings(signal) {
      return (await post("/__orqella/native/settings", {}, signal)).ok;
    },
    async notify(title, body = "", signal) {
      return (await post("/__orqella/native/notify", { title, body }, signal)).ok;
    },
    openExternal(url) {
      const target = new URL(url);
      if (!["https:", "http:"].includes(target.protocol) || target.username || target.password) return false;
      // The desktop navigation policy opens this in the system browser.
      window.location.assign(target.href);
      return true;
    },
  });
  Object.defineProperty(window, "OrqellaClient", { value: adapter });
  // Only the local desktop session uses this check. A public health response
  // cannot tell us whether the document still has its original sign-in.
  if ("__LOCAL_SERVICE__" === "yes") {
    const offline = document.currentScript.hasAttribute("data-offline");
    if (offline) history.replaceState(null, "", location.pathname);
    let notice, status;
    function reconnect(message) {
      if (notice?.isConnected) {
        if (status.textContent !== message) status.textContent = message;
        return;
      }
      // Dashboard CSS must not restyle the native action or its warning.
      notice = document.createElement("div");
      notice.style.setProperty("all", "initial", "important");
      notice.style.setProperty("display", "contents", "important");
      const root = notice.attachShadow({ mode: "open" });
      const panel = document.createElement("aside");
      Object.assign(panel.style, {
        all: "initial", position: "fixed", inset: "auto 3vw 3vh", zIndex: "2147483647",
        colorScheme: "light dark", boxSizing: "border-box", maxHeight: "90vh", overflow: "auto",
        background: "Canvas", color: "CanvasText", border: "1px solid",
        padding: "1em", font: "medium/1.5 system-ui", overflowWrap: "anywhere",
      });
      status = document.createElement("span");
      status.id = "connection";
      status.setAttribute("role", "status");
      const open = document.createElement("button");
      open.textContent = "Open Desktop Settings";
      open.setAttribute("aria-describedby", status.id);
      Object.assign(open.style, { font: "inherit", minHeight: "44px", maxWidth: "100%", cursor: "pointer" });
      open.onclick = async () => {
        if (!await adapter.settings().catch(() => false)) {
          status.textContent = "Use the Desktop menu to open Settings. ";
        }
      };
      panel.append(status, open);
      root.append(panel);
      document.body.append(notice);
      status.textContent = message;
    }
    async function checkLocal() {
      let session;
      const control = new AbortController();
      const timeout = setTimeout(() => control.abort(), 4000);
      try {
        const response = await fetch("/__orqella/session", {
          cache: "no-store", redirect: "error", signal: control.signal,
        });
        if (response.ok) session = await response.json();
      } catch { /* unavailable */ }
      clearTimeout(timeout);
      if (session?.privileged === true) notice?.remove();
      else if (session?.privileged === false) reconnect("Local session ended. Choose Reconnect local service in Desktop Settings. ");
      else reconnect("Local service unavailable. Copy unsaved work before leaving to reconnect. ");
      setTimeout(checkLocal, 10000);
    }
    window.addEventListener("DOMContentLoaded", () => {
      if (offline) reconnect("Choose Reconnect local service in Desktop Settings. ");
      else setTimeout(checkLocal, 1500);
    }, { once: true });
  }
  window.addEventListener("keydown", event => {
    if (!(event.ctrlKey || event.metaKey) || event.key !== ",") return;
    event.preventDefault();
    adapter.settings().catch(() => {});
  });
  window.addEventListener("message", event => {
    const entry = frames.get(event.source);
    if (!entry?.frame.isConnected || entry.frame.contentWindow !== event.source ||
        entry.origin !== event.origin || event.data?.type !== "orqella:notify") return;
    const { title, body = "" } = event.data;
    if (typeof title === "string" && typeof body === "string") adapter.notify(title, body).catch(() => {});
  });
})();
