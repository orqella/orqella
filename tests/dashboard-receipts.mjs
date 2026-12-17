// Exercise the extracted public client against disposable daemons. Lose only
// the receipt, after the real server has finished writing the response.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, rename, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { pathToFileURL } from "node:url";

const kit = pathToFileURL(join(process.env.ORQELLA_SHELL_KIT, "kit.js"));
const { createSession, HubError } = await import(kit);
const { call } = await import(new URL("contracts/client.js", kit));
const { buildAgent, catalogFixture, daemon, machine } = await import(new URL("conformance/fleet.mjs", kit));
const { buildWorkshop, completeOnboarding, connectPairing, directStatus, installOpenCode, moduleAdmin, pairedDevices, revokePairing, saveBuildAgent,
  saveModuleSettings, setAudit, startPairing, themeAdmin, updateAdmin } = await import(new URL("admin.js", kit));

async function client(t, fixture) {
  const proof = (await readFile(join(fixture.home, "data/bootstrap.token"), "utf8")).trim();
  const session = await fetch(fixture.origin + "/__orqella/bootstrap", {
    method: "POST", headers: { "X-Orqella": "1", "X-Orqella-Bootstrap": proof },
  });
  assert.equal(session.status, 200);
  const cookie = session.headers.get("set-cookie").split(";")[0];
  await session.body.cancel();
  const wire = (path, options = {}) => fetch(fixture.origin + path, {
    ...options, headers: { ...options.headers, "X-Orqella": "1", cookie },
  });
  const writes = [];
  let drop;
  const hub = createSession({
    host: { location: new URL(fixture.origin) },
    async transport(path, options) {
      if (options.method !== "GET") writes.push(path);
      const response = await wire(path, options);
      if (drop === path && options.method !== "GET" && response.ok) {
        await response.arrayBuffer();
        drop = undefined;
        throw new HubError("timeout", "Fixture lost the receipt");
      }
      return response;
    },
  });
  t.after(() => hub.close());
  assert.equal((await hub.connect()).phase, "authorized");
  return {
    hub,
    wire,
    writes,
    async read(path) {
      const response = await wire("/api/v1/" + path);
      assert.equal(response.status, 200, path);
      return response.json();
    },
    async lose(path, operation, code = "timeout", phase = "authorized") {
      const before = writes.length;
      drop = "/api/v1/" + path;
      await assert.rejects(operation(), { code });
      assert.equal(drop, undefined, `no successful commit at ${path}`);
      assert.equal((await hub.check()).phase, phase);
      assert.deepEqual(writes.slice(before), ["/api/v1/" + path], "no replay after session verification");
    },
  };
}

test("every documented dashboard operation rejects expired sessions and stale tabs", async t => {
  const { paths } = JSON.parse(await readFile(new URL("contracts/openapi.json", kit)));
  const fixture = await machine(t, { serve: true, buildAgent });
  const first = await client(t, fixture);
  const revision = (await (await first.wire("/__orqella/session")).json()).session_revision;
  assert.match(revision, /^[0-9a-f]{64}$/);
  await fixture.restart();
  const replacement = await client(t, fixture);
  const checked = new Set();
  for (const [path, verbs] of Object.entries(paths)) {
    for (const [method, op] of Object.entries(verbs)) {
      if (op.operationId === "session.status") continue;
      assert.deepEqual(op.security, [{ dashboard: [] }], op.operationId);
      const route = path.replace(/\{\w+\}/g, "sample");
      const expired = await first.wire(route, { method, redirect: "error" });
      assert.equal(expired.status, 401, op.operationId);
      await expired.body?.cancel();
      // Simulate a tab left open when another tab signs into the new daemon.
      const stale = await replacement.wire(route, {
        method, redirect: "error", headers: { "X-Orqella-Session-Revision": revision },
      });
      assert.equal(stale.status, 401, op.operationId);
      assert.equal(stale.headers.get("X-Orqella-Error"), "session_changed", op.operationId);
      await stale.body?.cancel();
      checked.add(op.operationId);
    }
  }
  assert.ok(checked.has("hub.info") && checked.has("pairing.revoke") && checked.has("nodes.workshop"));
  assert.equal((await replacement.hub.check()).phase, "authorized");
  t.diagnostic(`${checked.size} dashboard operations checked with both session mismatches`);
});

test("lost dashboard receipts: reconcile install and selection, then retire only the revoked session", async t => {
  const fixture = await machine(t);
  const owner = await client(t, fixture);
  const observer = await client(t, fixture);
  await setAudit(owner.hub, true);
  const initial = await call(owner.hub, "products.list");
  assert.deepEqual(initial.products, []);
  fixture.shell("init", "demo", "--id", "org.example.receipt", "--name", "Receipt");
  fixture.shell("pack", "demo");
  const body = await readFile(join(fixture.home, "demo/dist/orqella-shell-0.1.0.tar.gz"));
  const preview = await call(owner.hub, "products.package", { body });
  assert.equal(preview.installed, false);
  const review = { digest: preview.digest, revision: initial.revision };
  const install = signal => call(owner.hub, "products.package", { body, review, signal });
  const before = owner.writes.length;
  await assert.rejects(install(AbortSignal.abort()), { code: "cancelled" });
  assert.equal(owner.writes.length, before);
  assert.equal((await observer.read("shell/products")).revision, initial.revision);

  await owner.lose("shell/package", install);
  const installed = await observer.read("shell/products");
  assert.equal(installed.default, "embedded");
  assert.equal(installed.products.length, 1);
  const [{ key, releases }] = installed.products;
  assert.equal(releases.length, 1);
  assert.equal(releases[0].digest, preview.manifest.tree_sha256);
  assert.equal(releases[0].approved, true);
  await assert.rejects(install(), { code: "stale_revision" });
  const change = (revision, action) => call(owner.hub, "products.change", {
    body: { revision, change: { action, key } },
  });
  await owner.lose("shell/products", () => change(installed.revision, "select"));
  const selected = await observer.read("shell/products");
  assert.equal(selected.default, key);
  await assert.rejects(change(installed.revision, "revoke"), { code: "stale_revision" });

  // Only the owner loaded this release. After self-revocation the independent
  // observer must still be able to confirm what committed.
  const document = await owner.wire(`/__orqella/ui/${key}~${selected.revision}`);
  assert.equal(document.status, 200);
  assert.ok((await document.text()).includes(releases[0].generation));
  await owner.lose("shell/products", () => change(selected.revision, "revoke"), "timeout", "locked");
  const denied = await owner.wire("/api/v1/shell/products");
  assert.equal(denied.status, 401);
  await denied.body?.cancel();
  const revoked = await call(observer.hub, "products.list");
  assert.equal(revoked.default, "embedded");
  assert.equal(revoked.products[0].revoked, true);
  assert.equal(revoked.products[0].releases[0].approved, false);
  await fixture.restart();
  const fresh = await client(t, fixture);
  const durable = await fresh.read("shell/products");
  assert.equal(durable.revision, revoked.revision);
  assert.equal(durable.default, "embedded");
  assert.deepEqual(durable.products, revoked.products);
  const { events } = await fresh.read("audit");
  assert.deepEqual(events.filter(e => e.action === "shell.install.local").map(e => e.detail.digest), [preview.digest]);
  assert.deepEqual(events.filter(e => e.action === "shell.change").map(e => e.detail.revision).sort(),
    [selected.revision, revoked.revision].sort());
});

