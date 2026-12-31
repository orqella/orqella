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
  const windows = new Map();
  let watching;
  function closeWindows() {
    for (const entry of windows.values()) entry.cancel();
  }
  function leaveLauncher() {
    for (const entry of windows.values()) {
      if (!entry.accepted) entry.cancel();
    }
  }
  async function watchWindows() {
    const document = crypto.randomUUID();
    const response = await windowCommand({ action: "watch", document });
    if (!response.ok) throw new Error("Application windows unavailable.");
    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    async function line() {
      while (!buffer.includes("\n")) {
        const { done, value } = await reader.read();
        if (done) throw new Error("Application session ended.");
        buffer += decoder.decode(value, { stream: true });
      }
      const end = buffer.indexOf("\n");
      const result = buffer.slice(0, end);
      buffer = buffer.slice(end + 1);
      return result;
    }
    if (await line() !== "ready") throw new Error("Application session unavailable.");
    (async () => {
      for (;;) windows.get(await line())?.finish();
    })().catch(() => {
      watching = undefined;
      for (const [id, entry] of windows) {
        // Losing observation is not evidence that an accepted app closed.
        // A later launch reacquires its live window through a fresh watcher.
        if (entry.accepted) windows.delete(id);
        else entry.cancel();
      }
    });
    return document;
  }
  async function openApp({ url, handoff }, signal, onClose, confirmHandoff) {
    signal.throwIfAborted();
    const origin = new URL(url).origin;
    if (!leases.has(origin) || (handoff && new URL(handoff).origin !== origin)) return false;
    const document = await (watching ??= watchWindows().catch(error => {
      watching = undefined;
      throw error;
    }));
    signal.throwIfAborted();
    // Plain relaunches raise the live window without discarding its work.
    // New deep links and sign-ins still need their own verified launch.
    const target = new URL(url);
    target.searchParams.delete("__orqella_access");
    if (!handoff) {
      for (const entry of windows.values()) {
        if (entry.target !== target.href) continue;
        if (!(await windowCommand({ action: "focus", id: entry.id }, signal)).ok ||
            !windows.has(entry.id)) return false;
        entry.closed = () => { if (!signal.aborted) onClose(); };
        return true;
      }
      const reused = await windowCommand({ action: "reuse", document, url: target.href }, signal);
      if (reused.ok) {
        const { id } = await reused.json();
        signal.throwIfAborted();
        const entry = { id, target: target.href, accepted: true,
          closed: () => { if (!signal.aborted) onClose(); },
          cancel() {
            if (windows.delete(id)) windowCommand({ action: "close", id }).catch(() => {});
          },
          finish() { if (windows.delete(id)) entry.closed(); },
        };
        windows.set(id, entry);
        return true;
      }
      if (reused.status !== 404) return false;
    }
    const id = crypto.randomUUID();
    const cancel = () => {
      signal.removeEventListener("abort", cancel);
      if (!windows.delete(id)) return;
      windowCommand({ action: "close", id }).catch(() => {});
    };
    const entry = { id, cancel, finish() {
      signal.removeEventListener("abort", cancel);
      if (windows.delete(id)) entry.closed?.();
    } };
    windows.set(id, entry);
    signal.addEventListener("abort", cancel, { once: true });
    try {
      const response = await windowCommand({ action: "open", document, id, url, handoff: handoff || null }, signal);
      if (!response.ok) return false;
      if (!windows.has(id)) return false;
      if (handoff && (!await confirmHandoff() ||
          !(await windowCommand({ action: "confirm", id }, signal)).ok)) {
        throw Object.assign(new Error("Sign-in was not confirmed."), { code: "handoff_failed" });
      }
      signal.throwIfAborted();
      if (!windows.has(id)) return false;
      if (!(await windowCommand({ action: "accept", id }, signal)).ok) return false;
      signal.throwIfAborted();
      if (!windows.has(id)) return false;
      // The native session owns an accepted window, independently of Home.
      signal.removeEventListener("abort", cancel);
      entry.accepted = true;
      entry.target = target.href;
      entry.closed = () => { if (!signal.aborted) onClose(); };
      return true;
    } finally {
      if (!entry.closed) cancel();
    }
  }
  window.addEventListener("pagehide", leaveLauncher);
  const adapter = Object.freeze({
    version: 1, client: "desktop",
    ...("__SHORTCUT__" ? {
      appLauncher: "__SHORTCUT__" === "linux",
      async createFocusShortcut(target, signal) {
        if (!navigator.userActivation?.isActive || window.OrqellaShell?.descriptor?.product?.id !== "io.orqella.focus") {
          throw new Error("Choose Create shortcut in Focus.");
        }
        const response = await post("/__orqella/native/shortcut", target, signal);
        if (response.status === 204) return false;
        if (response.status !== 201) throw new Error("Could not save shortcut.");
        return true;
      },
    } : {}),
    ...("__APP_VIEW__" === "yes" ? { openApp, verifiedHandoff: true, appWindows: true } : {}),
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
      else if (session?.privileged === false) {
        if (session.reconnect_required === true) closeWindows();
        reconnect("Local session ended. Choose Reconnect local service in Desktop Settings. ");
      }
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
