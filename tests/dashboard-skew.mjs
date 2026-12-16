// Run from check-cutover.sh with the same two binaries and packaged releases.
// A symlink in a new temporary directory simulates an in-place binary upgrade.
import assert from "node:assert/strict";
import { mkdtemp, rm, symlink, unlink } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";

const [previous, candidate, official, atlas] = process.argv.slice(2).map(path => resolve(path));
const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
const modules = "/api/v1/nodes/peer/modules";
const capabilities = "/api/v1/nodes/peer/capabilities";
const headers = { "X-Orqella": "1" };
const permissions = ["storage", "app.open"];

async function read(page, hub, path) {
  const response = await page.request.get(hub.origin + path, { headers });
  assert.equal(response.status(), 200, path);
  return response.json();
}

async function peerModule(page, hub) {
  const [module] = await read(page, hub, modules);
  assert.equal(module.id, "sample");
  assert.equal(module.version, "2.0.0");
  assert.deepEqual(module.granted_permissions, ["storage"]);
  return module;
}

async function selectPeer(page) {
  await page.click("#nodeButton");
  await page.click("[data-node-id=peer]");
  await page.locator("#railNode", { hasText: "Peer" }).waitFor();
}

test("HTTP 1.1: upgrade either end with old tabs open and conflicting local/peer IDs",
  { timeout: 80000 }, async t => {
    const root = await mkdtemp(join(tmpdir(), "orqella-skew-"));
    t.after(() => rm(root, { force: true, recursive: true }));
    const executable = join(root, "orqella");
    await symlink(previous, executable);
    process.env.ORQELLA_TEST_DAEMON = executable;
    const { machine } = await import("../shell-kit/conformance/fleet.mjs");
    const oldPeer = await machine(t, { permissions, version: "2.0.0" });
    // The reverse pair's hub must stay on the old binary while its peer is
    // already upgraded. Start both old processes before replacing the link.
    const currentPeer = await machine(t, { permissions, version: "2.0.0" });
    const oldHub = await machine(t, { peer: currentPeer });
    await unlink(executable);
    await symlink(candidate, executable);
    await currentPeer.restart();
    const hub = await machine(t, { peer: oldPeer, permissions });
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    t.after(() => browser.close());
    const profile = await browser.newContext();
    const old = await profile.newPage(), page = await browser.newPage(), other = await browser.newPage();
    for (const client of [old, page, other]) client.setDefaultTimeout(8000);
    await oldHub.unlock(old);
    await selectPeer(old);
    await old.click("[data-module=sample]");
    await old.frameLocator("#moduleFrame").getByText("local:page:sample:2.0.0").waitFor();
    // Legacy writes that the old hub still forwards are refused by the new peer.
    const before = await peerModule(old, oldHub);
    for (const [action, data] of [["permissions", { permissions }], ["config", { values: { caption: "wrong" } }]]) {
      const response = await old.request.post(`${oldHub.origin}${modules}/sample/${action}`, { headers, data });
      assert.equal(response.status(), 428, action);
    }
    const after = await peerModule(old, oldHub);
    assert.deepEqual(after.config, before.config);
    for (const archive of [official, atlas]) {
      const { manifest, digest } = JSON.parse(hub.shell("install", archive));
      const report = manifest.connect_report ? ["--reviewed-connect", manifest.connect_report.tree_sha256] : [];
      hub.shell("install", archive, "--approve", digest, ...report);
    }
    const writes = [];
    for (const [client, id] of [[page, "io.orqella.shell"], [other, "io.orqella.examples.atlas"]]) {
      client.on("request", request => {
        const path = new URL(request.url()).pathname;
        if (request.method() !== "GET" && /^\/api\/v1\/nodes\/peer\/modules\/sample\/(permissions|config)/.test(path)) {
          writes.push(path);
        }
      });
      await hub.unlock(client, "/__orqella/recovery");
      await client.locator("article", { hasText: id }).getByText("Use on this client").click();
    }
    assert.deepEqual(await read(page, hub, capabilities), { node: "peer", state: "unknown", support: null });
    assert.equal((await peerModule(page, hub)).permission_revision, undefined);
    await selectPeer(page);
    await page.click("[data-view=settings]");
    await page.click("[data-settings-tab=modules]");
    await page.click("[data-review=sample]");
    assert.match(await page.textContent("#permissionIntro"), /Update Orqella/);
    assert.ok(await page.isDisabled("#grantPermissions"));
    await other.getByLabel("Machine").selectOption("peer");
    await other.frameLocator("article iframe").getByText("local:overview:sample:2.0.0").waitFor();
    const button = name => other.getByRole("button", { name, exact: true });
    await button("Modules").click();
    await button("Manage").click();
    await other.getByText(/Update Orqella on this machine to save permissions/).waitFor();
    assert.ok(await other.isDisabled('input[value="app.open"]'));
    assert.equal(await button("Save permissions").count(), 0);
    assert.deepEqual(writes, []);

    // A review opened on an old peer cannot silently become writable.
    await oldPeer.restart();
    const evidence = await read(page, hub, capabilities);
    assert.equal(evidence.state, "known");
    assert.ok(evidence.support.features.includes("modules.permissions.reviewed"));
    assert.match((await peerModule(page, hub)).permission_revision, /^[a-f0-9]{64}$/);
    assert.ok(await page.isDisabled("#grantPermissions"));
    await page.click("#cancelPermissions");
    await button("Modules").click();
    await button("Manage").click();
    await other.locator('input[value="storage"]').uncheck();
    other.once("dialog", dialog => dialog.accept());
    await button("Save permissions").click();
    await button("Manage").waitFor();
    assert.deepEqual(writes, [`${modules}/sample/permissions/reviewed`]);
    assert.deepEqual((await read(page, hub, modules))[0].granted_permissions, []);
    assert.deepEqual((await read(page, hub, "/api/v1/nodes/local/modules"))[0].granted_permissions, ["storage"]);

    // Keep the pre-cutover document alive across the serving hub upgrade.
    await old.click("[data-view=settings]");
    await old.click("[data-settings-tab=modules]");
    await old.click("[data-review=sample]");
    await old.locator('[data-permission="app.open"]').check();
    await oldHub.restart();
    const unlocked = await profile.newPage();
    await oldHub.unlock(unlocked);
    await unlocked.locator("[data-view=settings]").first().waitFor({ state: "attached" });
    assert.equal(await unlocked.evaluate(() => OrqellaShell.generation), null);
    const refused = old.waitForResponse(r => r.url() === `${oldHub.origin}${modules}/sample/permissions`);
    await old.click("#grantPermissions");
    assert.equal((await refused).status(), 428);
    await old.getByText("Could not save permissions").waitFor();
    await peerModule(unlocked, oldHub);
    await old.reload();
    await old.waitForFunction(() => window.OrqellaShell?.installation === "official");
    await peerModule(old, oldHub);
  });
