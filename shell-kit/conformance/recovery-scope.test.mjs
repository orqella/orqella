import assert from "node:assert/strict";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

async function fixture(t) {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const context = await browser.newContext();
  await context.route("http://localhost/**", route => {
    const path = new URL(route.request().url()).pathname;
    const files = {
      "/recovery.js": "../../surface-host/recovery.js",
      "/recovery-store.js": "../recovery-store.js",
      "/surfaces.js": "../surfaces.js",
      "/kit.js": "../kit.js",
      "/origins.js": "../origins.js",
      "/broker.js": "../broker.js",
      "/recording.js": "../recording.js",
    };
    if (Object.hasOwn(files, path)) {
      return route.fulfill({ path: fileURLToPath(new URL(files[path], import.meta.url)), contentType: "text/javascript" });
    }
    return route.fulfill({ body: "<!doctype html><title>Surface recovery fixture</title>", contentType: "text/html" });
  });
  return context;
}

const scope = (suffix = "A", kind = "module", id = "sample") => ({
  version: 1,
  installation: "11111111-1111-4111-8111-111111111111",
  approval: `22222222-2222-4222-8222-22222222222${suffix === "A" ? "1" : "2"}`,
  generation: `33333333-3333-4333-8333-33333333333${suffix === "A" ? "1" : "2"}`,
  device: "44444444-4444-4444-8444-444444444444",
  destination: { kind, id },
});

async function start(page, options) {
  return page.evaluate(async options => {
    const { createRecovery } = await import("/recovery.js");
    const { openRecoveryStore } = await import("/recovery-store.js");
    const owner = "a".repeat(64), binding = "b".repeat(64);
    const module = { id: "sample", enabled: true, version: "1.0.0", instance_id: "install-1",
      grant_ids: {}, permission_revision: "perm-1", recovery_id: "rec-1", remote_node: "local",
      has_page: true, instances: { navigation: 1 } };
    const calls = [], notifications = [];
    const hub = {
      state: { phase: "authorized" },
      request: async (path, init) => {
        calls.push(path);
        if (path === "/api/v1/views/recovery") {
          if (options.pageScope === "malformed") return { owner, purgeScope: { ...options.scope, extra: true } };
          return { owner, ...(options.pageScope === "absent" ? {} : { purgeScope: options.scope }) };
        }
        if (path === "/api/v1/views/module/recovery") {
          const node = init?.body?.target?.node;
          const targetBinding = node === "studio" ? "binding-studio" : binding;
          if (options.moduleScope === "malformed") return { owner, binding: targetBinding, purgeScope: { ...options.scope, extra: true } };
          return { owner, binding: targetBinding, ...(options.moduleScope === "absent" ? {} : { purgeScope: options.scope }) };
        }
        throw new Error("Unexpected fixture request");
      },
      nodes: async () => [
        { id: "local", name: "Local", online: true },
        { id: "studio", name: "Studio", online: true },
      ],
      target: id => ({ modules: async () => [{ ...module, ...(id === "studio" ? { remote_node: "studio" } : {}) }] }),
    };
    const recovery = createRecovery({ hub, destination: {
      version: 1, hub: "desk", kind: "module", node: "local", machine: "desk", module: "sample",
    }, notify: value => notifications.push(value), requirePurgeScope: options.requirePurgeScope === true });
    const frame = document.createElement("iframe");
    frame.setAttribute("sandbox", "allow-same-origin");
    frame.src = "/m/sample/#__orqella_frame=nonce";
    document.body.append(frame);
    await new Promise(resolve => {
      if (frame.contentDocument?.readyState === "complete") resolve();
      else frame.onload = resolve;
    });
    const record = recovery.document({ node: { id: "local", name: "Local" }, module,
      surface: "page", recoverySlot: "page" });
    record.bind({ frame });
    const channel = new MessageChannel(), replies = [];
    channel.port1.onmessage = event => replies.push(event.data);
    window.dispatchEvent(new MessageEvent("message", {
      data: { type: "orqella:view-state", schema: "fixture.draft", version: 1, nonce: "nonce" },
      origin: "http://localhost", source: frame.contentWindow, ports: [channel.port2],
    }));
    window.fixture = { recovery, record, hub, channel, replies, calls, notifications, store: openRecoveryStore(),
      owner, binding, module, destination: JSON.stringify({ version: 1, hub: "desk", kind: "module",
        node: "local", machine: "desk", module: "sample" }) };
  }, options);
}

