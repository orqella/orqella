import assert from "node:assert/strict";
import { test } from "node:test";
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { machine } from "./fleet.mjs";
import { destinationPath } from "../destinations.js";

const destination = node => destinationPath({ version: 1, hub: "desk", kind: "module",
  node, machine: node === "local" ? "desk" : node, module: "sample" });
async function client(t, hub) {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const context = await browser.newContext({ viewport: { width: 320, height: 740 } });
  context.setDefaultTimeout(10000);
  const home = await context.newPage();
  await hub.unlock(home, "/__orqella/recovery");
  await home.locator("#install").waitFor();
  return { context, home };
}
async function grant(page, hub, node, permissions) {
  const url = `${hub.origin}/api/v1/nodes/${node}/modules`;
  const [module] = await (await page.request.get(url)).json();
  const response = await page.request.post(`${url}/sample/permissions/reviewed`, {
    headers: { "X-Orqella": "1" }, data: { permissions, permission_revision: module.permission_revision, sandbox_acknowledged: true },
  });
  assert.equal(response.ok(), true, await response.text());
}
function call(frame, method, params = {}) {
  return frame.locator("body").evaluate((_, [method, params]) =>
    window.orqella.call(`instances.${method}`, params).catch(() => "denied"), [method, params]);
}
async function list(page, frame) {
  const pending = call(frame, "list");
  await page.getByRole("button", { name: "Include these machines" }).click();
  return pending;
}
async function ready(page, version = "1.0.0") {
  const frame = page.frameLocator("main > iframe");
  await frame.locator("p", { hasText: `local:page:sample:${version}` }).waitFor();
  return frame;
}
async function draft(frame, value) {
  await frame.locator("body").evaluate((body, value) => {
    const input = document.createElement("textarea"); input.id = "draft"; input.value = value; body.append(input);
  }, value);
}

