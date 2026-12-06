(() => {
  "use strict";
  // Runs in the Orqella shell inside the gateway iframe. The shell's app
  // resolver expects a root origin; the gateway maps that origin to the hub
  // app host and proxies it through the per-origin service worker.
  window.__ORQELLA_APP_ORIGIN_RESOLVER = (payload) => {
    try {
      const configured = typeof payload?.host === "string"
        ? payload.host.trim().replace(/:\d+$/, "")
        : "";
      const mount = String(payload?.mount || "").trim();
      const node = payload?.node && payload.node !== "local" ? `${payload.node}.` : "";
      const host = configured || (mount ? `${mount}.${node}orqella.localhost` : "");
      if (!host || !host.endsWith(".orqella.localhost")) return "";
      const port = location.port ? `:${location.port}` : "";
      return `${location.protocol}//${host}${port}/`;
    } catch {
      return "";
    }
  };
})();