async function reply(page, value) {
  await page.waitForFunction(value => window.fixture.replies.some(reply => reply.type === value), value);
  return page.evaluate(value => window.fixture.replies.find(reply => reply.type === value), value);
}

test("Surface Host propagates returned scope, fences stale writers and blocks pending expose while unrelated approval survives", { timeout: 60000 }, async t => {
  const context = await fixture(t);
  const a = scope("A", "module", "sample"), b = scope("B", "board", "ops");
  const one = await context.newPage();
  await one.goto("http://localhost/");
  await start(one, { scope: a, pageScope: "present", moduleScope: "present" });
  const firstRestore = await reply(one, "restore");
  assert.equal(firstRestore.state, null);
  const saved = await one.evaluate(async ({ a, b }) => {
    const { channel, replies, store, owner, binding, destination } = window.fixture;
    channel.port1.postMessage({ type: "restored", ok: true });
    const other = { id: "other-approval", root: "other-root", slot: "other-slot", destination,
      machine: "desk", module: "sample", owner, binding, purgeScope: b, schema: "other.test",
      version: 1, state: { text: "Other approval" }, dirty: true, updated: 1 };
    await store.put(other, undefined, await store.epoch(owner, binding, b));
    channel.port1.postMessage({ type: "save", id: 1, state: { text: "Surface scoped draft" }, dirty: true });
    await new Promise(resolve => {
      const check = () => {
        if (replies.some(reply => reply.id === 1)) resolve();
        else setTimeout(check, 10);
      };
      check();
    });
    const rows = await store.list();
    const row = rows.find(value => value.purgeScope?.approval === a.approval);
    return { reply: replies.find(reply => reply.id === 1), rows: rows.length,
      scope: row?.purgeScope, text: row?.state.text, ids: rows.map(value => value.id).sort() };
  }, { a, b });
  assert.deepEqual(saved.reply, { id: 1, ok: true });
  assert.equal(saved.rows, 2);
  assert.deepEqual(saved.scope, a);
  assert.equal(saved.text, "Surface scoped draft");

  const pending = await one.evaluate(async a => {
    const { store, recovery, channel, replies } = window.fixture;
    await store.beginPurge(a);
    const status = await store.purgeStatus(a);
    const savedError = await recovery.saved().then(() => "", error => error.message);
    channel.port1.postMessage({ type: "save", id: 2, state: { text: "Stale pending writer" }, dirty: true });
    await new Promise(resolve => {
      const check = () => {
        if (replies.some(reply => reply.id === 2)) resolve();
        else setTimeout(check, 10);
      };
      check();
    });
    return { status, savedError, reply: replies.find(reply => reply.id === 2),
      rows: (await store.list()).map(value => value.state.text).sort() };
  }, a);
  assert.equal(pending.status, "pending");
  assert.match(pending.savedError, /cleared|access ended/);
  assert.match(pending.reply.error, /cleared|access ended/);
  assert.deepEqual(pending.rows, ["Other approval", "Surface scoped draft"]);

  // A new document cannot import or expose a row while the scope fence is pending.
  const two = await context.newPage();
  await two.goto("http://localhost/");
  await start(two, { scope: a, pageScope: "present", moduleScope: "present" });
  await two.waitForFunction(() => window.fixture.replies.some(reply => reply.type === "error"));
  const blockedRestore = await two.evaluate(() => window.fixture.replies);
  assert.equal(blockedRestore.some(reply => reply.type === "restore"), false);
  assert.match(blockedRestore.find(reply => reply.type === "error").error, /cleared|access ended/);
  const stillPresent = await two.evaluate(async () => window.fixture.store.list());
  assert.equal(stillPresent.length, 2);

  const cleared = await two.evaluate(async a => {
    const result = await window.fixture.store.purgeScope(a);
    const rows = await window.fixture.store.list();
    return { result, rows: rows.map(value => ({ id: value.id, scope: value.purgeScope, text: value.state.text })) };
  }, a);
  assert.equal(cleared.result.state, "cleared");
  assert.equal(cleared.rows.length, 1);
  assert.deepEqual(cleared.rows[0].scope, b);
  assert.equal(cleared.rows[0].text, "Other approval");

  // The original document missed BroadcastChannel; transactional put still rejects it.
  const stale = await one.evaluate(async () => {
    const { channel, replies, store } = window.fixture;
    channel.port1.postMessage({ type: "save", id: 3, state: { text: "Missed broadcast stale" }, dirty: true });
    await new Promise(resolve => {
      const check = () => {
        if (replies.some(reply => reply.id === 3)) resolve();
        else setTimeout(check, 10);
      };
      check();
    });
    return { reply: replies.find(reply => reply.id === 3), rows: (await store.list()).length };
  });
  assert.match(stale.reply.error, /cleared|access ended/);
  assert.equal(stale.rows, 1);
});

