import assert from "node:assert/strict";
import { test } from "node:test";
import { createPreferences, createSession, discoverAdapter, shellChoice, targetWithdrawal } from "../kit.js";

test("mobile choices follow the verified hub and current approval, never the proxy origin", async () => {
  const product = { key: "atlas", approval: "first", releases: [{
    approved: true, compatible: true, product: { clients: ["android"], profiles: [] },
  }] };
  const registry = { hub: "studio", default: "embedded", overrides: true, products: [product] };
  let localReads = 0;
  const host = { get localStorage() { localReads++; throw new Error("origin reused"); } };
  const adapter = { client: "android", async dashboardChoice(hub) {
    if (hub === "locked") throw new Error("App locked");
    return hub === "studio" ? '{"key":"atlas","approval":"first"}' : null;
  } };
  const read = extra => shellChoice({ ...registry, ...extra }, adapter, host);
  assert.equal((await read()).key, "atlas");
  assert.equal((await read({ hub: "other" })).key, "embedded");
  assert.equal((await read({ hub: "locked" })).raw, undefined);
  assert.equal((await read({ overrides: false })).key, "embedded");
  product.releases[0].compatible = false;
  assert.equal((await read()).allowed, false);
  product.releases[0].compatible = true;
  product.revoked = true;
  assert.equal((await read()).key, "embedded");
  product.revoked = false;
  product.approval = "replacement";
  assert.equal((await read()).key, "embedded");
  assert.equal(localReads, 0);
});

test("preferences isolate product, installation, hub, target and tab; quota and invalidation never lose local work", () => {
  const host = new EventTarget();
  const values = new Map();
  let denied = false;
  const area = host.localStorage = {
    getItem: key => values.get(key) ?? null,
    setItem(key, value) {
      if (denied) throw new Error("quota");
      values.set(key, value);
    },
    removeItem(key) {
      if (denied) throw new Error("denied");
      values.delete(key);
    },
  };
  const scope = { product: "org.example.shell", hub: "a:b", installation: "signed", target: "c" };
  const prefs = createPreferences(scope, host);
  const events = [];
  const fire = (key, storageArea = area) => host.dispatchEvent(Object.assign(new Event("storage"), { key, storageArea }));
  const stop = prefs.subscribe(key => events.push([key, key && prefs.getItem(key)]));
  assert.equal(prefs.setItem("order", "first"), true);
  const [name] = values.keys();
  for (const patch of [{ product: "another" }, { installation: "local" }, { hub: "a", target: "b:c" },
    { hub: "a" }, { target: "" }, { area: "session" }, { hub: undefined }]) {
    const other = createPreferences({ ...scope, ...patch }, host);
    assert.equal(other.getItem("order"), null);
    other.setItem("order", "unrelated");
    other.close();
  }
  for (const key of values.keys()) if (key !== name) fire(key);
  fire(name, {});
  assert.deepEqual(events, []);
  denied = true;
  assert.equal(prefs.setItem("order", "unsent"), false);
  values.set(name, "sibling");
  fire(name);
  assert.equal(prefs.removeItem("order"), false);
  assert.equal(prefs.getItem("order"), null);
  denied = false;
  assert.equal(prefs.setItem("order", "sent"), true);
  values.set(name, "newer");
  fire(name);
  fire(null);
  stop();
  fire(name);
  prefs.subscribe(() => events.push("late"));
  prefs.close();
  fire(name);
  assert.equal(prefs.setItem("order", "late"), false);
  assert.equal(prefs.getItem("order"), null);
  assert.equal(values.get(name), "newer");
  assert.deepEqual(events, [["order", "unsent"], ["order", "newer"], [null, null]]);
});

