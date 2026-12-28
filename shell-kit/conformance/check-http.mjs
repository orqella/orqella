// Run from a verified extraction. The runner and the validator never save
// credentials, responses, fixture paths or logs from the disposable machines.
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { once } from "node:events";
import { createServer } from "node:http";
import { existsSync } from "node:fs";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { machine } from "./fleet.mjs";

test("OpenAPI: validate emitted examples and live local/peer exchanges", async t => {
  let file = fileURLToPath(new URL("../contracts/openapi.json", import.meta.url));
  if (!existsSync(file)) {
    const out = await mkdtemp(join(tmpdir(), "orqella-contract-"));
    t.after(() => rm(out, { recursive: true, force: true }));
    execFileSync(process.execPath, [fileURLToPath(new URL("../../contracts/shell/compile.mjs", import.meta.url)), out]);
    file = join(out, "openapi.json");
  }
  const spec = JSON.parse(await readFile(file));
  const distribution = {};
  for (const name of ["bundle", "feed", "update"]) {
    distribution[name] = JSON.parse(await readFile(join(dirname(file), `${name}.schema.json`)));
  }
  const operations = new Map();
  const captures = [];
  const json = "application/json";
  for (const [path, verbs] of Object.entries(spec.paths)) {
    for (const [method, op] of Object.entries(verbs)) {
      operations.set(op.operationId, { method, path });
      for (const [part, section] of [["body", op.requestBody], ...Object.entries(op.responses)]) {
        const representation = section?.content?.[json];
        for (const item of Object.values(representation?.examples ?? {})) {
          captures.push([op.operationId, part, json, true, item.value]);
        }
        for (const item of representation?.["x-invalid-examples"] ?? []) {
          captures.push([op.operationId, part, json, false, item]);
        }
      }
    }
  }
  const peer = await machine(t, { machineId: "peer" });
  let respond;
  const old = createServer((request, response) => {
    if (request.url.startsWith("/api/v1/peer/modules")) return respond(response);
    response.writeHead(404).end();
  });
  old.listen(0, "127.0.0.1");
  await once(old, "listening");
  t.after(() => { old.close(); old.closeAllConnections(); });
  const hub = await machine(t, { peer, apps: true, instances: true, machineId: "hub", routes: [`[[peers]]
id = "legacy"
name = "Legacy"
transport = "direct"
url = "http://127.0.0.1:${old.address().port}"
token = "fixture"`] });
  const headers = { "X-Orqella": "1" };
  async function sample(id, { params = {}, body, status = 200, approval = {}, code } = {}) {
    const { path, method } = operations.get(id);
    const route = path.replace(/\{(\w+)\}/g, (_, key) => encodeURIComponent(params[key] ?? "sample"));
    const binary = body instanceof Uint8Array;
    const content = body === undefined ? {} : { "Content-Type": binary ? "application/gzip" : json };
    const result = await fetch(hub.origin + route, {
      method, headers: { ...headers, ...content, ...approval }, body: binary ? body : JSON.stringify(body),
      redirect: "error", signal: AbortSignal.timeout(10000),
    });
    assert.equal(result.status, status, `${id} expected ${status}, got ${result.status}`);
    const mime = result.headers.get("content-type")?.split(";")[0];
    const value = mime === json ? await result.json() : await result.text();
    if (code) assert.equal(result.headers.get("X-Orqella-Error") ?? value?.code, code, id);
    if (body !== undefined && !binary && status !== 428) captures.push([id, "body", json, true, body]);
    captures.push([id, String(status), mime, true, value]);
    return value;
  }
  await sample("session.status");
  await sample("hub.info", { status: 401 });
  const proof = (await readFile(join(hub.home, "data/bootstrap.token"), "utf8")).trim();
  const unlocked = await fetch(hub.origin + "/__orqella/bootstrap", {
    method: "POST", headers: { ...headers, "X-Orqella-Bootstrap": proof }, redirect: "error",
  });
  assert.equal(unlocked.status, 200);
  headers.Cookie = unlocked.headers.get("set-cookie").split(";")[0];
  headers["X-Orqella-Session-Revision"] = (await sample("session.status")).session_revision;
  const features = (await sample("hub.info")).platform.local.features;
  if (features.includes("private.enrollment")) {
    const initial = await sample("private.network");
    const urls = ["turns:relay.example:5349?transport=tcp"];
    await sample("private.saveNetwork", { body: { port: initial.port, relay_only: true,
      ice_servers: [{ urls, username: "fixture", credential: "fixture" }] } });
    const settings = await sample("private.network");
    assert.deepEqual(Object.keys(settings).sort(), ["helper", "port", "relay_only", "urls"]);
    assert.deepEqual(settings.urls, urls);
    assert.equal(settings.relay_only, true);
    await sample("private.saveNetwork", { body: { port: initial.port } });
    assert.deepEqual((await sample("private.network")).urls, []);
  }
  for (const id of ["config.get", "products.list", "shell.status", "daemon.status",
    "nodes.list", "peers.list", "services.list", "modules.detail", "modules.list", "builds.list",
    "themes.status", "history.list", "recents.list", "pairing.list", "keys.list", "audit.list",
    "tailnet.status", "tailnet.peers", "directories.list", "system.get", "daemon.fleet", "shell.fleet"]) {
    await sample(id);
  }
  await sample("nodes.capabilities", { params: { node: "unknown" }, status: 404 });
  const [source] = await sample("nodes.modules", { params: { node: "local" } });
  const { members } = await sample("instances.resolve", { body: {
    action: "pick", node: "local", module: source.id, instance: source.instance_id, grants: source.grant_ids,
  } });
  const groupTarget = { machine: "hub", module: source.id };
  const review = await sample("instances.access", { body: { ...groupTarget, action: "review" } });
  assert.deepEqual(review.members, members);
  const { group, revision: groupRevision } = await sample("instances.access", { body: {
    ...groupTarget, action: "save", members: { local: members[0].receipt },
  } });
  for (const action of ["restore", "delete"]) {
    await sample("instances.access", { body: { ...groupTarget, action, group, revision: groupRevision } });
  }
  const legacy = { params: { node: "legacy" } };
  assert.equal((await sample("nodes.capabilities", legacy)).state, "unknown");
  const entry = { id: "sample", name: "Legacy", version: "1", surface: "new-surface", enabled: true,
    permissions: [], granted_permissions: [], pending_permissions: [], config_schema: { fields: [] }, config: {},
    remote_node: "other", ws_token: "not-for-the-hub", private_field: true };
  respond = response => response.end(JSON.stringify([entry]));
  const [projected] = await sample("nodes.modules", legacy);
  assert.equal(projected.remote_node, "legacy");
  assert.equal(projected.surface, "new-surface");
  assert.ok(!Object.hasOwn(projected, "permission_revision") && !Object.hasOwn(projected, "private_field"));
  assert.notEqual(projected.ws_token, entry.ws_token);
  for (const data of ["[", JSON.stringify([entry, entry]), JSON.stringify([entry, null]), "{}"]) {
    respond = response => response.end(data);
    await sample("nodes.modules", { ...legacy, status: 502, code: "invalid_target_response" });
  }
  const rpc = { ...legacy, body: { method: "module.info" } };
  respond = response => response.end('{"ok":true}');
  await sample("nodes.rpc", { ...rpc, status: 502, code: "invalid_target_response" });
  for (const code of [undefined, "unauthorized", "network", { private: true }]) {
    respond = response => response.end(JSON.stringify({ ok: false, error: "denied", extra: "private", code }));
    assert.deepEqual(await sample("nodes.rpc", rpc), { ok: false, error: "denied" });
  }
  respond = response => response.writeHead(403, { "X-Orqella-Error": "access_revoked" })
    .end('{"ok":false,"code":"grant_required","error":"denied","result":"private"}');
  assert.deepEqual(await sample("nodes.rpc", { ...rpc, status: 403 }),
    { ok: false, error: "denied", code: "access_revoked" });
  respond = response => response.writeHead(503).end('{"ok":false,"code":"unauthorized","error":"private"}');
  assert.ok(!(await sample("nodes.rpc", { ...rpc, status: 502, code: "target_failure" })).includes("private"));
  respond = response => response.writeHead(401).end("not for display");
  for (const [id, request] of [["nodes.modules", legacy], ["nodes.rpc", rpc], ["nodes.lifecycle", { ...legacy, body: { action: "history" } }]]) {
    const text = await sample(id, { ...request, status: 502, code: "target_unauthorized" });
    assert.ok(!text.includes("not for display"));
  }
  respond = response => response.writeHead(404).end();
  await sample("nodes.modules", { ...legacy, status: 502, code: "unsupported" });
  respond = () => {};
  await sample("nodes.modules", { ...legacy, status: 502, code: "target_timeout" });
  assert.equal((await sample("session.status")).privileged, true);
  const { theme_revision } = await sample("themes.status");
  const selection = { theme: "daybreak", theme_revision };
  await sample("config.theme", { body: selection });
  await sample("config.theme", { body: selection, status: 409, code: "stale_revision" });
  await sample("config.theme", { body: { theme: "signal" }, status: 428 });
  await sample("themes.generate", { body: { prompt: "fixture" }, status: 428 });
  const { agent } = await sample("config.get");
  const settings = { revision: agent.revision, changes: { timeout_secs: 81 } };
  await sample("config.agentEdit", { body: settings });
  await sample("config.agentEdit", { body: settings, status: 409 });
  await sample("config.audit", { body: { enabled: true } });
  await sample("pairing.start");
  await sample("pairing.revoke", { body: { machine_id: "unknown" }, status: 428 });
  const missing = { node: "missing", review: "a".repeat(64) };
  for (const kind of ["shell", "daemon"]) {
    await sample(`${kind}.applyFleet`, { body: { targets: [missing] } });
  }
  for (const node of ["local", "peer"]) {
    const params = { node };
    await sample("nodes.capabilities", { params });
    const [installed] = await sample("nodes.modules", { params });
    await sample("nodes.workshopInfo", { params });
    await sample("nodes.system", { params });
    await sample("nodes.builds", { params });
    await sample("nodes.directories", { params });
    await sample("nodes.rpc", { params, body: { method: "module.info" } });
    await sample("nodes.rpc", { params, body: { method: "storage.get" }, status: 403, code: "grant_required" });
    await sample("nodes.rpc", { params, body: { method: "future.method" }, status: 403, code: "unsupported" });
    await sample("nodes.lifecycle", { params, body: { action: "history" } });
    const preview = await sample("nodes.lifecycle", { params, body: {
      action: "install", preview: true, path: join(node === "local" ? hub.home : peer.home, "sample"),
    } });
    assert.equal(preview.plan.id, "sample");
    await sample("nodes.permissions.reviewed", { params, body: {
      permission_revision: installed.permission_revision, permissions: [],
    } });
    const body = { config_revision: installed.config_revision, changes: { compact: false } };
    await sample("nodes.config.checked", { params, body });
    await sample("nodes.config.checked", { params, body, status: 409, code: "stale_revision" });
    await sample("nodes.config", { params, body: { values: {} }, status: 428 });
  }
  const original = await sample("dashboards.list");
  const edit = { revision: original.revision, dashboards: [{ id: "probe", name: "Probe" }] };
  await sample("dashboards.save", { body: edit });
  const conflict = await sample("dashboards.save", { body: edit, status: 409, code: "stale_revision" });
  assert.ok(conflict.details.revision > original.revision);
  const workspace = await sample("dashboards.layout", {
    params: { id: "probe", profile: "mobile" }, body: { revision: 0, layout: { order: ["peer:sample", "sample"] } },
  });
  await sample("dashboards.sync", { params: { id: "probe" }, body: { revision: workspace.revision } });
  const fleet = await sample("dashboards.syncFleet", { params: { id: "probe" }, body: { revision: workspace.revision } });
  assert.equal(fleet.peers.find(p => p.id === "peer").ok, true);
  assert.equal(fleet.peers.find(p => p.id === "legacy").ok, false);
  const pins = await sample("pins.list");
  const key = "peer\0sample";
  await sample("pins.save", { body: { changes: { [key]: 1 }, expected: { [key]: pins.revision } } });
  await sample("recents.record", { body: { kind: "module", id: "sample", node: "peer" } });
  await sample("recents.clear");
  await sample("apps.access", { body: { host: "demo.orqella.localhost", mount: "demo", node: "local" } });
  hub.shell("init", "sample-product", "--id", "org.example.probe", "--name", "Probe");
  const descriptor = join(hub.home, "sample-product/shell.json");
  const product = JSON.parse(await readFile(descriptor));
  product.product.clients.push("connect");
  product.product.profiles.push("connect-shared-origin");
  await writeFile(descriptor, JSON.stringify(product));
  const { tree_sha256 } = JSON.parse(hub.shell("inspect", "sample-product"));
  const report = { suite: 1, tree_sha256, product_id: product.product.id, version: product.version,
    status: "passed", checks: ["startup", "tab-binding", "recovery", "reconnect"] };
  await writeFile(join(hub.home, "report.json"), JSON.stringify(report));
  hub.shell("pack", "sample-product", "--connect-report", "report.json");
  const body = await readFile(join(hub.home, "sample-product/dist/orqella-shell-0.1.0.tar.gz"));
  const before = await sample("products.list");
  const preview = await sample("products.package", { body });
  distribution.bundle.examples = [preview.manifest];
  distribution.bundle["x-invalid-examples"] = [{ ...preview.manifest, schema: 1 }, { ...preview.manifest, assets: [] },
    { ...preview.manifest, connect_report: { ...report, suite: 0 } },
    { ...preview.manifest, connect_report: { ...report, checks: ["bad check"] } }];
  assert.equal(preview.installed, false);
  assert.equal(preview.connect_attested, true);
  assert.deepEqual(preview.manifest.connect_report, report);
  assert.equal(preview.manifest.product.id, "org.example.probe");
  const approval = { "X-Orqella-Revision": before.revision, "X-Orqella-Approve": preview.digest };
  await sample("products.package", { body, status: 400, code: "stale_digest", approval: { ...approval, "X-Orqella-Approve": "0".repeat(64) } });
  await sample("products.package", { body, status: 400, code: "review_required", approval: { "X-Orqella-Approve": preview.digest } });
  await sample("products.package", { body, status: 400, code: "review_required", approval });
  await sample("products.package", { body, status: 400, code: "review_required",
    approval: { ...approval, "X-Orqella-Reviewed-Connect": "0".repeat(64) } });
  approval["X-Orqella-Reviewed-Connect"] = report.tree_sha256;
  assert.equal((await sample("products.list")).revision, before.revision);
  const installed = await sample("products.package", { body, approval });
  assert.ok(installed.installed && installed.digest === preview.digest);
  await sample("products.package", { body, status: 400, code: "stale_revision", approval });
  const { revision, products } = await sample("products.list");
  await sample("products.change", { body: { revision, change: { action: "select", key: products[0].key } } });
  await sample("shell.status");
  await sample("hub.info");
  const result = spawnSync("python3", [fileURLToPath(new URL("./check-http.py", import.meta.url))], {
    input: JSON.stringify([spec, captures, distribution]), encoding: "utf8", timeout: 30000,
  });
  assert.equal(result.status, 0, result.stderr);
  t.diagnostic(`${operations.size} operation descriptions, ${captures.length} exchanges and examples`);
});