test("Surface Host fails closed without exposing rows on malformed or missing remembered scope", { timeout: 60000 }, async t => {
  const context = await fixture(t);
  const a = scope("A", "module", "sample");
  const seed = await context.newPage();
  await seed.goto("http://localhost/");
  await start(seed, { scope: a, pageScope: "present", moduleScope: "present" });
  await reply(seed, "restore");
  await seed.evaluate(async () => {
    const { channel, replies } = window.fixture;
    channel.port1.postMessage({ type: "restored", ok: true });
    channel.port1.postMessage({ type: "save", id: 1, state: { text: "Retain me" }, dirty: true });
    await new Promise(resolve => {
      const check = () => {
        if (replies.some(reply => reply.id === 1)) resolve();
        else setTimeout(check, 10);
      };
      check();
    });
  });
  for (const options of [
    { scope: a, pageScope: "malformed", moduleScope: "present" },
    { scope: a, pageScope: "present", moduleScope: "malformed" },
    { scope: a, pageScope: "present", moduleScope: "absent" },
    { scope: a, pageScope: "absent", moduleScope: "present", requirePurgeScope: true },
  ]) {
    const page = await context.newPage();
    await page.goto("http://localhost/");
    await start(page, options);
    await page.waitForFunction(() => window.fixture.replies.some(reply => reply.type === "error"));
    const replies = await page.evaluate(async () => ({
      replies: window.fixture.replies,
      rows: (await window.fixture.store.list()).map(value => value.state.text),
    }));
    assert.equal(replies.replies.some(reply => reply.type === "restore"), false);
    assert.match(replies.replies.find(reply => reply.type === "error").error, /purge scope/i);
    assert.deepEqual(replies.rows, ["Retain me"]);
    await page.close();
  }
  const home = await context.newPage();
  await home.goto("http://localhost/");
  await start(home, { scope: a, pageScope: "absent", moduleScope: "absent" });
  const homeRestore = await reply(home, "restore");
  assert.equal(homeRestore.state, null);
  const homeRows = await home.evaluate(async () => (await window.fixture.store.list()).map(row => row.state.text));
  assert.deepEqual(homeRows, ["Retain me"]);
  await home.close();
});

test("Surface Host transient unavailable preserves draft while terminal withdrawal fences exact scope", { timeout: 60000 }, async t => {
  const context = await fixture(t), a = scope("A", "module", "sample");
  const one = await context.newPage();
  await one.goto("http://localhost/");
  await start(one, { scope: a, pageScope: "present", moduleScope: "present" });
  await reply(one, "restore");
  const transient = await one.evaluate(async () => {
    const { channel, replies, record, store } = window.fixture;
    channel.port1.postMessage({ type: "restored", ok: true });
    channel.port1.postMessage({ type: "save", id: 1, state: { text: "Keep through transient" }, dirty: true });
    await new Promise(resolve => {
      const check = () => {
        if (replies.some(reply => reply.id === 1)) resolve();
        else setTimeout(check, 10);
      };
      check();
    });
    record.event({ type: "unavailable" });
    return { ok: replies.find(reply => reply.id === 1).ok,
      rows: (await store.list()).map(row => row.state.text), status: await store.purgeStatus(window.fixture.record.purgeScope) };
  });
  assert.equal(transient.ok, true);
  assert.deepEqual(transient.rows, ["Keep through transient"]);
  assert.equal(transient.status, "none");

  const two = await context.newPage();
  await two.goto("http://localhost/");
  await start(two, { scope: a, pageScope: "present", moduleScope: "present" });
  await reply(two, "restore");
  const terminal = await two.evaluate(async () => {
    const { record, store } = window.fixture;
    record.purgeScope = window.fixture.record.purgeScope ?? (await store.list())[0].purgeScope;
    record.owner = "a".repeat(64);
    record.binding = "b".repeat(64);
    record.event({ type: "unavailable", withdrawal: "removed" });
    for (let attempt = 0; attempt < 100; attempt++) {
      if (await store.purgeStatus(record.purgeScope) === "cleared") break;
      await new Promise(resolve => setTimeout(resolve, 20));
    }
    return { status: await store.purgeStatus(record.purgeScope), rows: (await store.list()).length };
  });
  assert.equal(terminal.status, "cleared");
  assert.equal(terminal.rows, 0);
});

