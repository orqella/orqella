import assert from "node:assert/strict";
import { test } from "node:test";
import { createSession } from "../kit.js";

const REV_A = "a".repeat(64);
const REV_B = "b".repeat(64);
const REV_C = "c".repeat(64);
const OWNER = "d".repeat(64);
const BINDING = "e".repeat(64);

const scope = suffix => ({
  version: 1,
  installation: "11111111-1111-4111-8111-111111111111",
  approval: `22222222-2222-4222-8222-22222222222${suffix}`,
  generation: `33333333-3333-4333-8333-33333333333${suffix}`,
  device: "44444444-4444-4444-8444-444444444444",
  destination: { kind: "module", id: "sample" },
});

const moduleFor = tag => ({
  id: "sample",
  remote_node: "local",
  enabled: true,
  version: "1.0.0",
  instance_id: "install-1",
  access_revision: tag,
  permission_revision: `permission-${tag}`,
  config_revision: `config-${tag}`,
  ws_token: `ws-${tag}`,
  granted_permissions: [],
  grant_ids: {},
});

function createHost() {
  const location = { hash: "", pathname: "/", search: "", origin: "https://connection.test" };
  return { location, history: { replaceState() {} } };
}

function createServer({ revision = REV_A, module = moduleFor("1"), approvalScope = scope("1"), name = "server" } = {}) {
  const state = {
    revision,
    module,
    scope: approvalScope,
    privileged: true,
    dashboard: true,
    reconnectRequired: false,
    writes: 0,
    offline: false,
  };
  const calls = [];
  let inventoryResolve;
  const inventorySeen = new Promise(resolve => { inventoryResolve = resolve; });
  const transport = async (path, init = {}) => {
    if (state.offline) throw new Error(`${name} offline`);
    const method = init.method ?? "GET";
    const headers = init.headers ?? {};
    calls.push({ path, method, revision: headers["X-Orqella-Session-Revision"], body: init.body });
    if (path === "/__orqella/session") {
      return Response.json({
        privileged: state.privileged,
        dashboard: state.dashboard,
        reconnect_required: state.reconnectRequired,
        session_revision: state.revision,
      });
    }
    if (path.startsWith("/api/v1/")) {
      if (headers["X-Orqella"] !== "1" || headers["X-Orqella-Session-Revision"] !== state.revision) {
        return new Response("Denied", { status: 401 });
      }
    }
    if (path === "/api/v1/info") {
      return Response.json({
        api: { current: "1.1" },
        sdk_protocol: 1,
        broker_protocol: 1,
        platform: { local: { api: "1.1", sdk: 1, broker: 1, features: ["modules.permissions.watch"] } },
      });
    }
    if (path === "/api/v1/nodes/local/modules") {
      inventoryResolve?.();
      return Response.json([state.module]);
    }
    if (path.startsWith("/api/v1/nodes/local/module-access?")) {
      return Response.json({ revision: "force-inventory" });
    }
    if (path === "/api/v1/views/recovery") {
      return Response.json({ owner: OWNER, purgeScope: state.scope });
    }
    if (path === "/api/v1/views/module/recovery") {
      if (method !== "POST") return new Response("Method not allowed", { status: 405 });
      return Response.json({ owner: OWNER, binding: BINDING, purgeScope: state.scope });
    }
    if (path === "/api/v1/example") {
      if (method === "POST") state.writes++;
      return Response.json({ ok: true });
    }
    return Response.json({ error: `unexpected ${method} ${path}` }, { status: 404 });
  };
  return { name, state, calls, inventorySeen, transport };
}

async function createScoped({ approvalScope = scope("1"), oldRevision = REV_A } = {}) {
  const old = createServer({ revision: oldRevision, approvalScope, name: "old" });
  const fresh = createServer({ revision: REV_B, approvalScope, name: "fresh" });
  let active = old;
  const hub = createSession({
    host: createHost(),
    scopedApproval: true,
    transport: (path, init) => active.transport(path, init),
  });
  assert.equal((await hub.connect()).phase, "authorized");
  hub.establishScopedApproval({ scope: approvalScope });
  return {
    hub, old, fresh, approvalScope,
    use(server) { active = server; },
  };
}

