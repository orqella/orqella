// Use only disposable machine homes. Exercise the shipped prompts against
// actual storage failures, including loss of the separate denial record.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdir, rename, rm } from "node:fs/promises";
import { join } from "node:path";
import { daemon, machine } from "../shell-kit/conformance/fleet.mjs";

export async function openProbe(hub, page, id, canonical) {
  await hub.unlock(page, `/__orqella/recovery?moduleOrigins=${Number(canonical)}`, canonical);
  const card = page.locator("#products article", { hasText: id });
  await card.getByRole("button", { name: "Use once", exact: true }).press("Enter");
  await page.waitForFunction(id => window.OrqellaShell?.descriptor.product.id === id, id);
  if (id === "io.orqella.shell") await page.locator('[data-module="sample"]').first().click();
  else {
    await page.getByRole("button", { name: "Modules", exact: true }).click();
    await page.getByRole("button", { name: "page", exact: true }).click();
  }
  const frame = page.frameLocator(id === "io.orqella.shell" ? "#moduleFrame" : "article.expanded iframe");
  const body = frame.getByText("local:page:sample:1.0.0");
  await body.waitFor();
  assert.equal(await body.evaluate(() => !!window.__ORQELLA_MODULE_ORIGIN), canonical);
  return { frame, body };
}

// Use the real SDK in both installed products. Only the test runner knows
// the synthetic route credential. Never send it into a frame or a failure log.
export async function discoveryPrivacy(t, browser, products) {
  const peer = await machine(t, { machineId: "peer", version: "2.0.0" });
  const hub = await machine(t, { peer, permissions: ["nodes.read", "modules.read"] });
  const secret = peer.route.match(/^token = "([^"]+)"$/m)[1];
  const cards = [];
  for (const [id, archive] of products) {
    const { digest, manifest } = JSON.parse(hub.shell("install", archive));
    const proof = manifest.connect_report ? ["--reviewed-connect", manifest.tree_sha256] : [];
    hub.shell("install", archive, "--approve", digest, ...proof);
    const page = await browser.newPage();
    t.after(() => page.close());
    page.setDefaultTimeout(8000);
    const { body } = await openProbe(hub, page, id, id === "io.orqella.shell");
    cards.push({ body, page });
  }
  async function check(online, denied = false) {
    const { page } = cards[0];
    const response = await page.request.post(new URL("/api/v1/nodes/peer/probe", page.url()).href,
      { headers: { "X-Orqella": "1" }, data: {} });
    assert.equal(response.status(), 200);
    const route = (await response.json()).find(n => n.id === "peer");
    assert.equal(route.online, online);
    assert.equal(!!route.access_denied, denied);
    if (denied) assert.equal(route.wake, false);
    for (const { body } of cards) {
      const result = await body.evaluate(async () => ({
        context: orqella.context,
        nodes: await orqella.call("nodes.list"),
        inventory: await orqella.call("modules.list"),
      }));
      const serialized = JSON.stringify(result);
      assert.ok(!serialized.includes(secret) && !serialized.includes(peer.origin), "Private route exposed");
      assert.deepEqual(result.context.nodes.map(n => n.id), ["local"]);
      const remote = result.nodes.find(n => n.id === "peer");
      assert.equal(remote.online, online);
      assert.equal(/access denied/i.test(remote.error), denied);
      assert.equal(result.inventory.errors.length, 0);
      assert.deepEqual(result.inventory.modules.map(m => [m.node, m.version]),
        online ? [["local", "1.0.0"], ["peer", "2.0.0"]] : [["local", "1.0.0"]]);
    }
  }
  await check(true);
  await peer.stop();
  await check(false);
  await peer.restart();
  await check(true);
  execFileSync(daemon, ["rotate-peer"], { cwd: peer.home, stdio: "ignore", timeout: 15000,
    env: { PATH: process.env.PATH, HOME: join(peer.home, "user"), ORQELLA_HOME: peer.home } });
  await check(false, true);
}

