import assert from "node:assert/strict";
import { test } from "node:test";
import { discoverAdapter } from "../kit.js";
import { createDownload, createOriginPolicy, createInstanceHost, dispatchModuleRequest, hostMethods, moduleFrameUrl, moduleIconUrl,
  observeModule, openModuleChannel, sameModuleDocument } from "../surfaces.js";

test("frame and icon URLs preserve target, query and adapter binding without leaving module scope", () => {
  const env = { location: new URL("https://hub.test/"), crypto };
  const adapter = { documentUrl: path => "/transport" + path };
  const policy = createOriginPolicy(adapter, env);
  const module = { id: "tool", remote_node: "machine", icon: "ui/My Icon.svg", browser_origin_id: "m-0123456789abcdef" };
  const src = (surface, path = "/") => moduleFrameUrl(policy, module, surface, path, "abcd", adapter);
  assert.equal(src("page", "/view?a=%2B&b=c"), "/transport/n/machine/m/tool/view?a=%2B&b=c&__orqella_reload=abcd#__orqella_frame=abcd");
  for (const surface of ["overview", "settings"]) {
    assert.equal(src(surface), `/transport/n/machine/m/tool/${surface}?__orqella_reload=abcd#__orqella_frame=abcd`);
  }
  assert.equal(moduleIconUrl(module, adapter), "/transport/n/machine/m/tool/ui/My%20Icon.svg");
  assert.equal(moduleIconUrl({ ...module, remote_node: "../other" }, adapter), "");
  for (const path of ["//other/", "/%2e%2e/", "/#x", "/../other"]) assert.throws(() => src("page", path));
  const required = createOriginPolicy({ requireIsolation: true }, env);
  assert.throws(() => moduleFrameUrl(required, module, "page", "/", "x", adapter), { code: "isolation" });
  const isolated = createOriginPolicy({ moduleOriginSuffix: ".modules.test" }, env);
  const url = new URL(moduleFrameUrl(isolated, module, "page", "/view?a=%2B", "x", adapter));
  assert.equal(url.origin, isolated.originFor(module));
  assert.equal(url.searchParams.get("path"), "/view?a=%2B");
  assert.equal(url.searchParams.get("node"), "machine");
  assert.equal(url.hash, "#__orqella_frame=x");
});

test("client origin policy: partitions, required isolation and the sole shared transport exception", () => {
  const env = { location: new URL("http://orqella.localhost:9477/?sharedOrigin=1&client=connect"), crypto };
  const browser = discoverAdapter(env);
  assert.deepEqual(browser, { version: 1, client: "browser" });
  assert.ok(Object.isFrozen(browser));
  const local = { id: "example", browser_origin_id: "m-0123456789abcdef", frame_origins: ["https://provider.test"] };
  const peer = { ...local, remote_node: "peer" };
  const isolated = createOriginPolicy(browser, env);
  const origin = isolated.originFor(local);
  assert.match(origin, /^http:\/\/m-0123456789abcdef-[a-f0-9]{24}\.modules\.orqella\.localhost:9477$/);
  assert.equal(isolated.messageOrigin(local), origin);
  assert.notEqual(isolated.originFor(peer), origin);
  assert.notEqual(createOriginPolicy(browser, env).originFor(local), origin);
  const direct = { ...local, frame_origins: [] };
  const link = Object.freeze({ client: "connect", version: 1, sharedOrigin: true, transportId: "fixture", documentUrl: path => path });
  const shared = { ...env, OrqellaClient: link, parent: {} };
  for (const [module, adapter, host] of [
    [direct, browser, env], [local, browser, { ...env, navigator: { userAgent: "Version/18 Safari/605" } }],
    [local, link, env], [local, { ...link }, shared], [local, Object.freeze({ ...link }), shared],
    ...["desktop", "android", "ios"].map(client => [local, { client, version: 1 }, env]),
  ]) {
    const opaque = createOriginPolicy(adapter, host);
    assert.equal(opaque.messageOrigin(module), "null");
    assert.ok(!opaque.sandbox(false).includes("allow-same-origin"));
  }
  const connected = createOriginPolicy(link, shared);
  assert.equal(connected.messageOrigin(local), env.location.origin);
  assert.ok(connected.sandbox(false).includes("allow-same-origin"));
  const required = { requireIsolation: true, moduleOriginSuffix: ".modules.test" };
  assert.equal(createOriginPolicy(required, env).usable({ ...peer, browser_origin_id: "peer" }), false);
  env.location.search = "?moduleOrigins=0";
  assert.equal(createOriginPolicy(required, env).usable(peer), false);
});