test("lost setup receipt preserves a concurrent Build choice and does not restart the service twice",
  { skip: process.platform === "win32", timeout: 15000 }, async t => {
    // Use an already-present stub, so the real integration route never needs
    // to download a tool or touch the operator's service. Pause service start
    // while another dashboard saves a different Build agent.
    const bin = await mkdtemp(join(tmpdir(), "orqella-setup-"));
    t.after(() => rm(bin, { recursive: true, force: true }));
    const starts = [];
    const gate = createServer((req, res) => {
      starts.push(req.url);
      if (starts.length > 1) res.end();
    });
    gate.listen(0, "127.0.0.1");
    await once(gate, "listening");
    t.after(() => { gate.closeAllConnections(); gate.close(); });
    await writeFile(join(bin, "opencode"), `#!${process.execPath}
      const args = process.argv.slice(2).join("/");
      fetch("http://127.0.0.1:${gate.address().port}/" + args).then(r => r.text());
    `, { mode: 0o700 });
    const path = process.env.PATH;
    let fixture;
    try {
      process.env.PATH = bin;
      fixture = await machine(t, { fresh: true });
    } finally {
      process.env.PATH = path;
    }
    const { hub, writes, lose } = await client(t, fixture);
    const editor = await client(t, fixture);
    const initial = (await editor.read("info")).config;
    assert.deepEqual(initial.proxy, []);
    await setAudit(hub, true);
    const before = writes.length;
    await assert.rejects(installOpenCode(hub, AbortSignal.abort()), { code: "cancelled" });
    assert.equal(writes.length, before);
    const starting = once(gate, "request", { signal: AbortSignal.timeout(5000) });
    const lost = lose("setup/opencode", () => installOpenCode(hub));
    const [, response] = await Promise.race([starting, lost.then(() => assert.fail("setup bypassed fixture"))]);
    let saved;
    try {
      saved = await saveBuildAgent(editor.hub, initial.agent, {
        preset: "custom", command: process.execPath, args: ["--version"],
      });
    } finally {
      response.end();
      await lost;
    }
    await assert.rejects(saveBuildAgent(editor.hub, initial.agent, { timeout_secs: 60 }), { status: 409 });
    async function verify(read) {
      const { config, onboarding } = await read("info");
      const { revision, ...choice } = config.agent;
      assert.deepEqual({ ...choice, revision: saved.agent.revision }, saved.agent);
      assert.equal(onboarding.completed, false);
      assert.deepEqual(config.proxy.map(mount => mount.host), ["opencode.orqella.localhost"]);
      assert.deepEqual(await read("modules"), []);
      const events = (await read("audit")).events.filter(event => event.action === "setup.opencode");
      assert.equal(events.length, 1);
      assert.equal(events[0].detail.installed, true);
      assert.deepEqual(starts, ["/service/start"]);
      return revision;
    }
    assert.equal(await verify(editor.read), saved.agent.revision);
    await fixture.restart();
    await assert.rejects(installOpenCode(hub), { status: 401 });
    // Build editor revisions are per boot, even when the choice survives.
    const fresh = await client(t, fixture);
    assert.notEqual(await verify(fresh.read), saved.agent.revision);
    await assert.rejects(saveBuildAgent(fresh.hub, saved.agent, { timeout_secs: 60 }), { status: 409 });
  });

test("Direct: lost enable and disable receipts do not imply that the dashboard is serving", async t => {
  // The fixture's private Tailscale stub runs without any Serve forwarding.
  const source = await machine(t, { serve: true });
  const { hub, writes, read, lose } = await client(t, source);
  const initial = await directStatus(hub);
  assert.equal(initial.running, true);
  assert.equal(initial.enabled, true);
  assert.equal(initial.serving, false);
  const before = writes.length;
  await assert.rejects(directStatus(hub, "toggle"), { code: "field" });
  await assert.rejects(directStatus(hub, "disable", AbortSignal.abort()), { code: "cancelled" });
  assert.equal(writes.length, before);
  for (const action of ["disable", "enable"]) {
    await lose(`tailnet/${action}`, () => directStatus(hub, action));
    const observed = await read("tailnet");
    assert.equal(observed.enabled, action === "enable");
    assert.equal((await directStatus(hub)).serving, false);
  }
  await source.restart();
  await assert.rejects(directStatus(hub, "disable"), { status: 401 });
  const fresh = await client(t, source);
  const restored = await directStatus(fresh.hub);
  assert.equal(restored.enabled, true);
  assert.equal(restored.serve_configured, false);
  assert.equal(restored.serving, false);
});

test("lost peer install, grant and removal receipts reconcile on the destination without replay", async t => {
  const peer = await machine(t, { fresh: true, permissions: ["app.open"] });
  const source = await machine(t, { peer });
  const studio = await client(t, peer);
  const { hub, writes, lose } = await client(t, source);
  const remote = moduleAdmin(hub, "peer");
  const root = "nodes/peer/modules";
  const target = hub.target("peer");
  const inventory = () => studio.read("modules");
  assert.deepEqual(await remote.inventory(), []);
  await studio.lose("onboarding/complete", () => completeOnboarding(studio.hub));
  assert.equal((await studio.read("info")).onboarding.completed, true);

  const plan = await remote.preview({ action: "install", path: join(peer.home, "sample") });
  const before = writes.length;
  await assert.rejects(plan.apply({ signal: AbortSignal.abort() }), { name: "AbortError" });
  assert.equal(writes.length, before);
  assert.deepEqual(await inventory(), []);
  await lose(`${root}/lifecycle`, () => plan.apply(), "unconfirmed");
  await assert.rejects(plan.apply(), { code: "stale" });
  assert.equal(writes.length, before + 1);
  const [installed] = await inventory();
  assert.equal(installed.id, "sample");
  assert.deepEqual(installed.pending_permissions, ["app.open"]);
  const grant = permissions => target.savePermissions("sample", {
    permissions, permission_revision: installed.permission_revision,
  });
  await lose(`${root}/sample/permissions/reviewed`, () => grant(["app.open"]));
  await assert.rejects(grant([]), { status: 409 });
  assert.deepEqual((await inventory())[0].granted_permissions, ["app.open"]);
  await lose(`${root}/sample/disable`, () => remote.setEnabled("sample", false), "unconfirmed");
  assert.equal((await inventory())[0].enabled, false);
  const local = await hub.target("local").detail("sample");
  assert.equal(local.enabled, true);
  assert.deepEqual(local.granted_permissions, []);

  await peer.restart();
  const [restored] = await remote.inventory();
  assert.equal(restored.enabled, false);
  assert.deepEqual(restored.granted_permissions, ["app.open"]);
  await lose(`${root}/lifecycle`, () => remote.remove(restored), "unconfirmed");
  const reopened = await client(t, peer);
  assert.deepEqual(await reopened.read("modules"), []);
  assert.equal((await reopened.read("info")).onboarding.completed, true);
  assert.equal((await hub.target("local").detail("sample")).instance_id, local.instance_id);
  await assert.rejects(studio.hub.request("/api/v1/modules"), { status: 401 });
  assert.equal(studio.hub.state.phase, "locked");
  assert.equal(hub.state.phase, "authorized");
});