function fixture(hash = "", tailnet = false) {
  const location = { hash, pathname: "/", search: "?module=sample", origin: "https://example.test" };
  const history = { replaceState(_, __, path) {
    assert.equal(path, "/?module=sample");
    location.hash = "";
  } };
  const calls = [];
  const phases = [];
  const host = { location, history };
  const hub = createSession({ host, onState: state => phases.push(state.phase), transport: async path => {
    assert.equal(location.hash, "");
    calls.push(path);
    if (path === "/__orqella/session") return Response.json({ privileged: host.authorized === true, tailnet,
      reconnect_required: host.reconnect, dashboard: host.dashboard });
    if (path.startsWith("/__orqella/")) {
      host.authorized = !host.cookiesBlocked;
      return Response.json({ ok: true });
    }
    if (path.endsWith("/info")) return Response.json({ api: { current: "2" } });
    return new Response("Target unavailable", { status: 401 });
  } });
  return { hub, host, phases, calls };
}

test("node-only mode stops proof exchange and retires previously authorized views", async () => {
  const { host, hub, calls } = fixture("#orqella_native=example");
  host.dashboard = false;
  assert.equal((await hub.connect()).code, "dashboard_disabled");
  assert.deepEqual(calls, ["/__orqella/session"]);
  host.dashboard = host.authorized = true;
  assert.equal((await hub.connect()).phase, "authorized");
  host.dashboard = false;
  assert.equal((await hub.check()).code, "dashboard_disabled");
  await assert.rejects(hub.nodes(), { code: "locked" });
});

test("availability intersects this document, hub, target, client and current grants without a trial write", async t => {
  const product = { clients: ["android"], profiles: ["core", "apps", "modules"], adapter: 1, sdk: 1, broker: 1 };
  const host = { location: new URL("https://hub.test/"),
    OrqellaShell: { descriptor: { api_min: "1.1", api_max: "1.10", product } } };
  const adapter = { client: "android", version: 1, openApp() {} };
  const support = { api: "1.1", sdk: 1, broker: 1, features: ["modules.rpc"] };
  const info = { api: { current: "1.1" }, sdk_protocol: 1, broker_protocol: 1, shell: { product: { profiles: ["core"] } },
    platform: { adapter: 1, profiles: product.profiles, features: ["targets.capabilities", "apps.handoff"], local: support } };
  let peer = { state: "known", node: "peer", support };
  const installed = { id: "sample", enabled: true, remote_node: "peer", granted_permissions: ["storage"] };
  const methods = [];
  const hub = createSession({ host, adapter, transport: async (path, options) => {
    methods.push(options.method);
    if (path === "/__orqella/session") return Response.json({ privileged: true });
    if (path === "/api/v1/info") return Response.json(info);
    if (path === "/api/v1/nodes/peer/capabilities") return peer instanceof Response ? peer : Response.json(peer);
    if (path === "/api/v1/nodes/peer/modules") return Response.json([installed]);
    throw new Error("unexpected operation");
  } });
  t.after(() => hub.close());
  await hub.connect();
  const module = { node: "peer", profile: "modules", targetFeature: "modules.rpc", module: "sample", grants: ["storage"] };
  assert.equal((await hub.availability(module)).state, "available");
  installed.granted_permissions = [];
  assert.deepEqual(await hub.availability(module), { state: "unauthorized", reason: "grant" });
  installed.enabled = false;
  assert.equal((await hub.availability(module)).reason, "disabled_module");
  peer.node = "other";
  assert.equal((await hub.availability(module)).state, "unknown");
  peer = { state: "unknown", node: "peer", support: null };
  assert.equal((await hub.availability(module)).state, "unknown");
  peer = new Response("Denied", { status: 403 });
  assert.equal((await hub.availability(module)).state, "unauthorized");
  peer = Response.json({ code: "target_unavailable" }, { status: 502 });
  assert.equal((await hub.availability(module)).state, "unavailable");
  assert.equal((await hub.availability({ profile: "apps", feature: "apps.handoff" })).reason, "handoff");
  assert.equal((await hub.availability({ action: "fullscreen" })).reason, "adapter");
  assert.equal((await hub.availability({ feature: "future" })).state, "unsupported");
  host.OrqellaShell.descriptor.api_min = "1.10";
  assert.equal((await hub.availability()).state, "unsupported");
  host.OrqellaShell.descriptor = null;
  assert.equal((await hub.availability()).state, "unknown");
  assert.ok(methods.every(method => method === "GET"));
});