test("instance picker opens the checked machine independently and retains both documents through restart", { timeout: 60000 }, async t => {
  const peer = await machine(t, { machineId: "studio", instances: true, version: "2.0.0" });
  const hub = await machine(t, { machineId: "desk", instances: true, routes: [peer.routeAs("route-alias")] });
  const { context, home } = await client(t, hub);
  const page = await context.newPage();
  await page.goto(hub.origin + destination("local"));
  const frame = await ready(page);
  await frame.getByRole("button", { name: "Switch machine" }).waitFor();
  await draft(frame, "Caller work");
  await home.close();
  const cancelled = call(frame, "pick");
  await page.getByRole("dialog", { name: "Choose machine" }).getByRole("button", { name: "Cancel" }).click();
  assert.deepEqual(await cancelled, { cancelled: true });
  const pending = call(frame, "pick");
  await page.getByRole("dialog", { name: "Choose machine" }).getByRole("button", { name: "Peer", exact: true }).click();
  assert.deepEqual(await pending, { ok: true });
  const link = await page.locator("#appLaunch").getAttribute("href");
  assert.match(link, /node=studio/);
  assert.equal(link.includes("route-alias"), false);
  assert.equal(await frame.locator("#draft").inputValue(), "Caller work");
  const child = await context.newPage();
  await child.goto(hub.origin + link);
  const remote = await ready(child, "2.0.0");
  await draft(remote, "Remote work");
  const source = await child.locator("iframe").getAttribute("src");
  const returning = call(remote, "pick");
  const chooser = child.getByRole("dialog", { name: "Choose machine" });
  await chooser.waitFor();
  const choices = chooser.getByRole("button");
  assert.equal(await choices.count(), 3);
  await chooser.getByRole("button", { name: "Cancel" }).click();
  assert.deepEqual(await returning, { cancelled: true });
  await peer.restart();
  await remote.locator("body").evaluate(async () => {
    for (let i = 0; i < 150; i++) {
      try { await window.orqella.call("module.info"); return; } catch {}
      await new Promise(resolve => setTimeout(resolve, 100));
    }
    throw new Error("Remote module did not resume");
  });
  assert.equal(await child.locator("iframe").getAttribute("src"), source);
  assert.equal(await remote.locator("#draft").inputValue(), "Remote work");
  assert.equal(await frame.locator("#draft").inputValue(), "Caller work");
  assert.equal(await child.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  await page.close();
  assert.equal(await remote.locator("#draft").inputValue(), "Remote work");
});

test("instance exports use document-private references and never replay a confirmed action with a lost reply", { timeout: 60000 }, async t => {
  const source = ["instances.read", "instances.query", "instances.act"];
  const target = ["backend", "instances.export:count.v1", "instances.export:increment.v1"];
  const options = { instances: "operations", permissions: [...source, ...target] };
  const peer = await machine(t, { ...options, machineId: "studio" });
  const hub = await machine(t, { ...options, machineId: "desk", routes: [peer.routeAs("route-alias")] });
  const { context, home } = await client(t, hub);
  await grant(home, hub, "local", source);
  await grant(home, hub, "studio", target);
  const page = await context.newPage();
  await page.goto(hub.origin + destination("local"));
  const frame = await ready(page);
  await draft(frame, "Keep export caller");
  const rows = await list(page, frame);
  assert.equal(rows.length, 2);
  for (const row of rows) assert.deepEqual(Object.keys(row).sort(), ["current", "name", "ref", "state"]);
  const ref = rows.find(row => !row.current).ref;
  const read = { ref, operation: "count.v1" }, action = { ref, operation: "increment.v1" };
  assert.deepEqual(await call(frame, "query", read), { count: 0 });
  const other = await context.newPage();
  await other.goto(hub.origin + destination("local"));
  assert.equal(await call(await ready(other), "query", read), "denied", "references belong to their initiating document");
  const cancelled = call(frame, "act", action);
  await page.getByRole("dialog", { name: "Confirm remote action" }).getByRole("button", { name: "Cancel" }).click();
  assert.equal(await cancelled, "denied");
  let actions = 0;
  await page.route("**/api/v1/instances", async route => {
    if (route.request().postDataJSON().action !== "action") return route.continue();
    actions++;
    await route.fetch();
    await route.abort();
  });
  const lost = call(frame, "act", action);
  await page.getByRole("dialog", { name: "Confirm remote action" }).getByRole("button", { name: "Run once" }).click();
  assert.equal(await lost, "denied");
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  assert.deepEqual(await call(frame, "query", read), { count: 1 });
  assert.equal(actions, 1);
  await page.unroute("**/api/v1/instances");
  const relist = call(frame, "list");
  await page.getByRole("dialog", { name: "Share machine names?" }).getByRole("button", { name: "Cancel" }).click();
  assert.deepEqual(await relist, []);
  assert.equal(await call(frame, "query", read), "denied");
  const fresh = { ...read, ref: (await list(page, frame)).find(row => !row.current).ref };
  const open = call(frame, "open", { ref: fresh.ref });
  await page.getByRole("dialog", { name: "Choose machine" }).waitFor();
  await grant(page, hub, "studio", ["backend"]);
  await page.getByRole("dialog", { name: "Choose machine" }).getByRole("button", { name: "Peer", exact: true }).click();
  assert.equal(await open, "denied");
  assert.equal(await page.locator("#appLaunch").isVisible(), false);
  assert.equal(await call(frame, "query", fresh), "denied");
  assert.equal(await frame.locator("#draft").inputValue(), "Keep export caller");
});

test("instance launch rejects replacement after selection and source grants invalidate references", { timeout: 60000 }, async t => {
  const peer = await machine(t, { machineId: "studio", instances: true, permissions: ["storage"] });
  const hub = await machine(t, { machineId: "desk", instances: true, permissions: ["instances.read"], routes: [peer.routeAs("studio-route")] });
  const { context, home } = await client(t, hub);
  await grant(home, hub, "local", ["instances.read"]);
  const page = await context.newPage();
  await page.goto(hub.origin + destination("local"));
  const frame = await ready(page);
  const rows = await list(page, frame);
  const ref = rows.find(row => !row.current).ref;
  let preparations = 0;
  await page.route("**/api/v1/views/module/entry", async route => {
    preparations++;
    const expected = route.request().postDataJSON().expected;
    assert.equal(typeof expected.instance, "string");
    assert.equal(typeof expected.grants, "object");
    await peer.restart();
    await route.continue();
  });
  const pending = call(frame, "open", { ref });
  await page.getByRole("dialog", { name: "Choose machine" }).getByRole("button", { name: "Peer", exact: true }).click();
  assert.equal(await pending, "denied");
  assert.equal(preparations, 1);
  assert.equal(await page.locator("#appLaunch").isVisible(), false);
  await page.unroute("**/api/v1/views/module/entry");
  await page.route("**/api/v1/views/module/entry", async route => {
    const [installed] = await (await page.request.get(`${hub.origin}/api/v1/nodes/studio/modules`)).json();
    await grant(page, hub, "studio", installed.granted_permissions.includes("storage") ? [] : ["storage"]);
    await route.continue();
  });
  const changedGrant = call(frame, "pick");
  await page.getByRole("dialog", { name: "Choose machine" }).getByRole("button", { name: "Peer", exact: true }).click();
  assert.equal(await changedGrant, "denied", "the reviewed grant set must survive through envelope preparation");
  assert.equal(await page.locator("#appLaunch").isVisible(), false);
  await page.unroute("**/api/v1/views/module/entry");
  const renewed = (await list(page, frame)).find(row => !row.current).ref;
  await grant(page, hub, "local", []);
  assert.equal(await call(frame, "open", { ref: renewed }), "denied");
  const config = join(peer.home, "config/config.toml");
  await writeFile(config, (await readFile(config, "utf8")).replace('machine_id = "studio"', 'machine_id = "replacement"'));
  await peer.restart();
  const picker = call(frame, "pick");
  const dialog = page.getByRole("dialog", { name: "Choose machine" });
  await dialog.waitFor();
  assert.equal(await dialog.getByRole("button", { name: "Peer", exact: true }).count(), 0);
  await dialog.getByRole("button", { name: "Cancel" }).click();
  assert.deepEqual(await picker, { cancelled: true });
});