test("catalog: a stale local review and a lost peer update receipt keep independent versions", async t => {
  const { peer, indexUrl, publish } = await catalogFixture(t);
  const source = await machine(t, { peer, indexUrl });
  const { hub, lose, writes } = await client(t, source);
  const studio = await client(t, peer);
  await setAudit(studio.hub, true);
  const local = moduleAdmin(hub, "local");
  const remote = moduleAdmin(hub, "peer");
  const widget = async admin => (await admin.inventory()).find(row => row.id === "widget");
  await publish("1.0.0");
  for (const admin of [local, remote]) {
    const install = await admin.preview({ action: "install", index_id: "widget", index_version: "1.0.0" });
    await install.apply();
    assert.equal((await widget(admin)).version, "1.0.0");
  }
  await publish("2.0.0");
  const request = { action: "update", id: "widget", index_version: "2.0.0" };
  const here = await local.preview(request);
  const there = await remote.preview(request);
  assert.ok(here.bulkEligible && there.bulkEligible);
  const edit = join(source.home, "data/modules/widget/index.html");
  await writeFile(edit, "local edit");
  const before = writes.length;
  await assert.rejects(there.apply({ signal: AbortSignal.abort() }), { name: "AbortError" });
  assert.equal(writes.length, before);
  await assert.rejects(here.apply(), { code: "stale_digest" });
  await lose("nodes/peer/modules/lifecycle", () => there.apply(), "unconfirmed");
  await assert.rejects(there.apply(), { code: "stale" });
  assert.deepEqual(writes.slice(before), ["/api/v1/nodes/local/modules/lifecycle", "/api/v1/nodes/peer/modules/lifecycle"]);
  await publish("3.0.0");
  await peer.restart();
  const reopened = await client(t, peer);
  const updates = (await reopened.read("audit")).events.filter(e => e.action === "module.update");
  assert.equal(updates.length, 1);
  assert.equal(updates[0].detail.digest, there.plan.digest);
  assert.equal(updates[0].detail.version, "2.0.0");
  assert.equal((await widget(remote)).version, "2.0.0");
  assert.equal((await remote.catalog()).modules[0].latest_version, "3.0.0");
  assert.deepEqual((await remote.history()).code.map(row => row.version), ["1.0.0"]);
  assert.equal((await widget(local)).version, "1.0.0");
  assert.equal((await local.preview(request)).bulkEligible, false);
  assert.equal(await readFile(edit, "utf8"), "local edit");
});

test("lost ZIP import, peer rollback and retained data receipts reconcile without moving the wrong copy", async t => {
  const peer = await machine(t, { permissions: ["storage", "app.open"] });
  const source = await machine(t, { peer });
  const studio = await client(t, peer);
  const office = await client(t, source);
  const local = moduleAdmin(studio.hub, "local");
  const remote = moduleAdmin(office.hub, "peer");
  const lifecycle = "nodes/peer/modules/lifecycle";
  const runtime = join(peer.home, "data/modules/sample/data");
  const storage = join(peer.home, "data/module-data/sample.json");
  async function seed(value) {
    await mkdir(runtime, { recursive: true });
    await mkdir(join(peer.home, "data/module-data"), { recursive: true });
    await writeFile(join(runtime, "state"), value);
    await writeFile(storage, JSON.stringify({ value }));
  }
  async function check(value) {
    assert.equal(await readFile(join(runtime, "state"), "utf8"), value);
    assert.deepEqual(JSON.parse(await readFile(storage)), { value });
  }
  await setAudit(studio.hub, true);
  const [untouched] = await office.read("modules");
  const [original] = await remote.inventory();
  await seed("original");
  const zip = await studio.wire(local.exportPath("sample"));
  assert.equal(zip.status, 200);
  const bytes = new Uint8Array(await zip.arrayBuffer());
  await remote.remove(original);
  const { code, retained } = await remote.history();
  assert.equal(code.length, 1);
  assert.equal(retained.length, 1);
  const saved = retained[0];
  const before = studio.writes.length;
  await assert.rejects(local.importZip(bytes, AbortSignal.abort()), { name: "AbortError" });
  await assert.rejects(local.importZip(new Uint8Array()), { code: "field" });
  await assert.rejects(remote.importZip(bytes), { code: "unsupported" });
  assert.equal(studio.writes.length, before);
  await studio.lose("modules/import", () => local.importZip(bytes), "unconfirmed");
  const [imported] = await remote.inventory();
  assert.match(imported.source, /^package:/);
  assert.deepEqual(imported.granted_permissions, []);
  await assert.rejects(readFile(storage), { code: "ENOENT" });
  await assert.rejects(readFile(join(runtime, "state")), { code: "ENOENT" });

  await seed("imported");
  const rollback = await remote.preview({ action: "restore", id: "sample", snapshot: code[0].snapshot });
  assert.equal(rollback.plan.source_changed, true);
  await office.lose(lifecycle, () => rollback.apply(), "unconfirmed");
  await assert.rejects(rollback.apply(), { code: "stale" });
  const [restored] = await studio.read("modules");
  assert.equal(restored.source, original.source);
  assert.deepEqual(restored.granted_permissions, []);
  const displaced = (await remote.history()).retained.find(row => row.source === imported.source);
  assert.ok(displaced);
  await seed("new");
  await assert.rejects(remote.restoreData(saved, original), { status: 400 });
  await assert.rejects(remote.restoreData(saved, restored, AbortSignal.abort()), { name: "AbortError" });
  await check("new");
  await office.lose(lifecycle, () => remote.restoreData(saved, restored), "unconfirmed");
  await check("original");
  const copies = (await local.history()).retained;
  assert.equal(copies.length, 2);
  assert.ok(!copies.some(row => row.snapshot === saved.snapshot));
  const kept = copies.find(row => row.snapshot !== displaced.snapshot);
  assert.equal(kept.source, restored.source);
  await assert.rejects(remote.deleteData(displaced, AbortSignal.abort()), { name: "AbortError" });
  await assert.rejects(remote.deleteData({ ...displaced, source: kept.source }), { status: 400 });
  await office.lose(lifecycle, () => remote.deleteData(displaced), "unconfirmed");
  await peer.restart();
  assert.deepEqual((await remote.history()).retained, [kept]);
  await check("original");
  const reopened = await client(t, peer);
  const events = (await reopened.read("audit")).events.filter(event => event.detail?.module === "sample");
  for (const action of ["module.import", "module.restore", "module.restore_data", "module.delete_data"]) {
    assert.equal(events.filter(event => event.action === action).length, 1, action);
  }
  const [current] = await remote.inventory();
  await remote.restoreData(kept, current);
  await check("new");
  assert.equal((await office.read("modules"))[0].instance_id, untouched.instance_id);
  assert.deepEqual((await moduleAdmin(office.hub, "local").history()).retained, []);
});