async function readyForAdoption(options = {}) {
  const setup = await createScoped(options);
  setup.hub.suspend();
  setup.use(setup.fresh);
  return setup;
}

function adoptInput(hub, approvalScope, revision, validate) {
  return {
    expectedRevision: REV_A,
    revision,
    pauseGeneration: hub.pauseGeneration,
    approvalScope,
    validate,
  };
}

test("scoped CAS adopts a freshly verified revision without replacing the session, watches or unsent work", async t => {
  const approvalScope = scope("1");
  const old = createServer({ revision: REV_A, approvalScope, name: "old" });
  const fresh = createServer({ revision: REV_B, approvalScope, name: "fresh" });
  let active = old;
  const host = createHost();
  const states = [];
  const hub = createSession({
    host,
    scopedApproval: true,
    onState: state => states.push(state.phase),
    transport: (path, init) => active.transport(path, init),
  });
  t.after(() => hub.close());
  assert.equal((await hub.connect()).phase, "authorized");
  hub.establishScopedApproval({ scope: approvalScope });
  assert.equal(hub.revision, REV_A);
  assert.equal(hub.pauseGeneration, 0);

  const updates = [];
  let paused = 0;
  const stop = hub.target("local").watchPermissions(moduleFor("1"),
    (current, unverified) => updates.push({ current, unverified }), () => { paused++; });
  t.after(stop);
  await old.inventorySeen;
  await new Promise(resolve => setImmediate(resolve));
  await hub.request("/api/v1/example", { method: "POST", body: { submitted: 1 } });
  assert.equal(old.state.writes, 1);

  const suspendedState = hub.suspend();
  assert.equal(suspendedState.phase, "reconnecting");
  assert.equal(paused, 1);
  assert.equal(hub.revision, REV_A);
  const generation = hub.pauseGeneration;
  assert.equal(generation, 1);
  const oldCalls = old.calls.length;
  active = fresh;
  let validated = 0;
  const result = await hub.adoptScopedRevision(adoptInput(hub, approvalScope, REV_B, async context => {
    validated++;
    assert.equal(hub.state.phase, "reconnecting");
    assert.equal(hub.revision, REV_A);
    assert.equal(context.expectedRevision, REV_A);
    assert.equal(context.revision, REV_B);
    assert.equal(context.pauseGeneration, generation);
    assert.deepEqual(context.approvalScope, approvalScope);
    assert.ok(Object.isFrozen(context));
    assert.ok(Object.isFrozen(context.approvalScope));
    assert.equal(old.calls.length, oldCalls);

    for (const blocked of [
      () => hub.request("/api/v1/example"),
      () => hub.nodes(),
      () => hub.target("local").modules(),
      () => hub.describe(),
    ]) await assert.rejects(blocked(), { code: "locked" });
    assert.equal((await hub.check()).phase, "reconnecting");
    assert.equal((await hub.connect()).phase, "reconnecting");
    assert.equal(old.calls.length, oldCalls);

    assert.equal((await context.request("/api/v1/info")).api.current, "1.1");
    assert.deepEqual((await context.request("/api/v1/views/recovery")).purgeScope, approvalScope);
    assert.equal((await context.request("/api/v1/views/module/recovery", {
      method: "POST", body: { target: { node: "local" } },
    })).owner, OWNER);
    for (const invalid of [
      () => context.request("/api/v1/nodes/local/modules/sample/rpc", { method: "POST", body: {} }),
      () => context.request("/api/v1/info", { method: "POST", body: {} }),
      () => context.request("/api/v1/info", { method: "GET", body: {} }),
      () => context.request("/__orqella/session"),
      () => context.request("/api/v1/info", { headers: {} }),
      () => context.request("/api/v1/info", { signal: {} }),
    ]) await assert.rejects(invalid(), { code: /^(options|path)$/ });
    return true;
  }));

  assert.equal(validated, 1);
  assert.equal(result.phase, "authorized");
  assert.equal(hub.state, result);
  assert.equal(hub.revision, REV_B);
  assert.equal(hub.pauseGeneration, generation);
  assert.equal(states.at(-1), "authorized");
  assert.equal(old.calls.length, oldCalls);
  assert.equal(old.state.writes, 1);
  assert.equal(fresh.state.writes, 0);
  const candidate = fresh.calls.filter(call => call.path === "/__orqella/session");
  assert.equal(candidate.length, 2);
  const apiCalls = fresh.calls.filter(call => call.path.startsWith("/api/v1/"));
  assert.ok(apiCalls.length >= 3);
  assert.ok(apiCalls.every(call => call.revision === REV_B));

  fresh.state.module = moduleFor("2");
  for (let attempt = 0; attempt < 200 && !updates.some(update => update.current?.ws_token === "ws-2"); attempt++) {
    await new Promise(resolve => setTimeout(resolve, 10));
  }
  assert.ok(updates.every(update => update.unverified === false));
  assert.ok(updates.some(update => update.current?.ws_token === "ws-2"));
  assert.equal(old.calls.length, oldCalls);
  assert.equal(old.state.writes, 1);
});