test("concurrent connects share a single exchange and verify the stored session", async () => {
  for (const [hash, endpoint] of [["#orqella_native=example", "native-session"],
    ["#orqella_bootstrap=example", "bootstrap"], ["", "tailnet-session"]]) {
    const { hub, calls, phases } = fixture(hash, !hash);
    const states = await Promise.all([hub.connect(), hub.connect()]);
    assert.equal(states[0].phase, "authorized");
    assert.equal(states[1], states[0]);
    assert.deepEqual(calls, ["/__orqella/session", `/__orqella/${endpoint}`, "/__orqella/session"]);
    assert.deepEqual(phases, ["starting", "exchanging", "authorized"]);
    hub.close();
    assert.equal((await hub.connect()).phase, "closed");
  }
});

test("Serve sign-out requires explicit reconnect, ordinary expiry still permits sign-in", async () => {
  const { hub, host, calls } = fixture("", true);
  host.authorized = true;
  await hub.connect();
  host.authorized = false;
  host.reconnect = true;
  assert.equal((await hub.check()).code, "reconnect_required");
  assert.equal((await hub.connect()).code, "reconnect_required");
  assert.equal(calls.includes("/__orqella/tailnet-session"), false);
  host.reconnect = false;
  assert.equal((await hub.check()).code, "expired");
  assert.equal((await hub.connect()).phase, "authorized");
});

test("failed cookie persistence never retries a proof; independent sessions stay isolated", async () => {
  const a = fixture("#orqella_native=example");
  const b = fixture();
  a.host.cookiesBlocked = true;
  b.host.authorized = true;
  await Promise.all([a.hub.connect(), b.hub.connect()]);
  assert.equal(a.hub.state.code, "cookie");
  assert.equal((await a.hub.connect()).phase, "locked");
  assert.equal(a.calls.filter(path => path.endsWith("native-session")).length, 1);
  await assert.rejects(a.hub.nodes(), { code: "locked" });
  assert.equal(b.hub.state.phase, "authorized");
  await assert.rejects(b.hub.describe(), { code: "protocol" });
  assert.equal(b.hub.state.phase, "incompatible");
  assert.throws(() => discoverAdapter({ OrqellaClient: { version: 2 } }), { code: "adapter" });
});

test("target denial rechecks the hub and cannot fall back to local", async () => {
  const { hub, host, calls } = fixture();
  host.authorized = true;
  await hub.connect();
  assert.throws(() => hub.target("../local"), { code: "identifier" });
  await assert.rejects(hub.request("/api/v1/../../outside"), { code: "path" });
  await assert.rejects(hub.target("peer").modules(), { status: 401 });
  assert.equal(hub.state.phase, "authorized");
  assert.equal(calls.includes("/api/v1/nodes/local/modules"), false);
  host.authorized = false;
  await assert.rejects(hub.nodes(), { status: 401 });
  assert.equal(hub.state.phase, "locked");
});

test("rejected proof and Serve identity never retry during passive checks", async () => {
  for (const hash of ["#orqella_bootstrap=invalid", "#orqella_native=invalid", ""]) {
    const { host } = fixture(hash);
    let posts = 0, offline = false;
    const hub = createSession({ host, transport: async (path, { method }) => {
      assert.equal(host.location.hash, "");
      if (offline) throw new Error("offline");
      if (method === "POST") {
        posts++;
        return Response.json({ code: "identity_not_allowed" }, { status: 403 });
      }
      return Response.json({ privileged: false, tailnet: !hash });
    } });
    assert.equal((await hub.connect()).code, "identity_not_allowed");
    offline = true;
    assert.equal((await hub.check()).phase, "locked");
    offline = false;
    assert.equal((await hub.check()).phase, "locked");
    assert.equal(posts, 1);
    hub.close();
  }
});