test("lost peer checkpoint and sidecar restart receipts reconcile against history and logs", async t => {
  const peer = await machine(t, { fresh: true });
  const source = await machine(t, { peer });
  const studio = await client(t, peer);
  await setAudit(studio.hub, true);
  const { hub, writes, lose } = await client(t, source);
  const remote = moduleAdmin(hub, "peer");
  const root = "nodes/peer/modules/sample";
  const [local] = await hub.target("local").modules();
  const path = join(peer.home, "sample");
  await writeFile(join(path, "module.toml"), `schema=1
id="sample"
name="Service"
version="1.0.0"
api_version="1"
entry="index.html"
permissions=["backend"]
[backend]
kind="sidecar"
command=${JSON.stringify([process.execPath, "server.cjs"])}
sandbox=false
ready_timeout_ms=3000
`);
  await writeFile(join(path, "server.cjs"), 'console.error("fixture startup failed"); process.exit(1);');
  await (await remote.preview({ action: "install", path })).apply();
  const [installed] = await remote.inventory();
  await assert.rejects(remote.restart("sample"), { status: 403 });
  await lose(`${root}/permissions/reviewed`, () => hub.target("peer").savePermissions("sample", {
    permissions: ["backend"], permission_revision: installed.permission_revision, sandbox_acknowledged: true,
  }));
  // A saved permission and a failed process start can both be true.
  assert.deepEqual((await studio.read("modules"))[0].granted_permissions, ["backend"]);
  assert.match(await remote.log("sample"), /fixture startup failed/);
  await remote.setEnabled("sample", false);
  await assert.rejects(remote.restart("sample"), { status: 409 });
  await writeFile(join(peer.home, "data/modules/sample/server.cjs"), `
    require("node:http").createServer((req, res) => res.end("ok"))
      .listen(Number(process.env.ORQELLA_MODULE_PORT), "127.0.0.1", () => console.log("ready", process.pid));
  `);
  const before = writes.length;
  await assert.rejects(remote.checkpoint("sample", "Cancelled", AbortSignal.abort()), { name: "AbortError" });
  assert.equal(writes.length, before);
  await lose(`${root}/checkpoint`, () => remote.checkpoint("sample", "Repair service"), "unconfirmed");
  const [repaired] = await studio.read("modules");
  assert.equal(repaired.git.dirty, false);
  assert.notEqual(repaired.git.commit, installed.git.commit);
  await remote.setEnabled("sample", true);
  const log = await remote.log("sample");
  assert.match(log, /ready \d+/);
  await lose(`${root}/sidecar/restart`, () => remote.restart("sample"), "unconfirmed");
  const next = await remote.log("sample");
  assert.match(next, /ready \d+/);
  assert.notEqual(next, log);
  await remote.setEnabled("sample", false);
  await peer.restart();
  const reopened = await client(t, peer);
  const [restored] = await reopened.read("modules");
  assert.equal(restored.git.commit, repaired.git.commit);
  assert.equal(restored.enabled, false);
  const events = (await reopened.read("audit")).events.filter(event => event.detail?.module === "sample");
  for (const action of ["module.checkpoint", "module.sidecar.restart"]) {
    assert.equal(events.filter(event => event.action === action).length, 1);
  }
  const [unchanged] = await hub.target("local").modules();
  assert.equal(unchanged.git.commit, local.git.commit);
  assert.equal(unchanged.enabled, true);
  assert.deepEqual(unchanged.granted_permissions, []);
});

test("lost receipts: reconcile settings, paired devices and a reviewed job without replay", async t => {
  const peer = await machine(t, { machineId: "studio" });
  const fixture = await machine(t, { buildAgent });
  const { hub, read, lose } = await client(t, fixture);
  const info = await read("info");
  await lose("config/audit", () => setAudit(hub, !info.config.audit.enabled));
  assert.equal((await read("info")).config.audit.enabled, !info.config.audit.enabled);
  const themes = themeAdmin(hub);
  const catalog = await themes.catalog();
  const other = catalog.themes.find(theme => theme.id !== catalog.selected).id;
  await lose("config/theme", () => themes.select(catalog, other), "unconfirmed");
  assert.equal((await read("info")).config.theme, other);
  await assert.rejects(themes.select(catalog, catalog.selected), { status: 409 });
  const timeout = info.config.agent.timeout_secs === 60 ? 90 : 60;
  await lose("config/agent/checked", () => saveBuildAgent(hub, info.config.agent, { timeout_secs: timeout }));
  assert.equal((await read("info")).config.agent.timeout_secs, timeout);
  const studio = await client(t, peer);
  assert.deepEqual(await pairedDevices(hub), []);
  const { code } = await startPairing(studio.hub);
  await lose("pairing/connect", () => connectPairing(hub, { code, target_url: peer.origin }));
  const devices = await pairedDevices(hub);
  assert.deepEqual(devices.map(device => device.machine_id), ["studio"]);
  const target = hub.target("studio");
  const [module] = await target.modules();
  const edit = () => saveModuleSettings(target, module, { caption: "On studio" });
  await lose("nodes/studio/modules/sample/config/checked", edit);
  assert.equal((await studio.read("modules"))[0].config.caption, "On studio");
  assert.equal((await read("modules"))[0].config.caption, "Probe");
  await assert.rejects(edit(), { status: 409 });
  await lose("pairing/revoke", () => revokePairing(hub, info, devices[0]));
  assert.equal((await read("pairing")).devices[0].revoked, true);
  const builds = buildWorkshop(hub, "local");
  assert.deepEqual(await builds.list(), []);
  await lose("nodes/local/build/workshop", () => builds.start({ prompt: "Create a fixture", review: true }), "unconfirmed");
  const jobs = await builds.list();
  assert.equal(jobs.length, 1);
  assert.equal(jobs[0].progress.review, true);
  await fixture.restart();
  await assert.rejects(hub.request("/api/v1/info"), { status: 401 });
  assert.equal(hub.state.phase, "locked");
  const reopened = await client(t, fixture);
  assert.deepEqual((await reopened.read("nodes/local/build")).map(job => job.id), [jobs[0].id]);
  assert.equal((await reopened.read("pairing")).devices[0].revoked, true);
  assert.equal((await reopened.read("info")).config.theme, other);
});

