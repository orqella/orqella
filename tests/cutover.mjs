// Run via cutover.sh. /tmp and the network namespace are private to this run.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdir, readFile, symlink, unlink, writeFile } from "node:fs/promises";
import test from "node:test";
import { daemon, machine } from "../shell-kit/conformance/fleet.mjs";

async function api(hub, path, method = "GET", body, status = 200) {
  const token = await readFile(`${hub.home}/data/bootstrap.token`, "utf8");
  const response = await fetch(`${hub.origin}/api/v1/${path}`, {
    headers: { "X-Orqella": "1", "X-Orqella-Bootstrap": token.trim(), "Content-Type": "application/json" },
    method, body: JSON.stringify(body), signal: AbortSignal.timeout(5000),
  });
  assert.equal(response.status, status, `${method} ${path}: ${response.status}`);
  if (status === 200) return response.json();
}

async function snapshot(hub) {
  const { dashboards, revision, layouts, layoutRevisions } = await api(hub, "dashboards");
  const { granted_permissions, pending_permissions } = await api(hub, "modules/sample");
  const { pins } = await api(hub, "ecosystem/pins");
  return { dashboards, revision, layouts, layoutRevisions, granted_permissions,
    pending_permissions, pins, recent: (await api(hub, "recents")).recent };
}

async function probeAssets(hub, legacy) {
  const get = path => fetch(hub.origin + path);
  assert.equal((await get("/api/v1/info")).status, 401);
  const html = await (await get("/")).text();
  const entry = html.match(/\/assets\/_shell\/[a-f0-9]+\/entry\.js/)?.[0];
  assert.ok(entry, "entry URL is bound to a snapshot");
  assert.equal((await get(entry)).status, 200);
  assert.equal((await get(entry.replace("entry.js", "chunk.js"))).status, legacy ? 404 : 200);
  assert.equal((await get("/assets/module.css")).status, legacy ? 404 : 200);
  assert.equal((await (await get("/assets/theme.css")).text()).length === 0, legacy);
}

function backup(hub, ...args) {
  execFileSync(daemon, ["backup", ...args], { timeout: 15000, stdio: "pipe",
    env: { PATH: process.env.PATH, HOME: `${hub.home}/user`, ORQELLA_HOME: hub.home } });
}

test("offline cutover: old writes, two products, embedded reset and separate rollback home", async t => {
  assert.equal(daemon, "/tmp/current", "use tests/cutover.sh with a private filesystem");
  await symlink("/previous", daemon);
  assert.equal(execFileSync(daemon, ["--version"], { encoding: "utf8" }).trim(), "orqella 0.20.0");
  const web = "/tmp/web";
  await mkdir(web);
  await writeFile(`${web}/index.html`, '<!doctype html><script type="module" src="/assets/entry.js"></script>');
  await writeFile(`${web}/entry.js`, 'import "./chunk.js";');
  await writeFile(`${web}/chunk.js`, 'document.title = "Split";');
  const probe = await machine(t, { web, fresh: true });
  await unlink(`${probe.home}/config/theme.css`);
  await probeAssets(probe, true);
  await probe.stop();

  const hub = await machine(t, { permissions: ["app.open", "agent"] });
  const pins = { "local\0sample": 12345 };
  const dashboards = [{ id: "saved", name: "Saved 雪", visible: { sample: true } }];
  await api(hub, "dashboards", "PUT", { revision: (await api(hub, "dashboards")).revision, dashboards });
  for (const profile of ["desktop", "mobile"]) {
    await api(hub, `dashboards/saved/layout/${profile}`, "PUT",
      { revision: 0, layout: { order: ["sample"], profile } });
  }
  await api(hub, "ecosystem/pins", "PUT", { changes: pins });
  await api(hub, "recents", "POST", { kind: "module", id: "sample", node: "local" });
  await api(hub, "modules/sample/permissions", "POST", { permissions: ["app.open"] });
  const saved = await snapshot(hub);
  assert.deepEqual(saved.dashboards, dashboards);
  assert.deepEqual(saved.pins, pins);
  assert.equal(saved.recent.length, 1);
  assert.deepEqual(saved.granted_permissions, ["app.open"]);
  assert.deepEqual(saved.pending_permissions, ["agent"]);
  assert.deepEqual(Object.keys(saved.layouts.saved).sort(), ["desktop", "mobile"]);
  await hub.stop();
  backup(hub, "create", "/tmp/before.zip");

  await unlink(daemon);
  await symlink("/candidate", daemon);
  await probe.restart();
  await probeAssets(probe, false);
  await probe.stop();
  await hub.restart();
  assert.deepEqual(await snapshot(hub), saved);
  await api(hub, "ecosystem/pins", "PUT", { changes: { "local\0sample": null } }, 428);
  await api(hub, "modules/sample/permissions", "POST", { permissions: ["agent"] }, 428);
  for (const [file, id] of [["official", "io.orqella.shell"], ["atlas", "io.orqella.examples.atlas"]]) {
    const args = ["install", `/${file}.tar.gz`, "--activate"];
    const review = JSON.parse(hub.shell(...args));
    assert.equal(review.manifest.product.id, id);
    const report = review.manifest.connect_report
      ? ["--reviewed-connect", review.manifest.connect_report.tree_sha256] : [];
    assert.ok(JSON.parse(hub.shell(...args, "--approve", review.digest, ...report)).installed);
    await hub.restart();
    assert.equal((await api(hub, "info")).shell.product.id, id);
    assert.deepEqual(await snapshot(hub), saved);
  }
  await hub.stop();
  // A damaged pre-upgrade backup must not remove the installed products,
  // destination grants or edited workspace. Keep the intact original for
  // the independent previous-version rollback below.
  const registry = JSON.parse(hub.shell("list"));
  const original = await readFile("/tmp/before.zip");
  await writeFile("/tmp/truncated.zip", original.subarray(0, original.length >> 1));
  assert.throws(() => backup(hub, "restore", "/tmp/truncated.zip", "--yes"));
  await hub.restart();
  assert.deepEqual(await snapshot(hub), saved);
  assert.equal(JSON.parse(hub.shell("list")).revision, registry.revision);
  assert.equal((await api(hub, "info")).shell.product.id, "io.orqella.examples.atlas");
  await hub.stop();
  hub.shell("reset");
  assert.equal(JSON.parse(hub.shell("list")).default, "embedded");
  await hub.restart();
  assert.equal((await api(hub, "info")).shell.source, "embedded");
  assert.deepEqual(await snapshot(hub), saved);
  await hub.stop();

  // Never start old code against the upgraded home.
  await unlink(daemon);
  await symlink("/previous", daemon);
  const rollback = await machine(t, { fresh: true });
  await rollback.stop();
  backup(rollback, "restore", "/tmp/before.zip", "--yes");
  const config = `${rollback.home}/config/config.toml`;
  const previous = await readFile(config, "utf8");
  await writeFile(config, previous.replace(/^port = \d+$/m, `port = ${new URL(rollback.origin).port}`));
  await rollback.restart();
  assert.deepEqual(await snapshot(rollback), saved);
});