test("legacy failures and explicit codes preserve their message, status and original details without replay", async t => {
  const { host } = fixture();
  let reply, requests = 0;
  const hub = createSession({ host, transport: async path => {
    if (path.endsWith("/session")) return Response.json({ privileged: true });
    requests++;
    return reply;
  } });
  t.after(() => hub.close());
  await hub.connect();
  const target = hub.target("peer");
  const rpc = () => target.rpc("sample", "storage.set");
  const stale = { code: "stale_revision", error: "Review again", details: { revision: 9 } };
  const vectors = [
    [403, "Access denied", "forbidden", "Access denied"],
    [409, JSON.stringify("Changed"), "conflict", "Changed"],
    [403, JSON.stringify({ ok: false, error: "No grant", code: "grant_required" }), "grant_required", "No grant"],
    [409, JSON.stringify(stale), "stale_revision", "Review again"],
    [502, "Machine failed", "target_unavailable", "Machine failed"],
    [502, "Machine timed out", "target_timeout", "Machine timed out", "target_timeout"],
    [502, "Access denied", "target_unauthorized", "Access denied", "target_unauthorized"],
    [400, "Archive changed", "stale_digest", "Archive changed", "stale_digest"],
    [405, null, "unsupported", "HTTP 405"],
    [428, '{"error":{},"code":["timeout"]}', "review_required", "HTTP 428", "invalid code"],
  ];
  for (const [status, body, code, message, header] of vectors) {
    reply = new Response(body, { status, headers: header ? { "X-Orqella-Error": header } : {} });
    await assert.rejects(rpc(), { status, code, message, ...(code === "stale_revision" && { details: stale }) });
  }
  assert.equal(requests, vectors.length);
  assert.equal(hub.state.phase, "authorized");
  for (const payload of [{ ok: false, error: "denied" }, { ok: true, result: null }]) {
    reply = Response.json(payload);
    assert.deepEqual(await rpc(), payload);
  }
  for (const payload of [null, { ok: "true" }, { ok: true }, { ok: false, error: {} }]) {
    reply = Response.json(payload);
    await assert.rejects(rpc(), { code: "invalid_response" });
  }
  const entry = { id: "sample", remote_node: "peer" };
  for (const payload of [[entry, entry], [{ ...entry, remote_node: "other" }], [null], {}]) {
    reply = Response.json(payload);
    await assert.rejects(target.detail("sample"), { code: "invalid_response" });
  }
});

test("simultaneous peer denials share one session check and never repeat writes", async () => {
  const { host } = fixture();
  let checks = 0, writes = 0;
  const hub = createSession({ host, transport: async (path, { method }) => {
    if (path.endsWith("/session")) {
      checks++;
      await new Promise(resolve => setImmediate(resolve));
      return Response.json({ privileged: true });
    }
    assert.equal(method, "POST");
    writes++;
    return new Response("Denied", { status: 401 });
  } });
  await hub.connect();
  await Promise.all(Array.from({ length: 12 }, () =>
    assert.rejects(hub.target("peer").rpc("sample", "storage.set"), { status: 401 })));
  assert.deepEqual([checks, writes, hub.state.phase], [2, 12, "authorized"]);
  hub.close();
});

