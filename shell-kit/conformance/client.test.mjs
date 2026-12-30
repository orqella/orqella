import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { copyFile, mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import { createInventory, createSession, machineLabels } from "../kit.js";

let client = new URL("../contracts/client.js", import.meta.url);
if (!existsSync(client)) {
  const dir = await mkdtemp(join(tmpdir(), "shell-contract-"));
  after(() => rm(dir, { force: true, recursive: true }));
  for (const name of ["kit.js", "package.json"]) await copyFile(new URL("../" + name, import.meta.url), join(dir, name));
  execFileSync(process.execPath, [fileURLToPath(new URL("../../contracts/shell/compile.mjs", import.meta.url)), join(dir, "contracts")]);
  client = pathToFileURL(join(dir, "contracts/client.js"));
}
const { call } = await import(client);

async function connected(t, resource) {
  const host = { location: new URL("https://hub.test/") };
  const hub = createSession({ host, transport: async (path, options) => {
    if (path === "/__orqella/session") return Response.json({ privileged: true, session_revision: "1".repeat(64) });
    return resource(path, options);
  } });
  t.after(() => hub.close());
  await hub.connect();
  return hub;
}

test("private routes expose only owner settings to the dashboard client", async t => {
  const ops = JSON.parse(await readFile(new URL("operations.json", client), "utf8"))
    .filter(op => op.buildFeature === "private-route");
  const limits = { "private.appTarget": 1024, "private.binding": 1024, "private.invitation": 1024,
    "private.stage": 1536, "private.relay": 1024, "private.discovery": 1024,
    "private.mailboxKeys": 1024, "private.approve": 8192, "private.saveNetwork": 65536 };
  for (const [id, bytes] of Object.entries(limits)) {
    assert.equal(ops.find(op => op.id === id)?.maxBufferedRequest, bytes, id);
  }
  const requests = [];
  const hub = await connected(t, (path, init) => {
    requests.push([path, init.method]);
    return Response.json({});
  });
  const dashboard = ["private.network", "private.saveNetwork", "private.invitation", "private.approve"];
  assert.equal(ops.length, 13);
  for (const op of ops) {
    if (!dashboard.includes(op.id)) {
      await assert.rejects(call(hub, op.id), { code: "unsupported" });
      continue;
    }
    assert.equal(op.auth, "local-owner-session");
    assert.equal(op.feature, op.id === "private.invitation" ? "private.invitation" : "private.enrollment");
    await call(hub, op.id, op.method === "GET" ? {} : { body: {} });
    assert.deepEqual(requests.at(-1), [op.path, op.method]);
  }
  assert.equal(requests.length, dashboard.length);
});

test("generated dashboard operations bind verbs, targets, scope, content and proofs", async t => {
  const requests = [];
  const hub = await connected(t, (path, init) => {
    requests.push({ path, ...init });
    return Response.json({ ok: true });
  });
  await call(hub, "nodes.directories", { params: { node: "two words" }, query: { path: "/a&b" } });
  await call(hub, "pins.save", { body: { changes: {}, expected: {} } });
  const bytes = new Uint8Array([1, 2]);
  await call(hub, "modules.import", { body: bytes });
  const review = { revision: crypto.randomUUID(), digest: "2".repeat(64), reviewedConnect: "a".repeat(64) };
  await call(hub, "products.package", { body: bytes, review });
  assert.deepEqual(requests.map(r => [r.path, r.method, r.headers["Content-Type"]]), [
    ["/api/v1/nodes/two%20words/fs/dirs?path=%2Fa%26b", "GET", undefined],
    ["/api/v1/ecosystem/pins/checked", "PUT", "application/json"],
    ["/api/v1/modules/import", "POST", "application/zip"],
    ["/api/v1/shell/package", "POST", "application/gzip"],
  ]);
  assert.ok(requests.every(r => r.headers["X-Orqella"] === "1" && r.credentials === "same-origin" &&
    r.headers["X-Orqella-Session-Revision"] === "1".repeat(64) && r.redirect === "error"));
  assert.equal(requests[2].body, bytes);
  assert.equal(requests[3].headers["X-Orqella-Approve"], review.digest);
  assert.equal(requests[3].headers["X-Orqella-Reviewed-Connect"], review.reviewedConnect);
  await assert.rejects(call(hub, "products.package", { body: bytes,
    review: { ...review, reviewedConnect: true } }), { code: "review" });
  for (const id of ["peer.export", "pins.unchecked", "pairing.native", "mcp.tools", "keys.add", "constructor",
    "nodes.permissions", "modules.permissions", "nodes.config", "modules.config", "config.agent",
    "daemon.applyAliasFleet", "shell.applyAlias"]) {
    await assert.rejects(call(hub, id), { code: "unsupported" });
  }
  for (const node of ["", ".", "..", "a/b", "%2f", "a\nb", "\ud800"]) {
    await assert.rejects(call(hub, "nodes.modules", { params: { node } }), { code: "identifier" });
  }
  await assert.rejects(call(hub, "modules.list", { params: { node: "peer" } }), { code: "scope" });
  await assert.rejects(call(hub, "dashboards.layout", { params: { id: "a", profile: "future" }, body: {} }), { code: "identifier" });
  await assert.rejects(call(hub, "modules.export", { params: { id: "a" }, range: { start: 1 } }), { code: "options" });
  await assert.rejects(call(hub, "products.package", { body: bytes, review: {} }), { code: "review" });
  assert.equal(requests.length, 4);
});

test("publisher approval uses only the reviewed channel digest; archive proof stays separate", async t => {
  const requests = [];
  const digest = "a".repeat(64);
  const body = { product: "example.shell", key: "b".repeat(64), repository: "example/shell" };
  const hub = await connected(t, (path, { headers, body }) => {
    requests.push({ path, headers, body });
    return Response.json({ installed: !!headers["X-Orqella-Approve"], digest });
  });
  const preview = await call(hub, "products.publisher", { body });
  assert.equal(preview.installed, false);
  const review = { digest: preview.digest };
  assert.equal((await call(hub, "products.publisher", { body, review })).installed, true);
  const { path, headers, body: sent } = requests[1];
  assert.equal(path, "/api/v1/shell/publisher");
  assert.deepEqual(JSON.parse(sent), body);
  assert.equal(headers["X-Orqella-Approve"], digest);
  assert.equal(headers["X-Orqella-Revision"], undefined);
  assert.equal(headers["X-Orqella-Repair"], undefined);
  for (const bad of [{ digest: "a" }, { digest: [digest] }, { digest, revision: crypto.randomUUID() },
    { digest, repair: crypto.randomUUID() }]) {
    await assert.rejects(call(hub, "products.publisher", { body, review: bad }), { code: "review" });
  }
  await assert.rejects(call(hub, "products.package", { body: new Uint8Array(1), review }), { code: "review" });
  await assert.rejects(call(hub, "config.audit", { body, review }), { code: "options" });
  assert.equal(requests.length, 2);
});

test("exit layout writes require the original authorized session and a bounded profile", async t => {
  const writes = [];
  const hub = await connected(t, (path, options) => {
    writes.push({ path, ...options });
    return Response.json({});
  });
  hub.flushLayout("studio", "desktop", 7, { columns: 4 });
  hub.flushLayout("studio", "desktop", undefined, { columns: 5 });
  hub.flushLayout("studio", "desktop", 7, { extra: "🚀".repeat(16384) });
  hub.flushLayout("../other", "desktop", 7, {});
  hub.close();
  hub.flushLayout("studio", "mobile", 0, {});
  assert.equal(writes.length, 1);
  const [write] = writes;
  assert.equal(write.keepalive, true);
  assert.equal(write.path, "/api/v1/dashboards/studio/layout/desktop");
  assert.equal(write.headers["X-Orqella-Session-Revision"], "1".repeat(64));
  assert.deepEqual(JSON.parse(write.body), { revision: 7, layout: { columns: 4 } });
});

test("files bound range, count and consumer wait; cancellation never discloses a ticket", async t => {
  let reply, request;
  const hub = await connected(t, (path, options) => {
    request = { path, ...options };
    return reply;
  });
  const chunks = [];
  const read = options => call(hub, "nodes.download", {
    params: { node: "peer", id: "private", filename: "a b" }, limit: 3,
    onChunk: value => chunks.push(...value), ...options,
  });
  const part = () => new Response(new Uint8Array([1, 255]), {
    status: 206, headers: { "content-range": "bytes 3-4/6" },
  });
  reply = part();
  const result = await read({ range: { start: 3, end: 4 } });
  assert.equal(request.headers.Range, "bytes=3-4");
  assert.equal(request.path, "/api/v1/nodes/peer/downloads/private/a%20b");
  assert.deepEqual(chunks, [1, 255]);
  assert.equal(result.size, 2);
  reply = part();
  await assert.rejects(read({ range: { start: 2 } }), { code: "invalid_response" });
  reply = new Response("private", { status: 401 });
  await assert.rejects(read(), e => e.status === 401 && !e.message.includes("private") && !e.details);
  assert.equal(hub.state.phase, "authorized");
  reply = new Response("private");
  await assert.rejects(read(), { code: "size" });
  reply = new Response("ok");
  await assert.rejects(read({ onChunk() { throw new Error("private"); } }), { code: "sink" });
  reply = new Response("ok");
  await assert.rejects(read({ timeoutMs: 30, onChunk: () => new Promise(() => {}) }), { code: "timeout" });
  const started = Promise.withResolvers();
  let cancelled = false;
  reply = new Response(new ReadableStream({
    start(ctrl) { ctrl.enqueue(new Uint8Array([1])); },
    cancel() { cancelled = true; },
  }));
  const blocked = read({ onChunk() { started.resolve(); } });
  await started.promise;
  hub.close();
  await assert.rejects(blocked, { code: "cancelled" });
  assert.equal(cancelled, true);
  assert.deepEqual(chunks, [1, 255]);
});

test("machine cursors discard obsolete generations without retiring independent views", async t => {
  const delayed = Promise.withResolvers();
  let first = true;
  const hub = await connected(t, path => {
    if (path.endsWith("/nodes")) return Response.json([{ id: "local", name: "Desk", online: true }, { id: "peer", name: "Desk", online: true }]);
    if (first) { first = false; return delayed.promise; }
    return Response.json([{ id: "demo", remote_node: path.includes("/peer/") ? "peer" : undefined }]);
  });
  assert.deepEqual(machineLabels(await hub.nodes()).map(n => n.label), ["Desk · local", "Desk · peer"]);
  assert.throws(() => machineLabels(Array(2).fill({ id: "local", name: "Desk", online: true })), { code: "invalid_response" });
  const a = createInventory(hub), b = createInventory(hub);
  const old = a.select("peer");
  const cancelled = assert.rejects(old, { code: "cancelled" });
  const [local, peer] = await Promise.all([a.select("local"), b.select("peer")]);
  delayed.resolve(Response.json([]));
  await cancelled;
  assert.equal(local.generation, 2);
  assert.equal(peer.generation, 1);
  assert.equal(peer.modules[0].remote_node, "peer");
  await a.select("peer");
  assert.equal(local.signal.aborted, true);
  a.close();
  assert.equal(peer.signal.aborted, false);
  await assert.rejects(a.select("local"), { code: "closed" });
  await assert.rejects(b.select("wrong"), { code: "invalid_response" });
  const current = await b.select("local");
  hub.close();
  assert.equal(current.signal.aborted, true);
});