test("only a verified unchanged peer can rotate the document instance in place", () => {
  const old = { id: "a", enabled: true, remote_node: "peer", version: "1", instance_id: "before",
    resume_id: "f".repeat(64), browser_origin_id: "label", permissions: ["storage"], frame_origins: [] };
  const next = { ...old, instance_id: "after", grant_ids: { storage: "new" } };
  assert.ok(sameModuleDocument(old, next));
  for (const change of [{ id: "b" }, { remote_node: "other" }, { enabled: false }, { instance_id: null },
    { resume_id: undefined }, { resume_id: "a".repeat(64) }, { version: "2" }, { browser_origin_id: "other" },
    { permissions: ["agent"] }, { frame_origins: ["https://other.test"] }]) {
    assert.equal(sameModuleDocument(old, { ...next, ...change }), false);
  }
  for (const common of [{ remote_node: undefined }, { resume_id: "unknown" }, { resume_id: undefined }]) {
    assert.equal(sameModuleDocument({ ...old, ...common }, { ...next, ...common }), false);
  }
});

const ticket = "a".repeat(32);
const file = { filename: "one.txt", size: 5, content_type: "text/plain" };
const job = { id: "job", session_id: "session" };
const link = { module: "viewer", node: "peer", path: "/?session=session" };
const calls = [
  ["module.info"], ["system.info", "node.info"], ["system.metrics", "node.metrics"],
  ["services.list", "node.services"], ["proxy.list", "node.services"],
  ["modules.list", "modules.read"], ["nodes.list", "nodes.read"],
  ["instances.pick", "", {}, "instances"], ["instances.list", "instances.read", {}, "instances"],
  ["instances.open", "instances.read", { ref: "chosen" }, "instances"],
  ["instances.query", "instances.read instances.query", { ref: "chosen", operation: "usage.v1" }, "instances"],
  ["instances.act", "instances.read instances.act", { ref: "chosen", operation: "start.v1" }, "instances"],
  ["storage.get", "storage"], ["storage.set", "storage", { value: 42 }],
  ["proxy.status", "node.proxy:demo", { mount: "demo" }],
  ["proxy.configure", "node.proxy:demo node.proxy.manage:demo", { mount: "demo", base_url: "http://localhost" }],
  ["backend.request", "backend", { path: "/" }], ["media.capability", "backend"],
  ["hooks.list"], ["hooks.run", "agent", { name: "agent.prompt", params: { prompt: "work", root: "/work" } }],
  ["hooks.run", "agent", { name: "conversation.open", params: { job: job.id } }, "hook.open"],
  ["agent.status", "agent", { id: job.id }], ["agent.start", "agent", { prompt: "work", root: "/work" }],
  ["download.prepare", "backend downloads", { path: "/file" }, "download"],
  ["app.open", "app.open", { mount: "demo" }, "app.open"],
  ["system.pick_directory", "fs.pick", {}, "system.pick_directory"],
  ["module.open", "", {}, "module.open"], ["modules.open", "", { module: "other" }, "modules.open"],
  ["external.open", "", { url: "https://example.test" }, "external.open"],
  ["shell.fullscreen", "", { enabled: true }, "shell.fullscreen"],
  ["media.record.start", "media.record"], ["media.record.stop", "media.record"],
];

