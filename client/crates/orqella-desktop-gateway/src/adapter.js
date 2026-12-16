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
  const adapter = Object.freeze({
    version: 1, client: "desktop",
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