test("default and explicitly opted-in sessions still lock changed revisions on ordinary resume", async t => {
  for (const scopedApproval of [false, true]) {
    const old = createServer({ revision: REV_A });
    const hub = createSession({
      host: createHost(),
      ...(scopedApproval ? { scopedApproval: true } : {}),
      transport: old.transport,
    });
    t.after(() => hub.close());
    assert.equal((await hub.connect()).phase, "authorized");
    if (scopedApproval) hub.establishScopedApproval({ scope: scope("1") });
    assert.equal(hub.revision, REV_A);
    hub.suspend();
    old.state.revision = REV_B;
    const state = await hub.resume();
    assert.equal(state.phase, "locked");
    assert.equal(state.code, "session_changed");
    assert.equal(hub.revision, null);
    await assert.rejects(hub.request("/api/v1/example"), { code: "locked" });
    await assert.rejects(hub.adoptScopedRevision({
      expectedRevision: REV_A, revision: REV_B, pauseGeneration: hub.pauseGeneration,
      approvalScope: scope("1"), validate: () => true,
    }), { code: scopedApproval ? "locked" : "scope" });
  }
});

test("scoped approval requires explicit initial opt-in and one-time establishment before pause", async t => {
  assert.throws(() => createSession({
    host: createHost(), transport: async () => new Response("unused"), scopedApproval: { scope: scope("1") },
  }), { code: "options" });
  const plain = createServer({ revision: REV_A });
  const hub = createSession({ host: createHost(), transport: plain.transport });
  t.after(() => hub.close());
  assert.throws(() => hub.establishScopedApproval({ scope: scope("1") }), { code: "scope" });
  await hub.connect();
  assert.throws(() => hub.establishScopedApproval({ scope: scope("1") }), { code: "scope" });
  hub.suspend();
  const plainInput = adoptInput(hub, scope("1"), REV_B, () => true);
  plainInput.expectedRevision = hub.revision;
  await assert.rejects(hub.adoptScopedRevision(plainInput), { code: "scope" });

  const scoped = await createScoped({ approvalScope: scope("1") });
  t.after(() => scoped.hub.close());
  assert.throws(() => scoped.hub.establishScopedApproval({ scope: scope("1") }), { code: "scope" });
  assert.throws(() => scoped.hub.establishScopedApproval({ scope: { ...scope("1"), extra: true } }), { code: "scope" });
  assert.throws(() => scoped.hub.establishScopedApproval({ scope: scope("1"), extra: true }), { code: "options" });

  const late = createServer({ revision: REV_A });
  const lateHub = createSession({ host: createHost(), scopedApproval: true, transport: late.transport });
  t.after(() => lateHub.close());
  assert.throws(() => lateHub.establishScopedApproval({ scope: scope("1") }), { code: "locked" });
  await lateHub.connect();
  assert.throws(() => lateHub.establishScopedApproval({ scope: { ...scope("1"), extra: true } }), { code: "scope" });
  lateHub.suspend();
  assert.equal((await lateHub.resume()).phase, "authorized");
  assert.throws(() => lateHub.establishScopedApproval({ scope: scope("1") }), { code: "stale" });
});