test("public dispatch inventory includes every method, alias and hook", () => {
  assert.deepEqual(new Set(Object.keys(hostMethods)), new Set(calls.map(([name]) => name)));
  assert.equal(hostMethods["services.list"], hostMethods["proxy.list"]);
});

test("private port: every grant withdrawal cancels only matching operations and suppresses late results",
  { timeout: 5000 }, async t => {
    let port, receive, ready;
    const replies = [];
    const channel = openModuleChannel({
      frame: { isConnected: true, contentWindow: { postMessage(_, __, ports) { [port] = ports; } } },
      origin: "null", nonce: "probe", isCurrent: () => true,
      request: (data, signal) => receive(data, signal),
      onFocus: () => ready(),
    });
    t.after(() => { channel.close(); port.close(); });
    const waiting = new Map();
    port.onmessage = ({ data }) => {
      replies.push(data);
      if (data.type !== "orqella:response") return;
      waiting.get(data.id)?.(data);
      waiting.delete(data.id);
    };
    let sequence = 0;
    function send(method, params) {
      const message = { type: "orqella:request", nonce: "probe", id: String(++sequence), method, params };
      const answer = new Promise(resolve => waiting.set(message.id, resolve));
      port.postMessage(message);
      port.postMessage(message); // same ID while pending must not start another call
      return answer;
    }
    for (const [method, names, params] of calls) {
      if (!names) continue;
      const permissions = names.split(" ");
      for (const changed of permissions) {
        const ids = Object.fromEntries(permissions.map(name => [name, `private-${name}`]));
        const update = () => channel.update({ module: { id: "probe", granted_permissions: permissions } }, ids);
        update();
        const operations = [];
        const entered = new Promise(resolve => { ready = resolve; });
        receive = (_, signal) => new Promise(resolve => {
          operations.push({ signal, resolve });
        });
        const revoked = send(method, params);
        const unaffected = send("module.info", {});
        // Hold both replies until both duplicate attempts have been delivered.
        port.postMessage({ type: "orqella:focus", focused: true, nonce: "probe" });
        await entered;
        assert.equal(operations.length, 2);
        update();
        assert.ok(operations.every(op => !op.signal.aborted));
        ids[changed] += "-new";
        update();
        assert.ok(operations[0].signal.aborted, `${method} must retire ${changed}`);
        assert.ok(!operations[1].signal.aborted);
        operations[0].resolve("private-late-reply");
        operations[1].resolve("still authorized");
        assert.match((await revoked).error, /access changed/);
        assert.equal((await unaffected).result, "still authorized");
      }
    }
    assert.equal(replies.filter(data => data.type === "orqella:response").length, sequence);
    assert.ok(!JSON.stringify(replies).includes("private-"));
  });