export async function pairingRecovery(t, browser, archive) {
  const office = await machine(t, { machineId: "office" });
  const studio = await machine(t, { machineId: "studio" });
  const open = async hub => {
    const { digest, manifest } = JSON.parse(hub.shell("install", archive, "--activate"));
    const proof = manifest.connect_report ? ["--reviewed-connect", manifest.tree_sha256] : [];
    hub.shell("install", archive, "--activate", "--approve", digest, ...proof);
    const page = await browser.newPage({ reducedMotion: "reduce" });
    t.after(() => page.close());
    page.setDefaultTimeout(8000);
    await page.addInitScript(() => window.addEventListener("orqella:shell-ready", () => { window.started = true; }));
    await hub.unlock(page);
    await page.waitForFunction(() => window.started);
    await page.locator("[data-view=settings]").press("Enter");
    await page.getByText("Advanced: manual pairing", { exact: true }).press("Enter");
    await page.getByText("No active pairings on this hub.").waitFor();
    return page;
  };
  const target = await open(studio);
  const page = await open(office);
  const hubId = view => view.locator("#pairingPanel bdi").innerText();
  const officeId = await hubId(page);
  const studioId = await hubId(target);
  assert.equal(officeId, "office");
  assert.equal(studioId, "studio");
  const pairing = (view, id) => view.locator("#pairedDevices article")
    .filter({ has: view.locator("small", { hasText: new RegExp(`· ${id}$`) }) })
    .getByRole("button", { name: "Revoke pairing", exact: true });
  const create = target.getByRole("button", { name: "Create code on serving hub" });
  await create.press("Enter");
  const invite = target.getByText(/^Code .+ · expires in /);
  await invite.waitFor();
  await page.getByPlaceholder(/Target URL/).fill(studio.origin);
  const code = page.getByPlaceholder("Pairing code");
  await code.fill((await invite.innerText()).split(" ")[1]);
  const add = page.getByRole("button", { name: "Add machine", exact: true });
  const refresh = target.getByRole("button", { name: "Refresh devices" });
  const other = pairing(target, officeId);
  const claims = [];
  page.on("request", request => {
    if (request.method() === "POST" && request.url().endsWith("/pairing/connect")) claims.push(request.method());
  });
  // The invitation is consumed before the connecting hub writes its route.
  // Only the target will show a pairing. Make that difference visible.
  const config = join(office.home, "config/config.toml");
  await rename(config, config + ".held");
  try {
    await mkdir(config);
    const checked = page.waitForResponse("**/api/v1/pairing");
    await add.press("Enter");
    await page.getByRole("status").filter({ hasText: /Pairing not confirmed.*both hubs.*fresh code/ }).waitFor();
    assert.equal((await checked).status(), 200);
    await page.getByText("No active pairings on this hub.").waitFor();
    assert.ok(!(await code.inputValue()), "An uncertain claim must clear its submitted code");
  } finally {
    await rm(config, { recursive: true });
    await rename(config + ".held", config);
  }
  await refresh.press("Enter");
  await other.waitFor();
  assert.equal(claims.length, 1);
  target.once("dialog", dialog => dialog.accept());
  await other.press("Enter");
  await target.getByText("No active pairings on this hub.").waitFor();
  const issued = target.waitForResponse("**/api/v1/pairing/start");
  await create.press("Enter");
  const fresh = (await (await issued).json()).code;
  await target.waitForFunction(value => document.getElementById("pairCodeBox").textContent.includes(value), fresh);
  await code.fill((await invite.innerText()).split(" ")[1]);
  await add.press("Enter");
  const revoke = pairing(page, studioId);
  await revoke.waitFor();
  assert.equal(claims.length, 2);
  assert.ok(!(await code.inputValue()), "A redeemed invitation must be cleared");
  const devices = join(office.home, "data/paired-devices.json");
  const history = join(office.home, "data/pairing-revocations.json");
  await rename(devices, devices + ".held");
  await mkdir(devices);
  await mkdir(history);
  const retry = page.getByRole("button", { name: "Retry revocation" });
  const respond = accept => page.once("dialog", dialog => accept ? dialog.accept() : dialog.dismiss());
  respond(true);
  await revoke.press("Enter");
  const warning = page.getByRole("alert").filter({ hasText: "Restarting may restore access" });
  await warning.waitFor();
  await page.getByRole("button", { name: "Refresh devices" }).press("Enter");
  await warning.waitFor();
  respond(false);
  await retry.press("Enter");
  await warning.waitFor();
  await rm(history, { recursive: true });
  respond(true);
  await retry.press("Enter");
  await page.getByRole("alert").filter({ hasText: "retry to finish removal" }).waitFor();
  await rm(devices, { recursive: true });
  await rename(devices + ".held", devices);
  respond(true);
  await retry.press("Enter");
  await page.getByText("No active pairings on this hub.").waitFor();
  await refresh.press("Enter");
  await other.waitFor();
}