test("Surface Host saved and members recheck origin epoch after pending reads and network verification", { timeout: 60000 }, async t => {
  const context = await fixture(t), a = scope("A", "module", "sample");
  const owner = "a".repeat(64), destination = JSON.stringify({ version: 1, hub: "desk", kind: "module",
    node: "local", machine: "desk", module: "sample" });
  const savedPage = await context.newPage();
  await savedPage.goto("http://localhost/");
  await start(savedPage, { scope: a, pageScope: "present", moduleScope: "present" });
  await reply(savedPage, "restore");
  const savedResult = await savedPage.evaluate(async ({ a, owner, destination }) => {
    const { recovery, store } = window.fixture;
    const row = { id: "saved-root:slot", root: "saved-root", slot: "saved-slot", destination,
      machine: "desk", module: "sample", owner, binding: "b".repeat(64), purgeScope: a,
      schema: "fixture.test", version: 1, state: { text: "Saved metadata" }, dirty: true, updated: 1 };
    await store.put(row, undefined, await store.epoch(owner, "b".repeat(64), a));
    const originalTransaction = IDBDatabase.prototype.transaction;
    let release, started, intercept = true, reads = 0;
    const gate = new Promise(resolve => { release = resolve; });
    const reading = new Promise(resolve => { started = resolve; });
    IDBDatabase.prototype.transaction = function(stores, mode, ...rest) {
      const tx = originalTransaction.call(this, stores, mode, ...rest);
      if (mode === "readonly") reads++;
      if (intercept && mode === "readonly" && reads === 4) {
        let handler;
        Object.defineProperty(tx, "oncomplete", {
          configurable: true,
          get() { return handler; },
          set(fn) {
            handler = fn;
            tx.addEventListener("complete", event => {
              started();
              gate.then(() => fn.call(tx, event));
            }, { once: true });
          },
        });
      }
      return tx;
    };
    const pending = recovery.saved();
    await reading;
    const token = (await store.beginOriginPurge()).token;
    release();
    const error = await pending.then(() => "", error => error.message);
    intercept = false;
    IDBDatabase.prototype.transaction = originalTransaction;
    await store.purgeOrigin(token);
    return { error, rowsAfter: (await store.list()).length };
  }, { a, owner, destination });
  assert.match(savedResult.error, /cleared|access ended/);
  assert.equal(savedResult.rowsAfter, 0);
  await savedPage.close();

  const memberPage = await context.newPage();
  await memberPage.goto("http://localhost/");
  await memberPage.evaluate(async ({ a, owner, destination }) => {
    const { openRecoveryStore } = await import("/recovery-store.js");
    const store = openRecoveryStore();
    const root = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    const row = { id: `${root}:slot`, root, slot: JSON.stringify(["studio", "sample", "page"]),
      destination, machine: "studio", module: "sample", owner, binding: "binding-studio", purgeScope: a,
      schema: "fixture.test", version: 1, state: { text: "Member saved" }, dirty: true, updated: 1 };
    await store.put(row, undefined, await store.epoch(owner, "binding-studio", a));
    await store.close();
    history.replaceState({ ...history.state, orqellaRecoverySources: [root] }, "");
  }, { a, owner, destination });
  await start(memberPage, { scope: a, pageScope: "present", moduleScope: "present" });
  await reply(memberPage, "restore");
  const memberResult = await memberPage.evaluate(async () => {
    const fixture = window.fixture;
    const originalRequest = fixture.hub.request;
    let release, started;
    const gate = new Promise(resolve => { release = resolve; });
    const requested = new Promise(resolve => { started = resolve; });
    fixture.hub.request = async (path, init) => {
      const result = await originalRequest(path, init);
      if (path === "/api/v1/views/module/recovery" && init?.body?.target?.node === "studio") {
        started();
        await gate;
      }
      return result;
    };
    const pending = fixture.recovery.members("sample", "local", new AbortController().signal, "page");
    await requested;
    const token = (await fixture.store.beginOriginPurge()).token;
    release();
    const outcome = await pending.then(value => ({ ok: true, value }), error => ({ ok: false, error: error.message }));
    fixture.hub.request = originalRequest;
    await fixture.store.purgeOrigin(token);
    return { outcome, rowsAfter: (await fixture.store.list()).length };
  });
  assert.equal(memberResult.outcome.ok, false);
  assert.match(memberResult.outcome.error, /cleared|access ended/);
  assert.equal(memberResult.rowsAfter, 0);
  await memberPage.close();
});