test("failed CAS preconditions and stale candidate evidence leave the session suspended on its old revision", async t => {
  const setup = await readyForAdoption({ approvalScope: scope("1") });
  const { hub, fresh, approvalScope } = setup;
  t.after(() => hub.close());
  assert.equal(hub.state.phase, "reconnecting");
  assert.equal(hub.revision, REV_A);
  const generation = hub.pauseGeneration;

  let validated = 0;
  const never = () => { validated++; return true; };
  for (const [input, code] of [
    [{ ...adoptInput(hub, approvalScope, REV_B, never), expectedRevision: REV_B }, "stale"],
    [{ ...adoptInput(hub, approvalScope, REV_B, never), pauseGeneration: generation + 1 }, "stale"],
    [{ ...adoptInput(hub, approvalScope, REV_B, never), approvalScope: scope("2") }, "scope"],
    [{ ...adoptInput(hub, approvalScope, REV_B, never), approvalScope: { ...approvalScope, extra: true } }, "scope"],
    [{ ...adoptInput(hub, approvalScope, REV_B, never), extra: true }, "options"],
    [adoptInput(hub, approvalScope, "not-a-revision", never), "options"],
  ]) {
    await assert.rejects(hub.adoptScopedRevision(input), { code });
    assert.equal(validated, 0);
    assert.equal(hub.state.phase, "reconnecting");
    assert.equal(hub.revision, REV_A);
  }

  for (const change of [
    { revision: REV_C },
    { privileged: false },
    { dashboard: false },
    { reconnectRequired: true },
  ]) {
    const entry = Object.entries(change)[0];
    const [key, value] = entry;
    const original = fresh.state[key];
    fresh.state[key] = value;
    await assert.rejects(hub.adoptScopedRevision(adoptInput(hub, approvalScope, REV_B, never)), { code: "rejected" });
    assert.equal(validated, 0);
    assert.equal(hub.state.phase, "reconnecting");
    assert.equal(hub.revision, REV_A);
    fresh.state[key] = original;
  }
  fresh.state.revision = REV_B;

  await assert.rejects(hub.adoptScopedRevision(adoptInput(hub, approvalScope, REV_B, () => false)), { code: "rejected" });
  assert.equal(hub.state.phase, "reconnecting");
  assert.equal(hub.revision, REV_A);
  await assert.rejects(hub.request("/api/v1/example"), { code: "locked" });

  await assert.rejects(hub.adoptScopedRevision(adoptInput(hub, approvalScope, REV_B, () => {
    throw new Error("identity mismatch");
  })), { code: "rejected" });
  assert.equal(hub.state.phase, "reconnecting");
  assert.equal(hub.revision, REV_A);

  await assert.rejects(hub.adoptScopedRevision(adoptInput(hub, approvalScope, REV_B, () => {
    fresh.state.revision = REV_C;
    return true;
  })), { code: "rejected" });
  assert.equal(hub.state.phase, "reconnecting");
  assert.equal(hub.revision, REV_A);
  assert.equal(hub.pauseGeneration, generation);
  await assert.rejects(hub.request("/api/v1/example"), { code: "locked" });
  assert.equal(fresh.state.writes, 0);
});

