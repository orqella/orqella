(() => {
  "use strict";
  const recovery = "/__orqella/recovery";
  const script = document.currentScript;
  const generation = script.dataset.generation;
  const descriptor = JSON.parse(script.dataset.descriptor || "null");
  const destination = location.search;
  const urlFor = path => window.OrqellaClient?.documentUrl?.(path) ?? path;
  // A copied launch URL or a hub-wide development folder can bypass the
  // chooser. Recheck the actual client before parsing any product scripts.
  // This is a compatibility check; the daemon enforces trust and sessions.
  if (descriptor?.product && (generation || script.hasAttribute("data-development"))) {
    const adapter = window.OrqellaClient ?? { version: 1, client: "browser" };
    if (descriptor.product.adapter !== adapter.version || !descriptor.product.clients.includes(adapter.client)) {
      const fallback = urlFor(recovery + destination + location.hash);
      window.stop();
      location.replace(fallback);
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
  let prompt;
  // A module can imitate the signal. Only a user action in this document
  // can leave the dashboard. Never accept a URL or text from the frame.
  function offerRecovery(frame, signal, cancelled) {
    if (prompt || signal.aborted || !frame.isConnected || !document.hasFocus() ||
        document.activeElement !== frame || !(frame instanceof HTMLIFrameElement)) return false;
    const dialog = prompt = document.createElement("dialog");
    dialog.setAttribute("aria-label", "Open dashboard recovery?");
    dialog.style.cssText = "color-scheme:light dark;font:1rem/1.5 system-ui;max-width:min(30rem,85vw);padding:1.25rem;border-radius:.75rem";
    const text = document.createElement("p");
    text.textContent = "Open dashboard recovery? Leaving this page may lose unsaved work.";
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
      dialog.remove();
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
    dialog.append(text, cancel, " ", open);
    document.body.append(dialog);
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
    dialog?.remove();
  }
  function offer(failedScript = false) {
    if (done || dialog?.open) return;
    clearTimeout(timer);
    dialog = document.createElement("dialog");
    dialog.setAttribute("aria-label", "Dashboard recovery");
    dialog.style.cssText = "color-scheme:light dark;font:1rem/1.5 system-ui;max-width:min(30rem,85vw);padding:1.25rem;border-radius:.75rem";
    const text = document.createElement("p");
    text.textContent = failedScript ? "A dashboard script failed to start." : "This dashboard is taking longer than expected to start.";
    dialog.append(text);
    const wait = document.createElement("button");
    wait.textContent = "Keep waiting";
    wait.onclick = () => dialog.close();
    dialog.onclose = () => {
      dialog.remove();
      if (!done) timer = setTimeout(offer, 10000);
    };
    dialog.append(wait);
    for (const [label, url] of [["Recovery", recovery], ["Open official once", "/__orqella/ui/embedded"]]) {
      const link = document.createElement("a");
      link.textContent = label;
      link.href = urlFor(url + destination);
      dialog.append(" ", link);
    }
    (document.body || document.documentElement).append(dialog);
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
