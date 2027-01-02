(() => {
  const query = new URLSearchParams(location.search);
  const caseName = query.get("case") || "basic";
  const windowId = query.get("id") || "one";
  const hub = "hub-probe";
  const moduleId = "sample";
  const ownerA = "a".repeat(64);
  const ownerB = "c".repeat(64);
  const bindingA = "b".repeat(64);
  const bindingB = "d".repeat(64);
  const revisionA = "1".repeat(64);
  const revisionB = "2".repeat(64);
  const scopeA = Object.freeze({
    version: 1,
    installation: "11111111-1111-4111-8111-111111111111",
    approval: "22222222-2222-4222-8222-222222222222",
    generation: "33333333-3333-4333-8333-333333333333",
    device: "44444444-4444-4444-8444-444444444444",
    destination: Object.freeze({ kind: "module", id: moduleId }),
  });
  const scopeB = Object.freeze({
    version: 1,
    installation: "55555555-5555-4555-8555-555555555555",
    approval: "66666666-6666-4666-8666-666666666666",
    generation: "77777777-7777-4777-8777-777777777777",
    device: "88888888-8888-4888-8888-888888888888",
    destination: Object.freeze({ kind: "module", id: moduleId }),
  });
  const destination = Object.freeze({
    version: 1, hub, kind: "module", node: "local", machine: hub, module: moduleId,
  });
  const module = Object.freeze({
    id: moduleId, name: "Sample", version: "1.0.0", api_version: "1", description: "scoped fixture",
    node_scope: "hub", enabled: true, has_page: true, has_overview: true, remote_node: "local",
    browser_origin_id: "m-0123456789abcdef", instance_id: "inst-1",
    permission_revision: "perm-1", recovery_id: "rec-1",
    permissions: [], granted_permissions: [], pending_permissions: [], frame_origins: [], config: {},
    grant_ids: {}, ws_token: "",
  });
  const state = {
    revision: revisionA, owner: ownerA, binding: bindingA, scope: scopeA,
    failSession: false, failRecovery: false, deny: null, failNextRule: null, holdRule: null,
    requests: [], moduleRequests: [], messages: [], errors: [],
  };
  window.addEventListener("error", event => state.errors.push(String(event.message || event.error || "window error")));
  window.addEventListener("unhandledrejection", event => state.errors.push(String(event.reason?.stack || event.reason)));
  const fixture = window.__probeFixture = {
    state, scopeA, scopeB, destination, module, control: null, ready: null, messages: state.messages,
    failNext(path, remaining = 1, options = {}) { state.failNextRule = { path, remaining, ...options }; },
    holdNext(path, remaining = 1, mode) {
      const rule = { path, remaining, mode, held: false, release: null };
      rule.promise = new Promise(resolve => { rule.release = resolve; });
      state.holdRule = rule;
      return rule;
    },
  };
  const json = (value, status = 200) => new Response(JSON.stringify(value), {
    status, headers: { "Content-Type": "application/json" },
  });
  const record = (list, path, options = {}) => list.push({
    path, method: (options.method || "GET").toUpperCase(),
    revision: options.headers?.["X-Orqella-Session-Revision"] || null,
    mode: fixture.mode || "none",
  });

  async function transport(path, options = {}) {
    record(state.requests, path, options);
    if (path.startsWith("/api/")) {
      const headers = options.headers || {};
      // Match Core scoped pages: every scoped API read carries X-Orqella:1 and
      // the exact page-owner revision.
      if (headers["X-Orqella"] !== "1" || headers["X-Orqella-Session-Revision"] !== state.revision) {
        return json({}, 401);
      }
    }
    const rule = state.failNextRule;
    if (rule && rule.path === path && (rule.mode === undefined || fixture.mode === rule.mode)) {
      rule.remaining -= 1;
      if (rule.remaining <= 0) {
        state.failNextRule = null;
        if (rule.status) return json({}, rule.status);
        throw new TypeError("injected transient transport failure");
      }
    }
    const hold = state.holdRule;
    if (hold && path === hold.path && (hold.mode === undefined || fixture.mode === hold.mode)) {
      hold.remaining -= 1;
      if (hold.remaining <= 0) {
        state.holdRule = null;
        hold.held = true;
        await hold.promise;
      }
    }
    const candidateMode = String(fixture.mode || "").startsWith("candidate");
    if (candidateMode && state.deny === "expired") return json({}, 401);
    if (candidateMode && state.deny === "policy" && path === "/api/v1/views/module/recovery") return json({}, 403);
    if (state.failSession && path === "/__orqella/session") throw new TypeError("network unavailable");
    if (path === "/__orqella/session") {
      return json({ privileged: true, dashboard: true, reconnect_required: false,
        session_revision: state.revision });
    }
    if (path === "/api/v1/info") {
      return json({ config: { machine_id: hub }, node: { id: "local", name: "Local" },
        platform: { local: { features: [] }, features: [] } });
    }
    if (path === "/api/v1/nodes/local/modules") return json([module]);
    if (path === "/api/v1/views/recovery") return json({ owner: state.owner });
    if (path === "/api/v1/views/module/recovery") {
      if (state.failRecovery) throw new TypeError("recovery network unavailable");
      return json({ owner: state.owner, binding: state.binding, purgeScope: state.scope });
    }
    throw new Error(`Unexpected fixture hub request: ${path}`);
  }

  async function moduleFetch(path, options = {}) {
    record(state.moduleRequests, path, options);
    if (path === "/m/sample/" || path === "/m/sample") {
      const response = await fetch("/__probe/module.html", { cache: "no-store" });
      return new Response(await response.text(), { status: response.status,
        headers: { "Content-Type": "text/html; charset=utf-8" } });
    }
    return new Response("not found", { status: 404 });
  }

  const moduleTransport = Object.freeze({
    fetch: moduleFetch,
    socket() { throw new Error("Socket fixture is not configured"); },
  });
  const adapter = Object.freeze({
    version: 1,
    owner: window,
    origin: location.origin,
    destination,
    moduleOriginSuffix: ".modules.orqella.localhost",
    transport,
    moduleTransport,
    attach(control) {
      fixture.control = control;
      window.__scopedControl = control;
    },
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
      state.messages.push({ event: data.event, marker: data.marker, draft: data.draft,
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
  async function waitFor(check, label, timeout = 20000) {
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
  async function mounted() {
    await waitFor(() => fixture.control && fixture.ready, "scoped host and module");
    const frame = document.querySelector("main iframe");
    return { control: fixture.control, frame, info: await command("info") };
  }
  async function draft(text, dirty = false) {
    await command("save", { text, dirty });
    return await waitFor(async () => {
      const info = await command("info");
      return info.draft === text ? info : false;
    }, `draft ${text}`);
  }
  async function rows() {
    const { openRecoveryStore } = await import("/__orqella/view-assets/recovery-store.js");
    const store = openRecoveryStore();
    try { return await store.list(); } finally { await store.close(); }
  }
  async function scopeStatus(scope) {
    const { openRecoveryStore } = await import("/__orqella/view-assets/recovery-store.js");
    const store = openRecoveryStore();
    try { return await store.purgeStatus(scope); } finally { await store.close(); }
  }
  async function seedSibling() {
    const { openRecoveryStore } = await import("/__orqella/view-assets/recovery-store.js");
    const store = openRecoveryStore();
    try {
      const epoch = await store.epoch(ownerB, bindingB, scopeB);
      await store.put({
        id: "sibling-checkpoint", root: "sibling-root", slot: "sibling-slot",
        destination: JSON.stringify(destination), machine: hub, module: moduleId,
        owner: ownerB, binding: bindingB, purgeScope: scopeB,
        schema: "fixture.sibling", version: 1, state: { text: "sibling-survives" },
        dirty: false, updated: Date.now(),
      }, undefined, epoch);
    } finally { await store.close(); }
  }
  function finish(value) { window.__probeResult = JSON.stringify(value); }
  function setMode(value) { fixture.mode = value; }
  const summary = list => list.map(({ path, method, revision }) => ({ path, method, revision }));

  async function setup(text = "initial-draft") {
    const start = await mounted();
    const saved = await draft(text, false);
    return { ...start, saved };
  }

  async function run() {
    try {
      if (caseName === "basic") {
        const start = await setup();
        const requests = summary(state.requests);
        finish({
          case: caseName, info: start.info, saved: start.saved, requests,
          moduleRequests: summary(state.moduleRequests),
          homeLinkHidden: document.querySelector('header a[href="/"]').hidden,
          helpHidden: document.querySelector('aside a[href^="/__orqella/recovery"]').hidden,
          signOutHidden: document.querySelector("#signOut").hidden,
          savedVisible: !document.querySelector("#savedDrafts").hidden,
          firstRequest: requests[0]?.path || null,
          firstApiRequest: requests.find(r => r.path.startsWith("/api/")) || null,
          asideHidden: document.querySelector("aside").hidden,
          title: document.title,
          homeOnly: requests.filter(r => r.path === "/__orqella/recovery" ||
            r.path === "/api/v1/views/session/end" || r.path.startsWith("/api/v1/shell/")),
        });
        return;
      }
      if (caseName === "renew") {
        const start = await setup("before-renew");
        setMode("suspended");
        const suspended = await fixture.control.suspend();
        const whilePaused = await command("info");
        const requestStart = state.requests.length;
        const moduleStart = state.moduleRequests.length;
        state.revision = revisionB;
        setMode("candidate");
        const adopted = await fixture.control.adopt();
        const after = await command("info");
        const during = summary(state.requests.slice(requestStart));
        const unexpected = during.filter(r => ![
          "/__orqella/session", "/api/v1/info", "/api/v1/nodes/local/modules",
          "/api/v1/views/recovery", "/api/v1/views/module/recovery",
        ].includes(r.path) || (r.method === "POST" && r.path !== "/api/v1/views/module/recovery"));
        finish({
          case: caseName, before: start.info, whilePaused, after, suspended, adopted,
          control: fixture.control.state, during, unexpected,
          moduleDuring: summary(state.moduleRequests.slice(moduleStart)),
          iframeCount: document.querySelectorAll("main iframe").length,
          bootMessages: state.messages.filter(m => m.event === "boot").length,
          restoredMessages: state.messages.filter(m => m.event === "restored").length,
          asideHidden: document.querySelector("aside").hidden,
        });
        return;
      }
      if (caseName === "paused") {
        const start = await setup("pause-retain");
        setMode("suspended");
        await fixture.control.suspend();
        state.failSession = true;
        setMode("candidate-fail");
        const first = await fixture.control.adopt();
        const duringFail = await command("info");
        const statusAfterFail = document.querySelector("#status").textContent;
        const retryHidden = document.querySelector("#retry").hidden;
        state.failSession = false;
        state.revision = revisionB;
        setMode("candidate-retry");
        const second = await fixture.control.adopt();
        const after = await command("info");
        finish({ case: caseName, before: start.info, first, duringFail, statusAfterFail, retryHidden,
          second, after, control: fixture.control.state,
          iframeCount: document.querySelectorAll("main iframe").length,
          bootMessages: state.messages.filter(m => m.event === "boot").length,
          asideHidden: document.querySelector("aside").hidden });
        return;
      }
      if (caseName === "split-adopt") {
        const start = await setup("split-draft");
        setMode("suspended");
        await fixture.control.suspend();
        const pausedInfo = await command("info");
        state.revision = revisionB;
        const moduleStart = state.moduleRequests.length;
        setMode("candidate");
        const verify = await fixture.control.verifyAdopt(scopeA, 7);
        const midControl = fixture.control.state;
        const midInfo = await command("info");
        const moduleDuringVerify = state.moduleRequests.length - moduleStart;
        const mismatch = await fixture.control.commitAdopt(scopeA, revisionB, 6);
        const afterMismatch = fixture.control.state;
        const commit = await fixture.control.commitAdopt(scopeA, revisionB, 7);
        const after = await command("info");
        finish({
          case: caseName, before: start.info, pausedInfo, verify, midControl, midInfo,
          moduleDuringVerify, mismatch, afterMismatch, commit, after, control: fixture.control.state,
          iframeCount: document.querySelectorAll("main iframe").length,
          bootMessages: state.messages.filter(m => m.event === "boot").length,
        });
        return;
      }
      if (caseName === "split-races") {
        const start = await setup("split-race-draft");
        setMode("suspended");
        await fixture.control.suspend();
        state.revision = revisionB;
        const rule = fixture.holdNext("/api/v1/views/module/recovery", 2, "candidate");
        setMode("candidate");
        const verify = await fixture.control.verifyAdopt(scopeA, 9);
        const pending = fixture.control.commitAdopt(scopeA, revisionB, 9);
        await waitFor(() => rule.held, "held commit validation probe");
        const moduleStart = state.moduleRequests.length;
        const suspend = await fixture.control.suspend();
        const suspendedControl = fixture.control.state;
        rule.release();
        const commit = await pending;
        const after = await command("info");
        finish({
          case: caseName, before: start.info, verify, suspend, suspendedControl, commit,
          after, control: fixture.control.state, moduleDuringCommit: state.moduleRequests.length - moduleStart,
          iframeCount: document.querySelectorAll("main iframe").length,
          bootMessages: state.messages.filter(m => m.event === "boot").length,
        });
        return;
      }
      if (caseName === "conceal-scope") {
        const start = await setup("scope-exact-draft");
        await seedSibling();
        const beforeRows = (await rows()).map(r => r.state?.text).sort();
        const wrong = await fixture.control.conceal(scopeB);
        const wrongIframe = document.querySelectorAll("main iframe").length;
        const wrongRows = (await rows()).map(r => r.state?.text).sort();
        const right = await fixture.control.conceal(scopeA);
        await sleep(100);
        const finalRows = (await rows()).map(r => r.state?.text).sort();
        finish({
          case: caseName, before: start.info, beforeRows, wrong, wrongIframe, wrongRows,
          right, finalRows, control: fixture.control.state,
          iframeCount: document.querySelectorAll("main iframe").length,
        });
        return;
      }
      if (caseName === "mark-changed") {
        const start = await setup("mark-changed-draft");
        const first = fixture.control.markChanged();
        const firstState = fixture.control.state;
        const statusText = document.querySelector("#status").textContent;
        const retryText = document.querySelector("#retry").textContent;
        const retryHidden = document.querySelector("#retry").hidden;
        const afterInfo = await command("info");
        const second = fixture.control.markChanged();
        const changedAdopt = await fixture.control.adopt();
        const rowsAfter = (await rows()).map(r => r.state?.text).sort();
        finish({
          case: caseName, before: start.info, first, firstState, statusText, retryText,
          retryHidden, afterInfo, second, changedAdopt, rowsAfter,
          control: fixture.control.state,
          iframeCount: document.querySelectorAll("main iframe").length,
          bootMessages: state.messages.filter(m => m.event === "boot").length,
        });
        return;
      }
      if (caseName === "changed") {
        const start = await setup("changed-retain");
        setMode("suspended");
        await fixture.control.suspend();
        state.revision = revisionB;
        state.owner = ownerB;
        state.binding = bindingB;
        state.scope = scopeB;
        setMode("changed");
        const first = await fixture.control.adopt();
        const during = await command("info");
        const statusText = document.querySelector("#status").textContent;
        const retryText = document.querySelector("#retry").textContent;
        const retryHidden = document.querySelector("#retry").hidden;
        const second = await fixture.control.adopt();
        finish({ case: caseName, before: start.info, first, during, statusText, retryText, retryHidden,
          second, control: fixture.control.state,
          iframeCount: document.querySelectorAll("main iframe").length,
          bootMessages: state.messages.filter(m => m.event === "boot").length });
        return;
      }
      if (caseName === "concurrent-adopt") {
        const start = await setup("concurrent-draft");
        setMode("suspended");
        await fixture.control.suspend();
        state.revision = revisionB;
        const rule = fixture.holdNext("/api/v1/info", 1, "candidate");
        setMode("candidate");
        const first = fixture.control.adopt();
        await waitFor(() => rule.held, "held candidate info probe");
        const requestCount = state.requests.length;
        const second = fixture.control.adopt();
        await sleep(80);
        const during = state.requests.length - requestCount;
        const moduleDuring = state.moduleRequests.length;
        rule.release();
        const [one, two] = await Promise.all([first, second]);
        const after = await command("info");
        finish({ case: caseName, before: start.info, first: one, second: two,
          requestsWhileSecondJoined: during, moduleDuring, after,
          control: fixture.control.state,
          iframeCount: document.querySelectorAll("main iframe").length,
          bootMessages: state.messages.filter(m => m.event === "boot").length });
        return;
      }
      if (caseName === "suspend-during-adopt") {
        const start = await setup("suspend-race-draft");
        setMode("suspended");
        await fixture.control.suspend();
        state.revision = revisionB;
        const rule = fixture.holdNext("/api/v1/views/module/recovery", 2, "candidate");
        setMode("candidate");
        const pending = fixture.control.adopt();
        await waitFor(() => rule.held, "held validation probe");
        const suspendResult = await fixture.control.suspend();
        const pausedState = fixture.control.state;
        const requestsAtSuspend = state.requests.length;
        rule.release();
        const adopted = await pending;
        const afterRequests = state.requests.length - requestsAtSuspend;
        const during = await command("info");
        const status = document.querySelector("#status").textContent;
        setMode("candidate");
        const retried = await fixture.control.adopt();
        const after = await command("info");
        finish({ case: caseName, before: start.info, suspendResult, pausedState,
          adopted, afterRequests, during, status, retried, after, control: fixture.control.state,
          moduleDuring: state.moduleRequests.length,
          iframeCount: document.querySelectorAll("main iframe").length,
          bootMessages: state.messages.filter(m => m.event === "boot").length });
        return;
      }
      if (caseName === "conceal-during-adopt" || caseName === "dispose-during-adopt") {
        const start = await setup(`${caseName}-draft`);
        await seedSibling();
        const beforeRows = (await rows()).map(r => r.state?.text).sort();
        setMode("suspended");
        await fixture.control.suspend();
        state.revision = revisionB;
        const rule = fixture.holdNext("/api/v1/views/module/recovery", 2, "candidate");
        setMode("candidate");
        const pending = fixture.control.adopt();
        await waitFor(() => rule.held, "held validation probe before terminal control");
        let terminalPromise;
        if (caseName === "conceal-during-adopt") {
          terminalPromise = fixture.control.conceal();
          await waitFor(() => fixture.control.state.concealed, "cross-control conceal");
        } else {
          terminalPromise = Promise.resolve(fixture.control.dispose());
        }
        const requestsAtTerminal = state.requests.length;
        const terminalState = fixture.control.state;
        rule.release();
        const adopted = await pending;
        const terminal = await terminalPromise;
        await sleep(80);
        const requestsAfter = state.requests.length - requestsAtTerminal;
        const finalRows = (await rows()).map(r => r.state?.text).sort();
        finish({ case: caseName, before: start.info, beforeRows, adopted, terminal, terminalState,
          requestsAfter, finalRows, control: fixture.control.state,
          iframeCount: document.querySelectorAll("main iframe").length,
          moduleDuring: state.moduleRequests.length,
          bootMessages: state.messages.filter(m => m.event === "boot").length });
        return;
      }
      if (caseName === "cross-purge") {
        const channel = new BroadcastChannel("scoped-host-cross-purge");
        const inbox = [];
        const waiters = [];
        channel.addEventListener("message", event => {
          const data = event.data;
          if (!data) return;
          const index = waiters.findIndex(waiter => waiter.from === data.from && waiter.type === data.type);
          if (index >= 0) waiters.splice(index, 1)[0].resolve(data);
          else inbox.push(data);
        });
        const send = (type, values = {}) => channel.postMessage({ from: windowId, type, ...values });
        const waitMessage = (from, type) => {
          const index = inbox.findIndex(data => data.from === from && data.type === type);
          if (index >= 0) return Promise.resolve(inbox.splice(index, 1)[0]);
          return new Promise(resolve => waiters.push({ from, type, resolve }));
        };
        try {
          const start = await setup(`cross-${windowId}`);
          if (windowId === "b") {
            send("b-ready");
            await waitMessage("a", "adopt-held");
            const conceal = await fixture.control.conceal();
            const rowsAfter = (await rows()).map(r => r.state?.text).sort();
            send("b-conceal-done", { conceal });
            await sleep(100);
            finish({ case: caseName, id: windowId, before: start.info, conceal, rowsAfter,
              control: fixture.control.state,
              iframeCount: document.querySelectorAll("main iframe").length });
            return;
          }
          await seedSibling();
          await waitMessage("b", "b-ready");
          setMode("suspended");
          await fixture.control.suspend();
          state.revision = revisionB;
          const rule = fixture.holdNext("/api/v1/views/recovery", 2, "candidate");
          setMode("candidate");
          const pending = fixture.control.adopt();
          await waitFor(() => rule.held, "held cross-window adoption probe");
          send("adopt-held");
          await waitFor(() => fixture.control.state.concealed, "cross-window purge broadcast conceal", 15000);
          const requestsAtTerminal = state.requests.length;
          const terminalState = fixture.control.state;
          rule.release();
          const adopted = await pending;
          await sleep(120);
          const requestsAfter = state.requests.length - requestsAtTerminal;
          const rowsAfter = (await rows()).map(r => r.state?.text).sort();
          finish({ case: caseName, id: windowId, before: start.info, adopted, terminalState,
            requestsAfter, rowsAfter, control: fixture.control.state,
            iframeCount: document.querySelectorAll("main iframe").length,
            moduleDuring: state.moduleRequests.length,
            bootMessages: state.messages.filter(m => m.event === "boot").length });
        } finally {
          channel.close();
        }
        return;
      }
      if (caseName === "expired" || caseName === "denied") {
        const start = await setup(`${caseName}-draft`);
        const beforeRows = await rows();
        setMode("suspended");
        await fixture.control.suspend();
        state.revision = revisionB;
        state.deny = caseName === "expired" ? "expired" : "policy";
        setMode("candidate-denied");
        const first = await fixture.control.adopt();
        const duringFail = await command("info");
        const statusAfterFail = document.querySelector("#status").textContent;
        const failedRows = await rows();
        const failedStatus = await scopeStatus(scopeA);
        const stillVisible = document.querySelectorAll("main iframe").length;
        state.deny = null;
        setMode("candidate-retry");
        const second = await fixture.control.adopt();
        const after = await command("info");
        finish({ case: caseName, before: start.info, first, duringFail, statusAfterFail,
          stillVisible, failedTexts: failedRows.map(r => r.state?.text).sort(), failedStatus,
          second, after, control: fixture.control.state,
          iframeCount: document.querySelectorAll("main iframe").length,
          bootMessages: state.messages.filter(m => m.event === "boot").length,
          asideHidden: document.querySelector("aside").hidden });
        return;
      }
      if (caseName === "transient-probes") {
        const start = await setup("transient-draft");
        const targets = [
          { path: "/__orqella/session", remaining: 1, label: "session-direct" },
          { path: "/api/v1/info", remaining: 1, label: "info-direct" },
          { path: "/api/v1/nodes/local/modules", remaining: 1, label: "modules-direct" },
          { path: "/api/v1/views/recovery", remaining: 1, label: "page-recovery-direct" },
          { path: "/api/v1/views/module/recovery", remaining: 1, label: "module-recovery-direct" },
          { path: "/__orqella/session", remaining: 2, label: "session-stability" },
          { path: "/api/v1/views/recovery", remaining: 2, label: "page-recovery-validate" },
          { path: "/api/v1/views/module/recovery", remaining: 2, label: "module-recovery-validate" },
        ];
        const results = [];
        let revision = revisionA;
        for (const [index, target] of targets.entries()) {
          if (index === 0) {
            setMode("suspended");
            await fixture.control.suspend();
            revision = revisionB;
            state.revision = revision;
          } else {
            setMode("suspended");
            await fixture.control.suspend();
          }
          const moduleStart = state.moduleRequests.length;
          fixture.failNext(target.path, target.remaining);
          setMode("candidate");
          const failed = await fixture.control.adopt();
          const failedInfo = await command("info");
          const failedStatus = document.querySelector("#status").textContent;
          const failedControl = fixture.control.state;
          const failedRows = (await rows()).filter(r => r.state?.text === "transient-draft").length;
          const failedIframe = document.querySelectorAll("main iframe").length;
          setMode("candidate");
          const retried = await fixture.control.adopt();
          const retriedInfo = await command("info");
          results.push({ target: target.label, failed, failedStatus, failedControl, failedRows,
            failedMarker: failedInfo.marker, failedDraft: failedInfo.draft, failedIframe,
            retried, retriedMarker: retriedInfo.marker, retriedDraft: retriedInfo.draft,
            retriedControl: fixture.control.state, moduleDuring: state.moduleRequests.length - moduleStart });
        }
        const finalInfo = await command("info");
        finish({ case: caseName, before: start.info, results, finalInfo, control: fixture.control.state,
          iframeCount: document.querySelectorAll("main iframe").length,
          bootMessages: state.messages.filter(m => m.event === "boot").length,
          restoredMessages: state.messages.filter(m => m.event === "restored").length });
        return;
      }
      if (caseName === "conceal-retry") {
        const start = await setup("retry-conceal-draft");
        await seedSibling();
        const before = await rows();
        let failureArmed = true;
        const originalPut = IDBObjectStore.prototype.put;
        IDBObjectStore.prototype.put = function (value, ...args) {
          if (failureArmed && value?.state === "cleared" && value?.scope?.approval === scopeA.approval) {
            failureArmed = false;
            throw new Error("Injected checkpoint purge failure");
          }
          return originalPut.call(this, value, ...args);
        };
        let first, second;
        try {
          first = await fixture.control.conceal();
          const pendingStatus = await scopeStatus(scopeA);
          const pendingRows = await rows();
          const pendingDom = document.querySelectorAll("main iframe").length;
          const pendingControl = fixture.control.state;
          second = await fixture.control.conceal();
          const finalStatus = await scopeStatus(scopeA);
          const finalRows = await rows();
          finish({ case: caseName, before: start.info, first, pendingStatus, pendingDom,
            pendingTexts: pendingRows.map(r => r.state?.text).sort(), pendingControl,
            second, finalStatus, finalTexts: finalRows.map(r => r.state?.text).sort(),
            finalRoots: finalRows.map(r => r.root).sort(),
            iframeCount: document.querySelectorAll("main iframe").length,
            control: fixture.control.state, statusText: document.querySelector("#status").textContent });
        } finally {
          IDBObjectStore.prototype.put = originalPut;
        }
        return;
      }
      if (caseName === "forget" || caseName === "revoke") {
        const start = await setup(caseName === "forget" ? "forget-draft" : "revoke-draft");
        await seedSibling();
        const before = await rows();
        setMode(caseName === "forget" ? "forget" : "trusted-revocation");
        const result = await fixture.control.conceal();
        await sleep(100);
        const after = await rows();
        const status = await scopeStatus(scopeA);
        finish({ case: caseName, before: start.info, result, control: fixture.control.state,
          statusText: document.querySelector("#status").textContent,
          iframeCount: document.querySelectorAll("main iframe").length,
          mainChildren: document.querySelector("main").children.length,
          beforeTexts: before.map(r => r.state?.text).sort(),
          afterTexts: after.map(r => r.state?.text).sort(),
          afterRoots: after.map(r => r.root).sort(), scopeStatus: status,
          siblingStatus: await scopeStatus(scopeB) });
        return;
      }
      if (caseName === "restart-seed") {
        const start = await setup("persist-me");
        finish({ case: caseName, info: start.info, rows: (await rows()).map(r => ({ root: r.root, text: r.state?.text })) });
        return;
      }
      if (caseName === "restart") {
        const reloaded = sessionStorage.getItem("probeRestartReloaded") === "1";
        if (!reloaded) {
          const start = await setup("temporary-before-restore");
          sessionStorage.setItem("probeRestartReloaded", "1");
          document.querySelector("#savedDrafts").click();
          await waitFor(() => document.querySelector("dialog[open]"), "saved drafts dialog");
          const dialog = document.querySelector("dialog[open]");
          const restore = [...dialog.querySelectorAll("button")]
            .find(button => button.textContent !== "Close" && button.textContent.includes("sample"));
          if (!restore) throw new Error("Saved draft restore button is missing");
          restore.click();
          await sleep(10000);
          return;
        }
        await waitFor(() => fixture.control && fixture.ready, "restored host and module");
        await waitFor(async () => (await command("info")).draft === "persist-me", "persisted draft restore");
        const info = await command("info");
        sessionStorage.removeItem("probeRestartReloaded");
        finish({ case: caseName, reloaded, info, iframeCount: document.querySelectorAll("main iframe").length,
          messages: state.messages.filter(m => ["boot", "restored", "ready"].includes(m.event)) });
        return;
      }
      if (caseName === "duplicate") {
        const text = `draft-${windowId}`;
        const start = await setup(text);
        let seen = [];
        await waitFor(async () => {
          seen = (await rows()).filter(row => row.state?.text === "draft-a" || row.state?.text === "draft-b");
          return seen.length >= 2 && new Set(seen.map(row => row.root)).size === 2;
        }, "two independent duplicate checkpoints", 25000);
        finish({ case: caseName, id: windowId, marker: start.info.marker, text,
          rows: seen.map(row => ({ root: row.root, text: row.state?.text })).sort((a, b) => a.text.localeCompare(b.text)),
          roots: [...new Set(seen.map(row => row.root))].length,
          iframeCount: document.querySelectorAll("main iframe").length });
        return;
      }
      throw new Error(`Unknown case ${caseName}`);
    } catch (error) {
      finish({ case: caseName, id: windowId, fatal: String(error?.stack || error),
        debug: { control: !!fixture.control, ready: !!fixture.ready, messages: state.messages,
          errors: state.errors, status: document.querySelector("#status")?.textContent,
          iframe: !!document.querySelector("main iframe"), src: document.querySelector("main iframe")?.src || null } });
    }
  }
  if (document.readyState === "loading") window.addEventListener("DOMContentLoaded", () => void run(), { once: true });
  else void run();
})();
