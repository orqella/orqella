(() => {
  "use strict";
  const recovery = "/__orqella/recovery";
  const script = document.currentScript;
  const generation = script.dataset.generation;
  const descriptor = JSON.parse(script.dataset.descriptor || "null");
  // Decode names for matching, but preserve other dashboards' query bytes
  // (including bare flags like ?start) when leaving a one-time launch.
  const launchKeys = new Set(["focus", "focusNode", "focusHub", "__orqella_reload"]);
  const recoveryQuery = location.search.slice(1).split("&").filter(field =>
    !launchKeys.has(new URLSearchParams("?" + field).keys().next().value)
  ).join("&");
  const destination = recoveryQuery ? `?${recoveryQuery}` : "";
  const adapter = window.OrqellaClient ?? { version: 1, client: "browser" };
  // Never ask an incompatible bridge to rewrite a recovery URL. Its routing
  // rules may have changed, and even documentUrl() can throw before stop().
  if (adapter.version !== 1 || !["browser", "desktop", "android", "ios", "connect"].includes(adapter.client)) {
    window.stop();
    history.replaceState(null, "", location.pathname + destination);
    document.title = "Dashboard recovery · Orqella";
    const message = document.createElement("p");
    message.setAttribute("role", "alert");
    message.textContent = "This client is incompatible with the hub. Update or restore the client and reconnect. You can also open Shells and recovery from a supported browser on the hub.";
    document.documentElement.replaceChildren(message);
    return;
  }
  const urlFor = path => window.OrqellaClient?.documentUrl?.(path) ?? path;
  // A copied launch URL or a hub-wide development folder can bypass the
  // chooser. Recheck the actual client before parsing any product scripts.
  // This is a compatibility check; the daemon enforces trust and sessions.
  if (descriptor?.product && (generation || script.hasAttribute("data-development"))) {
    if (descriptor.product.adapter !== adapter.version || !descriptor.product.clients.includes(adapter.client)) {
      window.stop();
      location.replace(urlFor(recovery + destination + location.hash));
      return;
    }
  }
  if (descriptor?.product) {
    Object.freeze(descriptor.product.profiles);
    Object.freeze(descriptor.product.clients);
    Object.freeze(descriptor.product);
  }
  Object.defineProperty(window, "OrqellaShell", { value: Object.freeze({
    descriptor: Object.freeze(descriptor),
    installation: script.dataset.installation,
    version: script.dataset.version,
    generation: generation || null,
    development: script.hasAttribute("data-development"),
    offerRecovery,
  }) });
  // Recovery must stay usable even when a dashboard styles every paragraph,
  // button or dialog. Keep both prompts in the browser's own colour scheme.
  function recoveryDialog(label, message) {
    const host = document.createElement("div");
    const root = host.attachShadow({ mode: "open" });
    const style = document.createElement("style");
    style.textContent = `
      :host { all: initial !important; display: contents !important }
      dialog {
        color-scheme: light dark; color: CanvasText; background: Canvas;
        font: medium/1.5 system-ui; box-sizing: border-box; max-width: min(32em, 92vw);
        max-height: 90vh; overflow: auto; overflow-wrap: anywhere;
        padding: 1em; border: 2px solid; border-radius: .75em
      }
      p { margin: 0 0 .75em }
      button, a {
        display: inline-block; box-sizing: border-box; max-width: 100%; min-height: 44px;
        font: inherit; padding: .5em; margin: .25em 0; cursor: pointer
      }
      :focus-visible { outline: 2px solid; outline-offset: 2px }
    `;
    const dialog = document.createElement("dialog");
    dialog.setAttribute("aria-label", label);
    dialog.setAttribute("aria-describedby", "message");
    const text = document.createElement("p");
    text.id = "message";
    text.textContent = message;
    dialog.append(text);
    root.append(style, dialog);
    (document.body || document.documentElement).append(host);
    return dialog;
  }
  let prompt;
  // A raw Serve page has no native/Connect gateway. Refuse before the Kit
  // mints an app grant or sends a handoff to this browser's own localhost.
  if (script.hasAttribute("data-serve") && location.protocol === "https:" &&
      !window.OrqellaClient && window === window.top) {
    Object.defineProperty(window, "OrqellaClient", { value: Object.freeze({
      version: 1, client: "browser",
      resolveApp() {
        if (!prompt) {
          const dialog = prompt = recoveryDialog("Open this app through Orqella",
            "This dashboard is connected over Tailscale. To open a full web app, choose this hub in Orqella Connect or Desktop, then open the app there.");
          const connect = document.createElement("a");
          connect.textContent = "Open Connect";
          connect.href = "https://orqella.io/connect/";
          connect.target = "_blank";
          connect.rel = "noopener noreferrer";
          const close = document.createElement("button");
          close.textContent = "Stay here";
          close.onclick = () => dialog.close();
          dialog.onclose = () => {
            prompt = null;
            dialog.getRootNode().host.remove();
          };
          dialog.append(connect, " ", close);
          dialog.showModal();
        }
        throw new Error("This browser needs an app gateway.");
      },
    }) });
  }
  // A module can imitate the signal. Only a user action in this document
  // can leave the dashboard. Never accept a URL or text from the frame.
  function offerRecovery(frame, signal, cancelled) {
    if (prompt || signal.aborted || !frame.isConnected || !document.hasFocus() ||
        document.activeElement !== frame || !(frame instanceof HTMLIFrameElement)) return false;
    const dialog = prompt = recoveryDialog("Open dashboard recovery?",
      "Open dashboard recovery? Leaving this page may lose unsaved work.");
    const cancel = document.createElement("button");
    cancel.type = "button";
    cancel.autofocus = true;
    cancel.textContent = "Cancel";
    const open = document.createElement("button");
    open.type = "button";
    open.textContent = "Open recovery";
    function dismiss() {
      if (prompt !== dialog) return;
      signal.removeEventListener("abort", dismiss);
      prompt = null;
      dialog.close();
      dialog.getRootNode().host.remove();
      // Firefox finishes modal focus restoration after the click handler.
      // Return to the module only if nothing else has since taken focus.
      const previous = document.activeElement;
      requestAnimationFrame(() => {
        if (prompt || signal.aborted || !frame.isConnected || !document.hasFocus() ||
            (document.activeElement !== previous && document.activeElement !== frame)) return;
        frame.focus({ preventScroll: true });
        cancelled?.();
      });
    }
    cancel.onclick = dismiss;
    dialog.oncancel = event => { event.preventDefault(); dismiss(); };
    open.onclick = event => {
      if (event.isTrusted && prompt === dialog && frame.isConnected && !signal.aborted) {
        location.assign(urlFor(recovery + destination));
      }
    };
    dialog.append(cancel, " ", open);
    signal.addEventListener("abort", dismiss, { once: true });
    dialog.showModal();
    return true;
  }
  if (location.pathname.replace(/^\/__orqella_proxy\/[a-f0-9]{64}\//, "/").startsWith("/__orqella/ui/")) {
    history.replaceState(null, "", urlFor("/" + location.search + location.hash));
  }
  window.addEventListener("keydown", event => {
    if (event.isTrusted && !event.altKey && !event.isComposing && event.shiftKey &&
        (event.ctrlKey || event.metaKey) && event.code === "Period") {
      event.preventDefault();
      if (!prompt && !event.repeat) location.assign(urlFor(recovery + destination));
    }
  }, true);
  if (script.hasAttribute("data-development")) {
    document.addEventListener("DOMContentLoaded", () => {
      const link = document.createElement("a");
      link.href = urlFor(recovery + destination);
      link.textContent = "Development shell · Recovery";
      document.body.prepend(link);
    }, { once: true });
  }
  // Every installed document gets its own watchdog. Health is descriptive:
  // no persisted preference, publisher trust or rollback decision is implied.
  if (!generation) return;
  let timer;
  let dialog;
  let done = false;
  function finish() {
    done = true;
    clearTimeout(timer);
    window.removeEventListener("error", failed, true);
    window.removeEventListener("orqella:shell-ready", finish);
    dialog?.getRootNode().host.remove();
  }
  function offer(failedScript = false) {
    if (done || dialog) return;
    clearTimeout(timer);
    dialog = recoveryDialog("Dashboard recovery", failedScript ? "A dashboard script failed to start."
      : "This dashboard is taking longer than expected to start.");
    const wait = document.createElement("button");
    wait.textContent = "Keep waiting";
    wait.onclick = () => dialog.close();
    dialog.onclose = () => {
      dialog.getRootNode().host.remove();
      dialog = null;
      if (!done) timer = setTimeout(offer, 10000);
    };
    dialog.append(wait);
    for (const [label, url] of [["Recovery", recovery], ["Open official once", "/__orqella/ui/embedded"]]) {
      const link = document.createElement("a");
      link.textContent = label;
      link.href = urlFor(url + destination);
      dialog.append(" ", link);
    }
    dialog.showModal();
  }
  function failed(event) {
    if (event.target instanceof HTMLScriptElement || (event instanceof ErrorEvent && event.filename)) offer(true);
  }
  window.addEventListener("error", failed, true);
  window.addEventListener("orqella:shell-ready", finish);
  window.addEventListener("pagehide", finish, { once: true });
  timer = setTimeout(offer, 10000);
})();