test("fresh Surface Host consumer rejects pending origin purge then resumes new drafts after same-token completion", { timeout: 60000 }, async t => {
  const context = await fixture(t), a = scope("A", "module", "sample");
  const one = await context.newPage();
  await one.goto("http://localhost/");
  await start(one, { scope: a, pageScope: "present", moduleScope: "present" });
  await reply(one, "restore");
  const started = await one.evaluate(async a => {
    const { channel, replies, store, owner, binding } = window.fixture;
    channel.port1.postMessage({ type: "restored", ok: true });
    channel.port1.postMessage({ type: "save", id: 1, state: { text: "Old surface draft" }, dirty: true });
    await new Promise(resolve => {
      const check = () => {
        if (replies.some(reply => reply.id === 1)) resolve();
        else setTimeout(check, 10);
      };
      check();
    });
    const oldToken = await store.epoch(owner, binding, a);
    const origin = await store.beginOriginPurge();
    return { oldToken, token: origin.token };
  }, a);
  await one.close();

  const pending = await context.newPage();
  await pending.goto("http://localhost/");
  await start(pending, { scope: a, pageScope: "present", moduleScope: "present" });
  await pending.waitForFunction(() => window.fixture.replies.some(reply => reply.type === "error"));
  const blocked = await pending.evaluate(async ({ a, token }) => {
    const { replies, store } = window.fixture;
    const rowsPending = (await store.list()).map(row => row.state.text);
    const cleared = await store.purgeOrigin(token);
    return { replies, rowsPending, cleared };
  }, { a, token: started.token });
  assert.equal(blocked.replies.some(reply => reply.type === "restore"), false);
  assert.match(blocked.replies.find(reply => reply.type === "error").error, /cleared/);
  assert.deepEqual(blocked.rowsPending, ["Old surface draft"]);
  assert.equal(blocked.cleared.state, "cleared");
  await pending.close();

  const fresh = await context.newPage();
  await fresh.goto("http://localhost/");
  await start(fresh, { scope: a, pageScope: "present", moduleScope: "present" });
  const restored = await reply(fresh, "restore");
  assert.equal(restored.state, null);
  const resumed = await fresh.evaluate(async ({ a, oldToken }) => {
    const { channel, replies, store, owner, binding } = window.fixture;
    channel.port1.postMessage({ type: "restored", ok: true });
    channel.port1.postMessage({ type: "save", id: 1, state: { text: "New surface draft" }, dirty: true });
    await new Promise(resolve => {
      const check = () => {
        if (replies.some(reply => reply.id === 1)) resolve();
        else setTimeout(check, 10);
      };
      check();
    });
    let oldTokenError = "";
    try {
      await store.put({ id: "old-token-row", root: "old-root", slot: "old-slot",
        destination: window.fixture.destination, machine: "desk", module: "sample",
        owner, binding, purgeScope: a, schema: "fixture.test", version: 1,
        state: { text: "Old token" }, dirty: true, updated: 1 }, undefined, oldToken);
    } catch (error) { oldTokenError = error.message; }
    const rows = (await store.list()).map(row => row.state.text);
    await store.close();
    return { reply: replies.find(reply => reply.id === 1), oldTokenError, rows };
  }, { a, oldToken: started.oldToken });
  assert.deepEqual(resumed.reply, { id: 1, ok: true });
  assert.match(resumed.oldTokenError, /cleared/);
  assert.deepEqual(resumed.rows, ["New surface draft"]);
  await fresh.close();
});