test("a lost theme generation receipt produces one theme and no replay across restart", async t => {
  const fixture = await machine(t, { buildAgent: `
    const fs = require("node:fs");
    fs.copyFileSync("base.css", "theme.css");
    fs.writeFileSync("theme.json", JSON.stringify({ name: "Evening sky", color_scheme: "dark" }));
  ` });
  const { hub, read, writes, lose } = await client(t, fixture);
  await setAudit(hub, true);
  const themes = themeAdmin(hub);
  const initial = await themes.catalog();
  assert.equal(initial.themes.filter(theme => theme.custom).length, 0);
  const before = writes.length;
  await assert.rejects(themes.generate(initial, " "), { code: "field" });
  await assert.rejects(themes.generate(initial, "Cancelled", AbortSignal.abort()), { name: "AbortError" });
  assert.equal(writes.length, before);
  await lose("config/theme/agent", () => themes.generate(initial, "Evening sky"), "unconfirmed");
  // The response body is gone. With audit enabled an independent reader
  // can match the generated ID and distinguish selection from publication.
  const events = async read => (await read("audit")).events.filter(event => event.action === "theme.agent");
  const accepted = await events(read);
  assert.equal(accepted.length, 1);
  const { job, theme } = accepted[0].detail;
  let result = await themes.status(job);
  for (let i = 0; i < 100 && ["queued", "running"].includes(result.status); i++) {
    await delay(50);
    result = await themes.status(job);
  }
  assert.deepEqual([result.status, result.themeId, result.selection], ["succeeded", theme, "applied"]);
  assert.equal((await read("config/theme")).theme, theme);
  await assert.rejects(themes.generate(initial, "Stale"), { status: 409 });
  await fixture.restart();
  await assert.rejects(themes.status(job), { status: 401 });
  const observer = await client(t, fixture);
  const restored = themeAdmin(observer.hub);
  const catalog = await restored.catalog();
  assert.equal(catalog.selected, theme);
  assert.deepEqual(catalog.themes.filter(item => item.custom).map(item => item.id), [theme]);
  assert.deepEqual(await restored.status(job), result);
  assert.deepEqual(await events(observer.read), accepted);
  assert.deepEqual(await buildWorkshop(observer.hub, "local").list(), []);
});

test("newer theme selection survives late publication and restart interrupts only the unfinished job", async t => {
  const fixture = await machine(t, { buildAgent: `
    const fs = require("node:fs");
    const job = require("node:path").basename(process.cwd());
    const parent = process.ppid;
    fs.appendFileSync(__dirname + "/started", job + "\\n");
    const timer = setInterval(() => {
      if (process.ppid !== parent || !fs.existsSync(__dirname)) process.exit(1);
      if (!fs.existsSync(__dirname + "/release-" + job)) return;
      clearInterval(timer);
      fs.copyFileSync("base.css", "theme.css");
    }, 25);
    setTimeout(() => process.exit(1), 15000).unref();
  ` });
  const { hub } = await client(t, fixture);
  const themes = themeAdmin(hub);
  const started = () => readFile(join(fixture.home, "started"), "utf8").catch(() => "");
  async function generate(catalog, prompt) {
    const job = await themes.generate(catalog, prompt);
    for (let i = 0; i < 100 && !(await started()).includes(job.id); i++) await delay(50);
    assert.equal((await themes.status(job.id)).status, "running");
    assert.ok((await started()).includes(job.id));
    return job;
  }
  const initial = await themes.catalog();
  const first = await generate(initial, "Late theme");
  const other = initial.themes.find(item => item.id !== initial.selected).id;
  const observer = themeAdmin((await client(t, fixture)).hub);
  await observer.select(await observer.catalog(), other);
  await writeFile(join(fixture.home, "release-" + first.id), "");
  let completed = await themes.status(first.id);
  for (let i = 0; i < 100 && completed.status === "running"; i++) {
    await delay(50);
    completed = await themes.status(first.id);
  }
  assert.deepEqual([completed.status, completed.selection], ["succeeded", "superseded"]);
  const next = await generate(await themes.catalog(), "Interrupted theme");
  await fixture.restart();
  const reopened = await client(t, fixture);
  const restored = themeAdmin(reopened.hub);
  const interrupted = await restored.status(next.id);
  assert.equal(interrupted.status, "interrupted");
  assert.equal(interrupted.selection, null);
  assert.match(interrupted.error, /theme picker/);
  assert.doesNotMatch(interrupted.error, /Recover result|module/);
  assert.deepEqual(await restored.status(first.id), completed);
  const catalog = await restored.catalog();
  assert.equal(catalog.selected, other);
  assert.deepEqual(catalog.themes.filter(item => item.custom).map(item => item.id), [first.themeId]);
  assert.deepEqual(await buildWorkshop(reopened.hub, "local").list(), []);
  assert.equal(await started(), first.id + "\n" + next.id + "\n");
});

test("failed revocation remains actionable until durable, without reopening the route", async t => {
  const source = await machine(t, { machineId: "office" });
  const peer = await machine(t, { machineId: "studio" });
  const { hub, read } = await client(t, source);
  const studio = await client(t, peer);
  const { code } = await startPairing(studio.hub);
  await connectPairing(hub, { code, target_url: peer.origin, source_url: source.origin });
  const info = await read("info");
  const [device] = await pairedDevices(hub);
  const remote = studio.hub.target("office");
  assert.equal((await remote.modules())[0].id, "sample");
  // Simulate an atomic replacement failure on the disposable hub only.
  const path = join(source.home, "data/paired-devices.json");
  await rename(path, path + ".held");
  try {
    await mkdir(path);
    await assert.rejects(revokePairing(hub, info, device), { status: 500 });
  } finally {
    await rm(path, { recursive: true });
    await rename(path + ".held", path);
  }
  await assert.rejects(remote.modules(), { code: "target_unauthorized" });
  await assert.rejects(hub.target("studio").modules(), { status: 502 });
  const [pending] = await pairedDevices(hub);
  assert.equal(pending.revoked, false, "do not report a permanent revocation before it is saved");
  assert.equal(pending.revocation_pending, "cleanup");
  await assert.rejects(revokePairing(hub, info, device), { status: 409 });
  await source.restart();
  const recovered = await client(t, source);
  await assert.rejects(remote.modules(), { code: "target_unauthorized" });
  const [retry] = await pairedDevices(recovered.hub);
  assert.equal(retry.revocation_pending, "cleanup");
  await revokePairing(recovered.hub, await recovered.read("info"), retry);
  await source.restart();
  const fresh = await client(t, source);
  assert.equal((await pairedDevices(fresh.hub))[0].revoked, true);
  await assert.rejects(fresh.hub.target("studio").probe(), { status: 404 });
  await assert.rejects(remote.modules(), { code: "target_unauthorized" });
});

