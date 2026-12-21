(() => {
  "use strict";
  if (parent === window || window.OrqellaClient) return;
  const link = parent.__orqellaConnectFrame?.(window);
  if (!link) return;
  const { sharedOrigin, transportId, basePath } = link;
  if (sharedOrigin) {
    navigator.serviceWorker.addEventListener("message", event => {
      if (event.source === navigator.serviceWorker.controller && event.data?.type === "orqella.connection.lost") {
        parent.postMessage({ type: "orqella.connection.lost", transportId }, location.origin);
      }
    });
  }
  function appId(host) {
    if (!/^[a-z0-9_-]+(?:\.[a-z0-9_-]+)*\.orqella\.localhost$/i.test(host)) throw new Error("Invalid app host");
    return host.slice(0, -".orqella.localhost".length);
  }
  const adapter = Object.freeze({
    version: 1, client: "connect", sharedOrigin, transportId, basePath,
    ...(link.setFocusTarget && { setFocusTarget: link.setFocusTarget }),
    resolveApp({ host }, signal) {
      signal?.throwIfAborted();
      appId(host);
      if (sharedOrigin) return location.origin;
      return `${location.protocol}//${host}${location.port ? `:${location.port}` : ""}/`;
    },
    documentUrl(path, host) {
      const url = new URL(path, location.origin);
      if (url.origin !== location.origin || url.username || url.password) throw new Error("Invalid dashboard URL");
      if (!sharedOrigin) return url.href;
      if (!host && url.pathname === "/") url.pathname = basePath;
      if (url.searchParams.has("__orqella_app") || url.searchParams.has("__orqella_node")) {
        throw new Error("Reserved app route");
      }
      if (url.searchParams.has("__orqella_transport")) {
        if (url.searchParams.getAll("__orqella_transport").length !== 1 ||
            url.searchParams.get("__orqella_transport") !== transportId || host) throw new Error("Stale transport");
      } else {
        url.search += `${url.search ? "&" : "?"}__orqella_transport=${transportId}`;
      }
      if (host) url.search += `&__orqella_app=${appId(host)}`;
      return url.href;
    },
  });
  Object.defineProperty(window, "OrqellaClient", { value: adapter });
})();