for (const [method, names, params = {}, action] of calls) {
  test(`protocol 1 · ${method} ${params.name || ""}`, async () => {
    const permissions = names ? names.split(" ") : [];
    const grant_ids = Object.fromEntries(permissions.map(p => [p, p + "-original"]));
    const module = { id: "example", version: "1", remote_node: "peer", enabled: true,
      has_page: true, instances: { navigation: 1 }, permissions, granted_permissions: permissions, grant_ids, instance_id: "first" };
    const request = { method, params };
    const owner = new AbortController();
    const events = [];
    let late, suspended = false;
    function result(value) {
      if (!suspended) return value;
      return new Promise(resolve => { late = () => resolve(value); });
    }
    const target = {
      id: "peer",
      async detail() {
        events.push("detail");
        return { ...module, manifest: module };
      },
      async rpc(id, name, body, signal, expected, instance) {
        assert.equal(signal.aborted, false);
        assert.equal(id, module.id);
        assert.equal(name, method);
        assert.deepEqual(body, params);
        assert.deepEqual(expected, grant_ids);
        assert.equal(instance, module.instance_id);
        events.push("rpc");
        if (action === "download") return result({ result: {
          ...file, id: ticket, url: `/api/v1/nodes/peer/downloads/${ticket}/one.txt`,
        } });
        if (action === "app.open") return result({ result: { mount: "demo", node: "peer" } });
        if (action === "hook.open") return result({ result: { ...job, open: link } });
        return result({ result: { ok: true } });
      },
    };
    const handler = (payload, caller) => {
      events.push(action);
      assert.equal(caller.target, "peer");
      assert.equal(caller.module, module.id);
      assert.equal(caller.documentSignal, owner.signal);
      assert.equal(caller.signal.aborted, false);
      if (action === "download") return true;
      if (action === "instances") return result({ ok: true });
      if (action === "system.pick_directory") return result({ path: "/work" });
      if (action === "hook.open") return true;
      return result({ ok: true, private: ticket });
    };
    const mic = signal => {
      assert.equal(signal, owner.signal);
      events.push("mic");
      return result({ ok: true });
    };
    const run = extra => dispatchModuleRequest({ module, request, target, handlers: { [action]: handler },
      microphone: { start: mic, stop: mic }, signal: owner.signal, ...extra });
    await assert.rejects(run({ request: { method, params: [] } }), { code: "arguments" });
    await assert.rejects(run({ module: { ...module, enabled: false } }), { code: "scope" });
    await assert.rejects(run({ target: { ...target, id: "other" } }), { code: "scope" });
    await assert.rejects(run({ signal: AbortSignal.abort() }), { name: "AbortError" });
    if (method !== "media.record.stop") {
      for (const missing of permissions) {
        for (const field of ["permissions", "granted_permissions"]) {
          await assert.rejects(run({ module: { ...module, [field]: permissions.filter(p => p !== missing) } }),
            { code: "permission" });
        }
      }
    }
    if (action && action !== "hook.open" || method.startsWith("media.record.")) {
      await assert.rejects(run({ handlers: {}, microphone: undefined }), { code: "unsupported" });
    }
    assert.deepEqual(events, []);
    const expected = action === "download" ? file : action === "system.pick_directory" ? { path: "/work" }
      : action === "module.open" ? { ok: true, path: "/", module: module.id }
      : action === "modules.open" ? { ok: true, module: "other", node: "peer", path: "/", woke: false }
      : action === "hook.open" ? { ...job, open: link } : { ok: true };
    assert.deepEqual(await run(), expected);
    const accepted = events.splice(0);
    assert.equal(accepted.filter(event => event === "rpc").length, hostMethods[method].route === "rpc" ? 1 : 0);
    if (action) assert.equal(accepted.filter(event => event === action).length, 1);
    if (action && action !== "download" && action !== "hook.open") {
      await assert.rejects(run({ handlers: { [action]() { throw new Error(`private ${ticket}`); } } }),
        { code: "action", message: method === "instances.act"
          ? "Action cancelled or outcome unknown. Check the destination before retrying."
          : `Could not complete ${action}.` });
      events.length = 0;
    }
    suspended = true;
    await assert.rejects(run({ timeoutMs: 5 }), { code: "timeout" });
    late();
    await new Promise(resolve => setImmediate(resolve));
    if (hostMethods[method].route === "rpc") assert.deepEqual(events, ["rpc"]);
    else assert.equal(events.filter(event => event !== "detail").length, 1);
    events.length = 0;
    const pending = run();
    await new Promise(resolve => setImmediate(resolve));
    owner.abort();
    await assert.rejects(pending, { name: "AbortError" });
    late();
    await new Promise(resolve => setImmediate(resolve));
    if (hostMethods[method].route === "rpc") assert.deepEqual(events, ["rpc"]);
    else assert.equal(events.filter(event => event !== "detail").length, 1);
  });
}