function fixtureCli({ home }, ...args) {
  return execFileSync(daemon, args, { cwd: home, encoding: "utf8", timeout: 15000,
    env: { PATH: process.env.PATH, HOME: join(home, "user"), ORQELLA_HOME: home },
    stdio: ["ignore", "pipe", "pipe"] });
}

test("rotating a shared secret online and offline keeps both retired secrets out of restored access", async t => {
  const source = await machine(t, { machineId: "office" });
  const archive = join(source.home, "before.zip");
  const later = join(source.home, "later.zip");
  const manual = async () => {
    const config = await readFile(join(source.home, "config/config.toml"), "utf8");
    const secret = config.match(/^peer_token\s*=\s*"([^"]+)"/m)[1];
    return async () => {
      const response = await fetch(source.origin + "/api/v1/peer/ping", {
        headers: { "X-Orqella-Peer-Token": secret, "X-Orqella-Source-Machine": "manual" },
      });
      await response.body.cancel();
      return response.status;
    };
  };
  const original = await manual();
  assert.equal(await original(), 200);
  fixtureCli(source, "backup", "create", archive);
  assert.match(fixtureCli(source, "rotate-peer"), /peer secret rotated; revoked 0 paired device token\(s\)$/m);
  assert.equal(await original(), 401);
  const second = await manual();
  assert.equal(await second(), 200);
  await source.stop();
  fixtureCli(source, "backup", "create", later);
  assert.match(fixtureCli(source, "rotate-peer"), /in the saved store/);
  const current = await manual();
  for (const path of [later, archive, later]) {
    assert.match(fixtureCli(source, "backup", "restore", path, "--yes"), /retired shared secret was not restored/);
    await source.restart();
    assert.equal(await original(), 401);
    assert.equal(await second(), 401);
    assert.equal(await current(), 200);
    await source.stop();
  }
});

test("failed route cleanup remains blocked until reviewed; offline rotation survives backup restore", async t => {
  const source = await machine(t, { machineId: "office" });
  const peer = await machine(t, { machineId: "studio" });
  const { hub, read } = await client(t, source);
  const studio = await client(t, peer);
  const pair = async () => {
    const { code } = await startPairing(studio.hub);
    await connectPairing(hub, { code, target_url: peer.origin, source_url: source.origin });
    return (await pairedDevices(hub))[0];
  };
  const device = await pair();
  const remote = studio.hub.target("office");
  const info = await read("info");
  const config = join(source.home, "config/config.toml");
  await rename(config, config + ".held");
  try {
    await mkdir(config);
    await assert.rejects(revokePairing(hub, info, device), { status: 500 });
  } finally {
    await rm(config, { recursive: true });
    await rename(config + ".held", config);
  }
  const [pending] = await pairedDevices(hub);
  assert.equal(pending.revocation_pending, "cleanup");
  assert.throws(() => fixtureCli(source, "backup", "create", join(source.home, "pending.zip")),
    /Finish revoking paired devices/);
  await assert.rejects(remote.modules(), { code: "target_unauthorized" });
  await assert.rejects(hub.target("studio").modules(), { status: 502 });
  await revokePairing(hub, info, pending);
  await assert.rejects(hub.target("studio").probe(), { status: 404 });
  await pair();
  await assert.rejects(revokePairing(hub, info, pending), { status: 409 });
  assert.equal((await remote.modules())[0].id, "sample");
  await source.stop();
  const archive = join(source.home, "before.zip");
  fixtureCli(source, "backup", "create", archive);
  assert.match(fixtureCli(source, "rotate-peer"), /revoked 1 paired device/);
  assert.match(fixtureCli(source, "backup", "restore", archive, "--yes"), /1 revoked or replaced/);
  await source.restart();
  await assert.rejects(remote.modules(), { code: "target_unauthorized" });
  const restored = await client(t, source);
  await assert.rejects(restored.hub.target("studio").probe(), { status: 404 });
});

test("a one-sided claim survives restart and can be reviewed before pairing afresh", async t => {
  const source = await machine(t, { machineId: "office" });
  const target = await machine(t, { machineId: "studio" });
  const office = await client(t, source);
  const studio = await client(t, target);
  await setAudit(studio.hub, true);
  const { code } = await startPairing(studio.hub);
  const config = join(source.home, "config/config.toml");
  await rename(config, config + ".held");
  try {
    await mkdir(config);
    await assert.rejects(connectPairing(office.hub, { code, target_url: target.origin }), { status: 500 });
  } finally {
    await rm(config, { recursive: true });
    await rename(config + ".held", config);
  }
  assert.deepEqual(office.writes, ["/api/v1/pairing/connect"]);
  assert.deepEqual(await pairedDevices(office.hub), []);
  const [partial] = await pairedDevices(studio.hub);
  assert.equal(partial.machine_id, "office");
  assert.equal(partial.revoked, false);

  await source.restart();
  await target.restart();
  const local = await client(t, source);
  const other = await client(t, target);
  assert.deepEqual(await pairedDevices(local.hub), []);
  await assert.rejects(local.hub.target("studio").probe(), { status: 404 });
  const [review] = await pairedDevices(other.hub);
  assert.equal(review.machine_id, partial.machine_id);
  assert.equal(review.revoked, false);
  assert.notEqual(review.revision, partial.revision);
  assert.equal((await other.read("audit")).events.filter(e => e.action === "pairing.claim").length, 1);
  const info = await other.read("info");
  await assert.rejects(revokePairing(other.hub, info, partial), { status: 409 });
  await revokePairing(other.hub, info, review);
  assert.equal((await pairedDevices(other.hub))[0].revoked, true);
  const fresh = await startPairing(other.hub);
  await connectPairing(local.hub, { code: fresh.code, target_url: target.origin });
  await assert.rejects(revokePairing(other.hub, info, review), { status: 409 });
  assert.equal((await local.hub.target("studio").modules())[0].id, "sample");
});