test("hub transport rejects oversized, mislabeled and stalled responses, even from a late adapter", async () => {
  const { host } = fixture();
  const late = Promise.withResolvers();
  const cancelled = [];
  const hub = createSession({ host, transport: async path => {
    if (path.endsWith("/session")) return Response.json({ privileged: true });
    const kind = path.split("/").at(-1);
    if (kind === "late") return late.promise;
    if (kind === "html") return new Response("{}", { headers: { "content-type": "text/html" } });
    if (kind === "empty") return new Response(null, { status: 204 });
    const headers = { "content-type": "application/json" };
    if (kind === "declared") headers["content-length"] = "2000";
    return new Response(new ReadableStream({
      start(controller) {
        if (kind === "chunked") for (const text of ["123", "45"]) controller.enqueue(new TextEncoder().encode(text));
      },
      cancel() { cancelled.push(kind); },
    }), { headers });
  } });
  await hub.connect();
  const get = name => hub.request(`/api/v1/${name}`, { limit: 4, timeoutMs: 50 });
  assert.equal(await get("empty"), null);
  await assert.rejects(get("html"), { code: "invalid_response" });
  for (const name of ["chunked", "declared"]) await assert.rejects(get(name), { code: "size" });
  for (const name of ["stalled", "late"]) await assert.rejects(get(name), { code: "timeout" });
  const response = Response.json({ old: true });
  late.resolve(response);
  await new Promise(resolve => setImmediate(resolve));
  assert.ok(response.bodyUsed);
  assert.deepEqual(cancelled, ["chunked", "declared", "stalled"]);
  hub.close();
});

test("a missing peer requires a complete inventory; a failed probe is not withdrawal", () => {
  const local = { id: "local", name: "Hub", online: true };
  const peer = { id: "peer", name: "Peer", online: false };
  for (const nodes of [null, [], [local, null], [local, peer], [peer], [local, local],
    [local, { id: "other" }], [local, peer, { ...peer, access_denied: true }]]) {
    assert.equal(targetWithdrawal(nodes, "peer"), undefined);
  }
  assert.equal(targetWithdrawal([local], "peer"), "removed");
  assert.equal(targetWithdrawal([local, { ...peer, access_denied: true }], "peer"), "denied");
});

test("closing or timing out a stalled exchange leaves no live session", async () => {
  for (const close of [false, true]) {
    const { host } = fixture();
    const hub = createSession({ host, timeout: 20, transport: (_, { signal }) =>
      new Promise((_, reject) => signal.addEventListener("abort", reject, { once: true })) });
    const started = hub.connect();
    if (close) hub.close();
    const state = await started;
    assert.equal(state.phase, close ? "closed" : "reconnecting");
    if (!close) assert.equal(state.code, "timeout");
  }
});

test("outages share one check, abort old work and require the original dashboard session", async () => {
  const { host } = fixture();
  const original = "a".repeat(64);
  let revision = original;
  let checks = 0;
  const writes = [];
  const hub = createSession({ host, transport: async (path, { headers, signal }) => {
    if (path.endsWith("/session")) {
      checks++;
      if (!revision) throw new Error("unreachable");
      return Response.json({ privileged: true, session_revision: revision });
    }
    assert.equal(headers["X-Orqella-Session-Revision"], original);
    writes.push(signal);
    return new Promise((_, reject) => signal.addEventListener("abort", reject, { once: true }));
  } });
  await hub.connect();
  const write = hub.request("/api/v1/example", { method: "POST", body: {} });
  revision = null;
  const states = await Promise.all([hub.check(), hub.check(), hub.connect()]);
  assert.ok(states.every(s => s.phase === "reconnecting"));
  assert.equal(checks, 2);
  assert.equal(writes[0].aborted, true);
  await assert.rejects(write);
  await assert.rejects(hub.nodes(), { code: "locked" });
  revision = "b".repeat(64);
  assert.equal((await hub.check()).code, "session_changed");
  await assert.rejects(hub.nodes(), { code: "locked" });
  assert.equal(writes.length, 1);
  hub.close();
});

