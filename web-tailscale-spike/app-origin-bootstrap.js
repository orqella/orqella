(() => {
  "use strict";
  const path = `${location.pathname}${location.search}`;
  const id = `app-load-${Date.now()}-${Math.random().toString(16).slice(2)}`;

  function showError(message) {
    document.getElementById("status").textContent = "Could not load the app.";
    const node = document.getElementById("error");
    node.hidden = false;
    node.textContent = message;
  }

  function injectRelay(html) {
    const tag = '<script src="/app-origin-relay.js"></script>';
    if (html.includes("/app-origin-relay.js")) return html;
    const head = html.match(/<head[^>]*>/i);
    if (head) {
      const index = head.index + head[0].length;
      return `${html.slice(0, index)}${tag}${html.slice(index)}`;
    }
    return `${tag}${html}`;
  }

  function loadHtml() {
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("app load timed out")), 30_000);
      const onMessage = (event) => {
        if (event.source !== window.top) return;
        if (event.data?.type !== "orqella.app.loaded" || event.data.id !== id) return;
        clearTimeout(timer);
        window.removeEventListener("message", onMessage);
        if (event.data.error) reject(new Error(event.data.error));
        else resolve(event.data.html || "");
      };
      window.addEventListener("message", onMessage);
      window.top.postMessage(
        { type: "orqella.app.load", id, origin: location.origin, path },
        "*",
      );
    });
  }

  async function main() {
    if (!("serviceWorker" in navigator)) throw new Error("service workers are required for app origins");
    await navigator.serviceWorker.register("/__orqella_app_sw.js", {
      scope: "/",
      type: "module",
    });
    await navigator.serviceWorker.ready;
    if (!navigator.serviceWorker.controller) {
      await new Promise((resolve) => {
        navigator.serviceWorker.addEventListener("controllerchange", resolve, { once: true });
        setTimeout(resolve, 1500);
      });
    }
    const html = await loadHtml();
    document.open();
    document.write(injectRelay(html));
    document.close();
  }

  main().catch((error) => showError(String(error?.message || error)));
})();