test("instances: peer-relative local stays put, only a host choice can navigate, references expire", async () => {
  const module = { id: "demo", remote_node: "studio", instance_id: "original", grant_ids: {}, instances: {
    navigation: 1, exports: [{ name: "usage.v1", kind: "query" }] } };
  const members = ["studio", "local"].map(node => ({ node, name: node.toUpperCase(), state: "online", revision: "private" }));
  const calls = [], opens = [];
  const host = createInstanceHost(async (path, {body}) => {
    assert.equal(path, "/api/v1/instances");
    assert.equal(body.node, "studio");
    calls.push(body.action);
    if (body.action === "query") return { result: { free: 42 } };
    if (body.action === "open") return { ok:true, instance:"live", grants:{} };
    return { members };
  }, link => opens.push(link), { approved: true, choose: async rows => rows.at(-1) });
  const run = (op, params = {}, nonce = "document") => host({ module, nonce, op, params },
    { signal: new AbortController().signal, target: "studio" });
  const rows = await run("list");
  assert.deepEqual(rows.map(m => m.current), [true,false]);
  assert.ok(!JSON.stringify(rows).includes("private"));
  await assert.rejects(run("open", {ref:"local"}));
  const ref = rows[1].ref;
  assert.deepEqual(await run("query",{ref,operation:"usage.v1"}), {free:42});
  await run("open",{ref});
  assert.equal(opens[0].path,"/");
  assert.equal(opens[0].node,"local");
  await assert.rejects(run("open",{ref},"replacement"));
  assert.deepEqual(calls,["list","query","open"]);
});

test("downloads: validate before delivery; unsupported, refused and malformed replies never disclose a ticket", async () => {
  const permissions = ["backend", "downloads"];
  const module = { id: "streamer", enabled: true, permissions, granted_permissions: permissions };
  const url = `/api/v1/downloads/${ticket}/one.txt`;
  const request = { method: "download.prepare", params: { path: "/one" } };
  const signal = new AbortController().signal;
  const result = { ...file, url, id: ticket };
  let calls = 0, delivered = 0;
  for (const client of ["android", "ios"]) {
    const adapter = { client, version: 1 };
    const run = (reply = { result }) => dispatchModuleRequest({ module, request, signal,
      handlers: { download: createDownload({ OrqellaClient: adapter }) },
      target: { id: "local", rpc() { calls++; return reply; } } });
    const before = calls;
    await assert.rejects(run(), { code: "unsupported" });
    assert.equal(calls, before);
    const refused = { message: "Could not start the download." };
    delivered = 0;
    adapter.download = () => { delivered++; throw new Error(url); };
    for (const patch of [{ filename: ticket }, { size: { url } }, { content_type: url },
      { url: `${url}%2f` }, { id: undefined }, { url: url.replace("v1/", "v1/nodes/peer/") }]) {
      await assert.rejects(run({ result: { ...result, ...patch } }), refused);
    }
    await assert.rejects(run({ error: url }), refused);
    assert.equal(delivered, 0);
    await assert.rejects(run(), refused);
    assert.equal(delivered, 1);
    adapter.download = () => false;
    await assert.rejects(run(), refused);
    adapter.download = (path, name) => path === url && name === file.filename;
    assert.deepEqual(await run(), file);
  }
});

test("replacement offers cannot reopen after another replacement, removal or disposal", async () => {
  const original = { id: "test", version: "1", instance_id: "a", enabled: true, has_page: true };
  let current = original, publish;
  const offers = [];
  const target = { id: "local", modules: async () => current ? [current] : [],
    watchPermissions(_, changed) { publish = changed; return () => {}; } };
  const stop = observeModule(target, original, "page", {
    grants: assert.fail, replaced: offer => offers.push(offer), unavailable() {},
  });
  publish(current = { ...original, instance_id: "b" });
  const pending = offers[0].review();
  publish(current = { ...original, instance_id: "c" });
  await assert.rejects(pending, { code: "stale" });
  assert.equal(await offers[1].review(), current);
  publish(current = null);
  await assert.rejects(offers[1].review(), { code: "stale" });
  stop();
  current = { ...original, instance_id: "c" };
  await assert.rejects(offers[1].review(), { code: "stale" });
});