test("lost replacement claim: matching device IDs alone do not confirm access", async t => {
  const source = await machine(t, { machineId: "office" });
  const target = await machine(t, { machineId: "studio" });
  const office = await client(t, source);
  const studio = await client(t, target);
  await setAudit(studio.hub, true);
  await studio.lose("pairing/start", () => startPairing(studio.hub));
  const pair = async (target_url = target.origin) => {
    const { code } = await startPairing(studio.hub);
    return connectPairing(office.hub, { code, target_url });
  };
  await pair();
  const [before] = await pairedDevices(office.hub);
  const [original] = await pairedDevices(studio.hub);
  const peer = office.hub.target("studio");
  assert.equal((await peer.modules())[0].id, "sample");

  // Drop the reply between the two daemons, after the real claim commits.
  const receipts = [];
  const link = createServer(async (req, res) => {
    if (req.method !== "POST" || req.url !== "/api/v1/pairing/claim") return res.writeHead(404).end();
    let body = "";
    for await (const chunk of req) body += chunk;
    const response = await fetch(target.origin + req.url, {
      method: "POST", headers: { "Content-Type": "application/json", "X-Orqella": "1" }, body,
    });
    receipts.push(response.status);
    await response.body.cancel();
    res.destroy();
  });
  link.listen(0, "127.0.0.1");
  await once(link, "listening");
  t.after(() => { link.close(); link.closeAllConnections(); });
  await assert.rejects(pair(`http://127.0.0.1:${link.address().port}`), { status: 502 });
  assert.deepEqual(receipts, [200]);
  const [unchanged] = await pairedDevices(office.hub);
  const [replacement] = await pairedDevices(studio.hub);
  assert.equal(unchanged.revision, before.revision);
  assert.notEqual(replacement.revision, original.revision);
  assert.equal(replacement.machine_id, "office");
  assert.equal(replacement.revoked, false);
  assert.equal((await peer.probe()).find(n => n.id === "studio").access_denied, true);
  await assert.rejects(peer.modules(), { code: "target_unauthorized" });
  const info = await studio.read("info");
  await assert.rejects(revokePairing(studio.hub, info, original), { status: 409 });
  await revokePairing(studio.hub, info, replacement);
  await revokePairing(office.hub, await office.read("info"), unchanged);
  await pair();
  assert.equal((await peer.modules())[0].id, "sample");
  const { events } = await studio.read("audit");
  assert.equal(events.filter(e => e.action === "pairing.start").length, 4);
  assert.equal(events.filter(e => e.action === "pairing.claim").length, 3);
});

test("a stale or cancelled disconnect cannot remove a replacement pairing", async t => {
  const peer = await machine(t, { machineId: "studio" });
  const source = await machine(t);
  const { hub, writes, read, lose } = await client(t, source);
  const studio = await client(t, peer);
  const info = await read("info");
  const pair = async () => {
    const { code } = await startPairing(studio.hub);
    await connectPairing(hub, { code, target_url: peer.origin });
    const devices = await pairedDevices(hub);
    assert.equal(devices.length, 1);
    assert.equal(devices[0].machine_id, "studio");
    return devices[0];
  };
  const previous = await pair();
  const replacement = await pair();
  assert.notEqual(replacement.revision, previous.revision);
  const before = writes.length;
  await assert.rejects(revokePairing(hub, {}, replacement), { code: "unsupported" });
  await assert.rejects(revokePairing(hub, info, replacement, AbortSignal.abort()), { code: "cancelled" });
  await assert.rejects(connectPairing(hub, { code: "ignored", target_url: peer.origin + "/path" }), { code: "field" });
  assert.equal(writes.length, before);
  await assert.rejects(revokePairing(hub, info, previous), { status: 409 });
  const target = hub.target("studio");
  const probe = async () => (await target.probe()).find(n => n.id === "studio");
  assert.equal((await probe()).online, true);
  await peer.stop();
  const offline = await probe();
  assert.equal(offline.online, false);
  assert.ok(!offline.access_denied);
  await peer.restart();
  assert.equal((await probe()).online, true);
  const resumed = await client(t, peer);
  const peerInfo = await resumed.read("info");
  const [reverse] = await pairedDevices(resumed.hub);
  await resumed.lose("pairing/revoke", () => revokePairing(resumed.hub, peerInfo, reverse));
  const denied = await probe();
  assert.equal(denied.access_denied, true);
  assert.equal(denied.wake, false);
  await assert.rejects(target.wake(), { status: 409 });
  assert.equal(hub.state.phase, "authorized");
  await lose("pairing/revoke", () => revokePairing(hub, info, replacement));
  await assert.rejects(target.probe(), { status: 404 });
  assert.equal((await hub.target("local").modules())[0].id, "sample");
});

test("Wake rechecks identity, honours cancellation and does not repeat an uncertain request",
  { timeout: 15000 }, async t => {
    // Return no interfaces so even a failed lookup cannot address a physical LAN.
    const pending = Promise.withResolvers();
    let identity = "studio", hold = false, checks = 0;
    const peer = createServer((req, res) => {
      res.setHeader("Content-Type", "application/json");
      if (req.url === "/api/v1/peer/ping") return res.end('{"ok":true}');
      if (req.url === "/api/v1/peer/wake") return res.end('{"machine_id":"studio","interfaces":[]}');
      if (req.url === "/api/v1/peer/launch-target/local") {
        checks++;
        if (hold) return pending.resolve(res);
        return res.end(JSON.stringify({ machine_id: identity }));
      }
      res.writeHead(404).end();
    });
    peer.listen(0, "127.0.0.1");
    await once(peer, "listening");
    t.after(() => { peer.close(); peer.closeAllConnections(); });
    const source = await machine(t, { routes: [`[[peers]]
id = "studio"
name = "Studio"
transport = "direct"
url = "http://127.0.0.1:${peer.address().port}"
token = "fixture"`] });
    const { hub, writes, lose } = await client(t, source);
    const target = hub.target("studio");
    // Wait for the first background refresh to publish the verified binding.
    for (let attempt = 0; ; attempt++) {
      try { await readFile(join(source.home, "data/wake.json")); break; }
      catch (error) {
        if (error.code !== "ENOENT" || attempt >= 100) throw error;
        await delay(25);
      }
    }
    assert.equal((await hub.nodes()).find(n => n.id === "studio").online, true);
    await assert.rejects(hub.target("local").wake(), { code: "scope" });
    await assert.rejects(target.wake(AbortSignal.abort()), { code: "cancelled" });
    assert.deepEqual(writes, []);
    assert.equal(checks, 0);
    const online = await target.wake();
    assert.deepEqual([online.node, online.online, online.sent, online.tcp_targets], ["studio", true, 0, 0]);
    identity = "other";
    await assert.rejects(target.wake(), { status: 409 });
    identity = "studio";
    hold = true;
    const controller = new AbortController();
    const cancelled = assert.rejects(target.wake(controller.signal), { code: "cancelled" });
    const late = await pending.promise;
    controller.abort();
    await cancelled;
    hold = false;
    late.end('{"machine_id":"studio"}');
    await lose("nodes/studio/wake", () => target.wake());
    assert.equal((await target.probe()).find(n => n.id === "studio").online, true);
    assert.equal(checks, 4);
    assert.equal(writes.filter(path => path.endsWith("/wake")).length, 4);
  });