test("a restarted peer needs fresh matching capability evidence to resume an unchanged document", { timeout: 4000 }, async () => {
  const { host } = fixture();
  const previous = { remote_node: "peer", id: "sample", enabled: true, instance_id: "a", access_revision: "1",
    resume_id: "a".repeat(64) };
  const current = { ...previous, instance_id: "b", access_revision: "2" };
  const watch = "modules.permissions.watch", resume = "modules.surfaces.resume";
  const support = { api: "1.1", sdk: 1, broker: 1, features: [watch, resume] };
  const valid = { node: "peer", state: "known", support };
  for (const evidence of [valid, { ...valid, node: "other" }, { ...valid, state: "unknown" },
    ...[{ api: "2.0" }, { api: "1" }, { api: ["1.1"] }, { sdk: 2 }, { broker: 2 }, { features: [watch] }, { features: [resume] },
      { features: `${watch},${resume}` }].map(change => ({ ...valid, support: { ...support, ...change } }))]) {
    let checks = 0;
    const hub = createSession({ host, transport: async path => {
      if (path.endsWith("/session")) return Response.json({ privileged: true });
      if (path.endsWith("/info")) return Response.json({ platform: { local: support } });
      if (path.endsWith("/capabilities")) return Response.json(++checks === 1 ? valid : evidence);
      if (path.endsWith("/modules")) return Response.json([current]);
      return Response.json({ revision: "2" });
    } });
    await hub.connect();
    const update = await new Promise(resolve => hub.target("peer").watchPermissions(previous, resolve));
    hub.close();
    assert.equal(checks, 2);
    assert.equal(update.instance_id, "b");
    assert.equal(update.resume_id, evidence === valid ? previous.resume_id : undefined, JSON.stringify(evidence));
  }
});

test("permission watches share one poll per machine without rolling back newer subscribers", { timeout: 4000 }, async () => {
  const { host } = fixture();
  const old = { id: "same", enabled: true, instance_id: "one", access_revision: "a", permission_revision: "a" };
  const next = { ...old, access_revision: "b", permission_revision: "b" };
  const latest = { ...old, instance_id: "two", access_revision: "c", permission_revision: "c" };
  const features = ["modules.permissions.watch"];
  const inventory = Promise.withResolvers();
  const reading = Promise.withResolvers();
  const polls = [];
  const events = [];
  const waiting = Promise.withResolvers();
  const hub = createSession({ host, transport: async (path, { signal }) => {
    if (path.endsWith("/session")) return Response.json({ privileged: true });
    if (path.endsWith("/info")) return Response.json({ platform: { local: { features } } });
    if (path.endsWith("/capabilities")) return Response.json({ node: "peer", state: "known",
      support: { api: "1.1", sdk: 1, broker: 1, features } });
    if (path.endsWith("/local/modules")) {
      reading.resolve();
      return inventory.promise;
    }
    if (path.includes("/module-access?")) {
      if (path.endsWith("/local/module-access?after=a")) return Response.json({ revision: "b" });
      polls.push({ path, signal });
      if (polls.length === 2) waiting.resolve();
      return new Promise((_, reject) => signal.addEventListener("abort", reject, { once: true }));
    }
    throw new Error("Unexpected request");
  } });
  await hub.connect();
  const local = hub.target("local"), peer = hub.target("peer");
  assert.throws(() => peer.watchPermissions(old, assert.fail), { code: "scope" });
  const stop = local.watchPermissions(old, value => events.push(value));
  const remove = local.watchPermissions(old, value => events.push(value));
  peer.watchPermissions({ ...old, remote_node: "peer" }, value => events.push(value));
  await reading.promise;
  remove();
  const recent = local.watchPermissions(latest, value => events.push(value));
  inventory.resolve(Response.json([next]));
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(events, [next]);
  stop();
  await waiting.promise;
  assert.deepEqual(polls.map(item => item.path).sort(), [
    "/api/v1/nodes/local/module-access?after=c", "/api/v1/nodes/peer/module-access?after=a",
  ]);
  recent();
  for (const { path, signal } of polls) assert.equal(signal.aborted, path.includes("/local/"));
  hub.close();
  assert.ok(polls.every(item => item.signal.aborted));
  assert.deepEqual(events, [next]);
});