test("intervening suspend, resume, close and a superseding adoption abort stale validation", async t => {
  await t.test("re-suspend increments the pause generation and aborts validation", async t => {
    const { hub, fresh, approvalScope } = await readyForAdoption();
    t.after(() => hub.close());
    const entered = Promise.withResolvers();
    const gate = Promise.withResolvers();
    let context;
    const pending = hub.adoptScopedRevision(adoptInput(hub, approvalScope, REV_B, value => {
      context = value;
      entered.resolve();
      return gate.promise;
    }));
    const stale = assert.rejects(pending, { code: "stale" });
    await entered.promise;
    await assert.rejects(hub.adoptScopedRevision(adoptInput(hub, approvalScope, REV_B, () => true)), { code: "busy" });
    const before = hub.pauseGeneration;
    hub.suspend();
    assert.equal(hub.pauseGeneration, before + 1);
    assert.equal(context.signal.aborted, true);
    await assert.rejects(context.request("/api/v1/info"), { code: "stale" });
    gate.resolve(true);
    await stale;
    assert.equal(hub.state.phase, "reconnecting");
    assert.equal(hub.revision, REV_A);
    await assert.rejects(hub.request("/api/v1/example"), { code: "locked" });
    assert.equal(fresh.calls.filter(call => call.path === "/__orqella/session").length, 1);
  });

  await t.test("resume keeps ordinary revision-lock semantics and stale validation cannot overwrite it", async t => {
    const { hub, old, fresh, approvalScope, use } = await readyForAdoption();
    t.after(() => hub.close());
    const entered = Promise.withResolvers();
    const gate = Promise.withResolvers();
    const pending = hub.adoptScopedRevision(adoptInput(hub, approvalScope, REV_B, () => {
      entered.resolve();
      return gate.promise;
    }));
    const stale = assert.rejects(pending, { code: "stale" });
    await entered.promise;
    use(old);
    const resumed = await hub.resume();
    assert.equal(resumed.phase, "authorized");
    assert.equal(hub.revision, REV_A);
    gate.resolve(true);
    await stale;
    assert.equal(hub.state.phase, "authorized");
    assert.equal(hub.revision, REV_A);
    assert.equal(hub.pauseGeneration, 2);
    assert.equal(fresh.state.writes, 0);
  });

  await t.test("close aborts validation and leaves a closed session", async t => {
    const { hub, approvalScope } = await readyForAdoption();
    const entered = Promise.withResolvers();
    const gate = Promise.withResolvers();
    let context;
    const pending = hub.adoptScopedRevision(adoptInput(hub, approvalScope, REV_B, value => {
      context = value;
      entered.resolve();
      return gate.promise;
    }));
    const stale = assert.rejects(pending, { code: "stale" });
    await entered.promise;
    hub.close();
    assert.equal(context.signal.aborted, true);
    gate.resolve(true);
    await stale;
    assert.equal(hub.state.phase, "closed");
    assert.equal(hub.revision, null);
    await assert.rejects(hub.request("/api/v1/example"), { code: "locked" });
    await assert.rejects(context.request("/api/v1/info"), { code: "stale" });
  });

  await t.test("a superseded validation cannot settle a newer adoption attempt", async t => {
    const { hub, approvalScope } = await readyForAdoption();
    t.after(() => hub.close());
    const firstEntered = Promise.withResolvers();
    const firstGate = Promise.withResolvers();
    const first = hub.adoptScopedRevision(adoptInput(hub, approvalScope, REV_B, () => {
      firstEntered.resolve();
      return firstGate.promise;
    }));
    const firstStale = assert.rejects(first, { code: "stale" });
    await firstEntered.promise;
    hub.suspend();
    const secondEntered = Promise.withResolvers();
    const secondGate = Promise.withResolvers();
    const second = hub.adoptScopedRevision(adoptInput(hub, approvalScope, REV_B, () => {
      secondEntered.resolve();
      return secondGate.promise;
    }));
    await secondEntered.promise;
    firstGate.resolve(true);
    await firstStale;
    assert.equal(hub.state.phase, "reconnecting");
    assert.equal(hub.revision, REV_A);
    secondGate.resolve(true);
    const result = await second;
    assert.equal(result.phase, "authorized");
    assert.equal(hub.revision, REV_B);
  });
});
