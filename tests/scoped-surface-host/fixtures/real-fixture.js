(() => {
  const hub = "real-hub";
  const moduleId = "sample";
  const destination = Object.freeze({
    version: 1, hub, kind: "module", node: "local", machine: hub, module: moduleId,
  });
  const fixture = window.__probeFixture = { control: null, ready: null, messages: [], errors: [] };
  window.addEventListener("error", event => fixture.errors.push(String(event.message || event.error || "window error")));
  window.addEventListener("unhandledrejection", event => fixture.errors.push(String(event.reason?.stack || event.reason)));

  async function native(path, options = {}) {
    const payload = {
      path, method: options.method || "GET",
      headers: options.headers || {},
      body: typeof options.body === "string" ? options.body : null,
    };
    const response = await fetch("/__native/transport", {
      method: "POST", cache: "no-store", headers: { "Content-Type": "application/json" },
      body: JSON.stringify(payload),
    });
    return new Response(await response.text(), {
      status: response.status,
      headers: { "Content-Type": response.headers.get("content-type") || "application/json" },
    });
  }
  const moduleTransport = Object.freeze({
    fetch(path, options = {}) { return native(path, options); },
    socket() { throw new Error("Real probe sockets are not configured"); },
  });
  const adapter = Object.freeze({
    version: 1, owner: window, origin: location.origin, destination,
    moduleOriginSuffix: ".modules.orqella.localhost",
    transport: native, moduleTransport,
    attach(control) { fixture.control = control; window.__scopedControl = control; },
  });
  Object.defineProperty(window, "__orqellaScopedHostV1", {
    value: adapter, writable: false, configurable: false, enumerable: false,
  });

  const pending = new Map();
  let nextId = 1;
  window.addEventListener("message", event => {
    const frame = document.querySelector("main iframe");
    if (!frame || event.source !== frame.contentWindow) return;
    const data = event.data;
    if (data?.type === "probe-module") {
      fixture.messages.push({ event: data.event, marker: data.marker, draft: data.draft,
        value: data.value, error: data.error || null, state: data.state || null });
      if (data.event === "ready") fixture.ready = data;
      return;
    }
    if (data?.type === "probe-reply" && pending.has(data.id)) {
      const { resolve, reject, timer } = pending.get(data.id);
      clearTimeout(timer); pending.delete(data.id);
      if (data.ok) resolve(data); else reject(new Error(data.error || "Module command failed"));
    }
  });

  const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
  async function waitFor(check, label, timeout = 25000) {
    const started = Date.now();
    for (;;) {
      let value;
      try { value = await check(); } catch { value = false; }
      if (value) return value;
      if (Date.now() - started > timeout) throw new Error(`Timed out waiting for ${label}`);
      await sleep(20);
    }
  }
  function command(action, values = {}) {
    const frame = document.querySelector("main iframe");
    if (!frame) throw new Error("Module frame is not mounted");
    const id = nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => { pending.delete(id); reject(new Error(`Module command ${action} timed out`)); }, 10000);
      pending.set(id, { resolve, reject, timer });
      frame.contentWindow.postMessage({ type: "probe-command", id, action, ...values }, "*");
    });
  }
  async function rows() {
    const { openRecoveryStore } = await import("/__orqella/view-assets/recovery-store.js");
    const store = openRecoveryStore();
    try { return await store.list(); } finally { await store.close(); }
  }
  async function seedSibling() {
    const { openRecoveryStore } = await import("/__orqella/view-assets/recovery-store.js");
    const scopeB = {
      version: 1, installation: "55555555-5555-4555-8555-555555555555",
      approval: "66666666-6666-4666-8666-666666666666",
      generation: "77777777-7777-4777-8777-777777777777",
      device: "88888888-8888-4888-8888-888888888888", destination: { kind: "module", id: moduleId },
    };
    const ownerB = "c".repeat(64), bindingB = "d".repeat(64);
    const store = openRecoveryStore();
    try {
      const epoch = await store.epoch(ownerB, bindingB, scopeB);
      await store.put({
        id: "real-sibling", root: "real-sibling-root", slot: "sibling-slot",
        destination: JSON.stringify(destination), machine: hub, module: moduleId,
        owner: ownerB, binding: bindingB, purgeScope: scopeB,
        schema: "fixture.sibling", version: 1, state: { text: "real-sibling-survives" },
        dirty: false, updated: Date.now(),
      }, undefined, epoch);
    } finally { await store.close(); }
  }
  async function nativeState() {
    return (await fetch("/__native/state", { cache: "no-store" })).json();
  }
  function finish(value) { window.__probeResult = JSON.stringify(value); }
  async function post(path) {
    const response = await fetch(path, { method: "POST" });
    if (!response.ok) throw new Error(`${path} failed: ${response.status} ${await response.text()}`);
    return response.json();
  }

  async function run() {
    try {
      await waitFor(() => fixture.control && fixture.ready, "real scoped host and module");
      const before = await command("info");
      await command("save", { text: "real-draft", dirty: false });
      await waitFor(async () => (await command("info")).draft === "real-draft", "real draft save");
      const startupNative = await nativeState();

      await fixture.control.suspend();
      const whilePaused = await command("info");
      await post("/__native/renew");
      await post("/__native/use-candidate?invalid=1");
      const stateBeforeDenied = await nativeState();
      const denied = await fixture.control.adopt();
      const deniedInfo = await command("info");
      const deniedRows = (await rows()).map(row => row.state?.text).sort();
      const deniedStatus = document.querySelector("#status").textContent;
      const deniedControl = fixture.control.state;
      const afterDenied = await nativeState();

      await post("/__native/use-candidate");
      const stateBeforeAdopt = await nativeState();
      const adopted = await fixture.control.adopt();
      const after = await command("info");
      const afterCount = document.querySelectorAll("main iframe").length;
      const afterBoots = fixture.messages.filter(m => m.event === "boot").length;
      const afterAdopt = await nativeState();
      await post("/__native/commit-candidate");

      await seedSibling();
      const beforeConceal = (await rows()).map(row => row.state?.text).sort();
      const concealed = await fixture.control.conceal();
      await sleep(100);
      const afterConceal = (await rows()).map(row => row.state?.text).sort();
      finish({
        case: "real", before, whilePaused, denied, deniedInfo, deniedRows, deniedStatus, deniedControl,
        adopted, after, concealed, beforeConceal, afterConceal,
        control: fixture.control.state,
        afterIframeCount: afterCount, afterBootMessages: afterBoots,
        iframeCount: document.querySelectorAll("main iframe").length,
        bootMessages: fixture.messages.filter(m => m.event === "boot").length,
        restoredMessages: fixture.messages.filter(m => m.event === "restored").length,
        startup: { activeRevision: startupNative.activeRevision,
          requests: startupNative.requests.slice(0, startupNative.requestCount) },
        deniedRequests: afterDenied.requests.slice(stateBeforeDenied.requestCount, afterDenied.requestCount),
        adoptRequests: afterAdopt.requests.slice(stateBeforeAdopt.requestCount, afterAdopt.requestCount),
        revisions: { initial: startupNative.activeRevision, adopted: afterAdopt.activeRevision },
      });
    } catch (error) {
      finish({ case: "real", fatal: String(error?.stack || error),
        debug: { control: !!fixture.control, ready: !!fixture.ready, messages: fixture.messages,
          errors: fixture.errors, status: document.querySelector("#status")?.textContent } });
    }
  }
  if (document.readyState === "loading") window.addEventListener("DOMContentLoaded", () => void run(), { once: true });
  else void run();
})();