test("Fleet: reconcile individual reviewed updates after a lost peer response and a hub restart",
  { timeout: 20000 }, async t => {
    // A real hub and public client, with loopback wire peers in place of
    // executable replacement. Each destination has a different review ID.
    const names = ["ready", "interrupted", "changed", "withdrawn"];
    const attempts = [], receipts = new Map();
    let withdrawn = false;
    const routes = await Promise.all(names.map(async (node, index) => {
      const review = String(index + 1).repeat(64);
      const release = { ok: true, signed: true, available: true, machine_id: node, review,
        current: "0.20.0", latest: "0.21.0", asset: "fixture.zip", repository: "fixture/daemon",
        sha256: "a".repeat(64), signer: "b".repeat(64), manifest_sha256: "c".repeat(64) };
      const server = createServer(async (req, res) => {
        const send = value => res.writeHead(200, { "Content-Type": "application/json" }).end(JSON.stringify(value));
        if (req.method === "POST") {
          let raw = "";
          for await (const chunk of req) raw += chunk;
          const body = JSON.parse(raw);
          attempts.push([node, req.url, body]);
          if (node === "changed" || body.review !== review) {
            return send({ ok: true, action: "skipped", reason: "review_changed" });
          }
          receipts.set(node, { review, status: "succeeded", version: release.latest, sha256: release.sha256 });
          if (node === "interrupted") return res.destroy();
          return send({ ok: true, action: "accepted", review });
        }
        if (req.url === "/api/v1/peer/capabilities") {
          if (node === "withdrawn" && withdrawn) return res.writeHead(404).end();
          return send({ api: "1.1", sdk: 1, broker: 1, dashboard_document: 3, features: ["updates.reviewed"] });
        }
        if (req.url === "/api/v1/peer/update/check") return send(release);
        if (req.url === "/api/v1/peer/update/status") return send(receipts.get(node) || { status: "idle" });
        res.writeHead(404).end();
      });
      server.listen(0, "127.0.0.1");
      await once(server, "listening");
      t.after(() => { server.close(); server.closeAllConnections(); });
      return `[[peers]]
id = "${node}"
name = "${node}"
transport = "direct"
url = "http://127.0.0.1:${server.address().port}"
token = "fixture"`;
    }));
    const source = await machine(t, { routes });
    const { hub, writes, read } = await client(t, source);
    const admin = updateAdmin(hub, "daemon", await read("info"));
    assert.ok((await admin.peers()).every(row => row.status.status === "idle"));
    const reviews = await admin.checkFleet(names);
    assert.deepEqual(reviews.map(item => item.machine), names);
    await assert.rejects(admin.applyFleet([]), { code: "review" });
    await assert.rejects(admin.applyFleet(reviews, AbortSignal.abort()), { name: "AbortError" });
    assert.deepEqual(writes, []);
    withdrawn = true;
    const results = await admin.applyFleet(reviews);
    assert.deepEqual(results.map(row => [row.node, row.action, row.reason]), [
      ["ready", "accepted", undefined], ["interrupted", "unconfirmed", undefined],
      ["changed", "skipped", "review_changed"], ["withdrawn", "skipped", "unsupported_peer"],
    ]);
    await assert.rejects(admin.apply(reviews[1]), { code: "review" });
    assert.deepEqual(await admin.wait(reviews[1], { timeoutMs: 3000 }), { status: "succeeded", version: "0.21.0" });
    assert.deepEqual(writes, ["/api/v1/update/reviewed"]);
    await source.restart();
    await assert.rejects(admin.peers(), { status: 401 });
    const fresh = await client(t, source);
    const rows = await fresh.read("update/peer-status");
    for (const { node, review, sha256, latest } of reviews.slice(0, 2)) {
      assert.deepEqual(rows.find(row => row.id === node).status, { review, sha256, version: latest, status: "succeeded" });
    }
    assert.deepEqual(attempts.sort(), reviews.slice(0, 3).map(({ node, review }) =>
      [node, "/api/v1/peer/update/reviewed", { review }]).sort());
  });

test("lost peer Build apply and cleanup receipts preserve installed code, pending review and grants", async t => {
  const peer = await machine(t, { buildAgent });
  const source = await machine(t, { peer });
  const { hub, lose, writes } = await client(t, source);
  const local = buildWorkshop(hub, "local");
  const remote = buildWorkshop(hub, "peer");
  const path = "nodes/peer/build/workshop";
  async function review(prompt) {
    const { id } = await remote.start({ prompt, review: true });
    for (let attempt = 0; attempt < 100; attempt++) {
      const job = (await remote.list()).find(item => item.id === id);
      if (job.status === "review") return job;
      assert.ok(["queued", "running"].includes(job.status), job.status);
      await delay(50);
    }
    assert.fail("Peer Build never reached review");
  }
  const job = await review("Create a test module");
  const pending = await review("Keep this draft");
  const comparison = await remote.compare(job);
  const before = writes.length;
  await assert.rejects(local.compare(job), { code: "target" });
  await assert.rejects(comparison.apply(AbortSignal.abort()), { name: "AbortError" });
  assert.equal(writes.length, before);
  await lose(path, () => comparison.apply(), "unconfirmed");
  await assert.rejects(comparison.apply(), { code: "stale" });
  assert.equal(writes.length, before + 1);
  const snapshot = await remote.list();
  assert.equal(snapshot.find(item => item.id === job.id).installed, true);
  assert.equal(snapshot.find(item => item.id === pending.id).status, "review");
  const installed = await hub.target("peer").detail("fixture");
  assert.deepEqual(installed.pending_permissions, ["app.open"]);
  assert.deepEqual(installed.granted_permissions, []);
  assert.deepEqual(await local.list(), []);
  assert.deepEqual((await hub.target("local").modules()).map(item => item.id), ["sample"]);
  await lose(path, () => remote.clearFinished(snapshot), "unconfirmed");
  await peer.restart();
  const observer = await client(t, peer);
  assert.deepEqual((await observer.read("nodes/local/build")).map(item => [item.id, item.status]),
    [[pending.id, "review"]]);
  const saved = (await observer.read("modules")).find(item => item.id === "fixture");
  // Live leases rotate on restart. Compare continuity on the same peer route,
  // then check the new instance against the independently unlocked destination.
  const resumed = await hub.target("peer").detail("fixture");
  assert.ok(installed.manifest.resume_id);
  assert.equal(resumed.manifest.resume_id, installed.manifest.resume_id);
  assert.notEqual(saved.instance_id, installed.instance_id);
  assert.equal(saved.instance_id, resumed.instance_id);
  assert.deepEqual(saved.granted_permissions, []);
  await source.restart();
  await assert.rejects(remote.discard(pending), { status: 401 });
  assert.equal(hub.state.phase, "locked");
  assert.deepEqual((await observer.read("nodes/local/build")).map(item => item.id), [pending.id]);
});
