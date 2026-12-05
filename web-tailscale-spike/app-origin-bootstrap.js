(() => {
  "use strict";

  function showError(message) {
    document.getElementById("status").textContent = "Could not load the app.";
    const node = document.getElementById("error");
    node.hidden = false;
    node.textContent = message;
  }

  async function main() {
    if (!("serviceWorker" in navigator)) throw new Error("service workers are required for app origins");
    await navigator.serviceWorker.register("/__orqella_app_sw.js", {
      scope: "/",
      type: "module",
    });
    await Promise.race([
      navigator.serviceWorker.ready,
      new Promise((_, reject) =>
        setTimeout(() => reject(new Error("the app-origin service worker did not become ready")), 10_000),
      ),
    ]);
    const retryKey = "orqella-app-sw-retry-at";
    if (!navigator.serviceWorker.controller) {
      const previous = Number(sessionStorage.getItem(retryKey) || "0");
      if (previous && Date.now() - previous < 10_000) {
        throw new Error("the app-origin service worker did not take control");
      }
      sessionStorage.setItem(retryKey, String(Date.now()));
    } else {
      sessionStorage.removeItem(retryKey);
    }
    // Reload the same app URL through the service worker. This keeps the
    // hub's CSP/X-Frame-Options semantics and avoids executing the app HTML
    // with the bootstrap document's weaker policy. The first load after a
    // fresh registration may still be uncontrolled; the reload lets the
    // active worker claim it.
    location.reload();
  }

  main().catch((error) => showError(String(error?.message || error)));
})();
