import assert from "node:assert/strict";
import { test } from "node:test";
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { machine } from "./fleet.mjs";
import { destinationPath } from "../destinations.js";

const descriptor = (node = "local", machine = node === "local" ? "desk" : node) =>
  ({ version: 1, hub: "desk", kind: "module", node, machine, module: "sample" });

async function browserFor(t) {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const context = await browser.newContext({ viewport: { width: 320, height: 740 } });
  context.setDefaultTimeout(10000);
  return context;
}
async function review(page, hub, node, permissions) {
  const [module] = await (await page.request.get(`${hub.origin}/api/v1/nodes/${node}/modules`)).json();
  const result = await page.request.post(`${hub.origin}/api/v1/nodes/${node}/modules/sample/permissions/reviewed`, {
    headers: { "X-Orqella": "1" }, data: { permission_revision: module.permission_revision, permissions },
  });
  assert.equal(result.ok(), true, await result.text());
}
async function ready(page) {
  const frame = page.frameLocator("main > iframe");
  await frame.locator("p", { hasText: "local:page:sample" }).waitFor();
  return frame;
}
async function draft(frame, text) {
  await frame.locator("body").evaluate(body => {
    if (!document.querySelector("#draft")) {
      const input = document.createElement("textarea"); input.id = "draft"; body.append(input);
    }
  });
  await frame.locator("#draft").fill(text);
}
async function beginPick(frame, params) {
  await frame.locator("body").evaluate((_, params) => {
    window.choice = undefined;
    window.orqella.call("system.pick_directory", params).then(
      result => { window.choice = result; }, () => { window.choice = { failed: true }; });
  }, params);
}
async function choice(frame) {
  await frame.locator("body").evaluate(() => new Promise(resolve => {
    const check = () => window.choice ? resolve() : requestAnimationFrame(check);
    check();
  }));
  return frame.locator("body").evaluate(() => window.choice);
}

test("folder picker binds local and remote selections, survives a read interruption and cancels on caller loss", { timeout: 60000 }, async t => {
  const peer = await machine(t, { machineId: "studio", version: "2.0.0", permissions: ["fs.pick"] });
  const hub = await machine(t, { machineId: "desk", permissions: ["fs.pick"], routes: [peer.routeAs("studio-route")] });
  const context = await browserFor(t);
  const page = await context.newPage();
  await hub.unlock(page, "/__orqella/recovery");
  await page.locator("#install").waitFor();
  await review(page, hub, "local", ["fs.pick"]);
  await review(page, hub, "studio", ["fs.pick"]);
  await page.goto(hub.origin + destinationPath(descriptor()));
  const frame = await ready(page);
  await draft(frame, "Keep folder caller");
  await beginPick(frame, { start: hub.folders });
  const picker = page.locator(".folder-picker");
  await picker.getByRole("button", { name: "only-1.0.0", exact: true }).click();
  await picker.getByRole("button", { name: "Choose this folder" }).click();
  assert.deepEqual(await choice(frame), { path: join(hub.folders, "only-1.0.0") });
  await beginPick(frame, { node: "studio", start: peer.folders });
  await picker.getByRole("button", { name: "only-2.0.0", exact: true }).waitFor();
  assert.equal(await picker.getByRole("button", { name: "only-1.0.0" }).count(), 0);
  let interrupted = true;
  await page.route("**/nodes/studio/fs/dirs?**", route => interrupted
    ? route.fulfill({ status: 503, body: "Temporary interruption" }) : route.continue());
  await picker.getByRole("button", { name: "Choose this folder" }).click();
  await picker.getByRole("status").filter({ hasText: "Cannot verify" }).waitFor();
  assert.equal(await picker.getByRole("button", { name: "Choose this folder" }).isDisabled(), true);
  interrupted = false;
  await picker.getByRole("button", { name: "Go", exact: true }).click();
  await picker.getByRole("button", { name: "only-2.0.0", exact: true }).waitFor();
  await picker.getByRole("button", { name: "Choose this folder" }).click();
  assert.deepEqual(await choice(frame), { path: peer.folders });
  await page.unroute("**/nodes/studio/fs/dirs?**");
  assert.equal(await frame.locator("#draft").inputValue(), "Keep folder caller");
  await beginPick(frame, { node: "studio", start: peer.folders });
  await picker.getByRole("button", { name: "Cancel", exact: true }).click();
  assert.deepEqual(await choice(frame), { cancelled: true });
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);

  const remote = await context.newPage();
  await remote.goto(hub.origin + destinationPath(descriptor("studio")));
  const remoteFrame = await ready(remote);
  await beginPick(remoteFrame, { node: "local", start: peer.folders });
  await remote.locator(".folder-picker").getByRole("button", { name: "only-2.0.0", exact: true }).waitFor();
  await remote.locator(".folder-picker").getByRole("button", { name: "Choose this folder" }).click();
  assert.deepEqual(await choice(remoteFrame), { path: peer.folders }, "peer-local means the caller's computer");
  await beginPick(remoteFrame, { node: "desk", start: hub.folders });
  assert.deepEqual(await choice(remoteFrame), { failed: true });
  assert.equal(await remote.locator(".folder-picker").count(), 0);

  await beginPick(frame, { start: hub.folders });
  await picker.getByRole("button", { name: "only-1.0.0", exact: true }).waitFor();
  await page.route("**/__orqella/session", route => route.fulfill({
    json: { privileged: false, dashboard: true, session_revision: null },
  }));
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await page.locator("#status", { hasText: "Sign in" }).waitFor();
  assert.equal(await picker.count(), 0);
});

test("checked module and hook links open independently and preserve both caller and destination documents", { timeout: 60000 }, async t => {
  const studio = await machine(t, { machineId: "studio", version: "3.0.0", apps: true });
  const owner = await machine(t, { machineId: "owner", version: "2.0.0", apps: true,
    permissions: ["agent"], routes: [studio.routeAs("production")] });
  const hub = await machine(t, { machineId: "desk", routes: [owner.routeAs("owner-route"), studio.routeAs("different-alias")] });
  const context = await browserFor(t);
  const home = await context.newPage();
  await hub.unlock(home, "/__orqella/recovery");
  await home.locator("#install").waitFor();
  await review(home, hub, "owner", ["agent"]);
  const page = await context.newPage();
  await page.goto(hub.origin + destinationPath(descriptor("owner")));
  const frame = await ready(page);
  await draft(frame, "Caller draft");
  await home.close();
  const call = (method, params) => frame.locator("body").evaluate(async (_, { method, params }) =>
    window.orqella.call(method, params), { method, params });
  await call("module.open", { path: "/?private=self" });
  let link = await page.locator("#appLaunch").getAttribute("href");
  assert.equal(link.includes("private"), false);
  assert.match(link, /node=owner/);
  assert.equal(await frame.locator("#draft").inputValue(), "Caller draft");
  await call("modules.open", { module: "sample", node: "production", path: "/?private=navigation" });
  link = await page.locator("#appLaunch").getAttribute("href");
  assert.match(link, /node=studio/);
  assert.equal(link.includes("navigation"), false);
  const child = await context.newPage();
  let initialReadUnavailable = true, consumptions = 0;
  child.on("request", request => {
    if (new URL(request.url()).pathname === "/api/v1/views/module/entry/consume") consumptions++;
  });
  await child.route("**/api/v1/nodes/studio/modules?**", route => initialReadUnavailable
    ? route.fulfill({ status: 503, body: "Temporary inventory interruption" }) : route.continue());
  await child.goto(hub.origin + link);
  await child.locator("#status", { hasText: "Could not open this destination" }).waitFor();
  initialReadUnavailable = false;
  await child.locator("#retry").click();
  const childFrame = await ready(child);
  assert.equal(consumptions, 1, "inventory retry never consumes the private launch twice");
  assert.equal(await childFrame.locator("body").evaluate(() => location.search.includes("private=navigation")), true);
  assert.equal(new URL(child.url()).hash, "");
  await draft(childFrame, "Destination draft");
  const iframe = await child.locator("main > iframe").getAttribute("src");
  await studio.restart();
  await childFrame.locator("body").evaluate(async () => {
    for (let attempt = 0; attempt < 150; attempt++) {
      try { await window.orqella.call("module.info"); return; } catch {}
      await new Promise(resolve => setTimeout(resolve, 100));
    }
    throw new Error("Module did not resume");
  });
  assert.equal(await child.locator("main > iframe").getAttribute("src"), iframe);
  assert.equal(await childFrame.locator("#draft").inputValue(), "Destination draft");
  assert.equal(await frame.locator("#draft").inputValue(), "Caller draft");
  await call("hooks.run", { name: "conversation.open", params: { node: "production", session: "private-session" } });
  link = await page.locator("#appLaunch").getAttribute("href");
  assert.equal(link.includes("private-session"), false);
  await page.close();
  const viewer = await context.newPage();
  await viewer.goto(hub.origin + link);
  const viewerFrame = await ready(viewer);
  assert.equal(await viewerFrame.locator("body").evaluate(() => new URLSearchParams(location.search).get("session")), "private-session");
  const replay = await context.newPage();
  await replay.goto(hub.origin + link);
  await replay.locator("#status", { hasText: "fresh link" }).waitFor();
  await replay.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  assert.equal(await replay.locator("iframe").count(), 0, "failed entry never falls back to the module root");
});

test("folder reads and module envelopes reject changed identities, installations and other sessions", { timeout: 60000 }, async t => {
  const peer = await machine(t, { machineId: "studio" });
  const hub = await machine(t, { machineId: "desk", routes: [peer.routeAs("studio-route")] });
  const context = await browserFor(t);
  const page = await context.newPage();
  await hub.unlock(page, "/__orqella/recovery");
  await page.locator("#install").waitFor();
  const target = { node: "studio", machine: "studio", module: "sample" };
  const post = (suffix, data, client = page) => client.request.post(`${hub.origin}/api/v1/views/module/entry${suffix}`, {
    headers: { "X-Orqella": "1" }, data,
  });
  const prepare = async () => {
    const result = await post("", { target, path: "/?private=fixture" });
    assert.equal(result.ok(), true, await result.text());
    assert.equal(result.headers()["cache-control"], "no-store");
    return (await result.json()).code;
  };
  const code = await prepare();
  const otherContext = await browserFor(t);
  const other = await otherContext.newPage();
  await hub.unlock(other, "/__orqella/recovery");
  await other.locator("#install").waitFor();
  assert.equal((await post("/consume", { target, code }, other)).status(), 403);
  assert.equal((await post("/consume", { target, code })).ok(), true);
  assert.equal((await post("/consume", { target, code })).status(), 409);
  assert.equal((await post("", { target: { ...target, machine: "wrong" }, path: "/" })).status(), 409);
  assert.equal((await post("", { target, path: "//example.org" })).status(), 400);
  const beforeRestart = await prepare();
  await peer.restart();
  assert.equal((await post("/consume", { target, code: beforeRestart })).status(), 409, "fresh launch required after instance change");
  const beforeReplacement = await prepare();
  const config = join(peer.home, "config/config.toml");
  await writeFile(config, (await readFile(config, "utf8")).replace('machine_id = "studio"', 'machine_id = "replacement"'));
  await peer.restart();
  const directories = await page.request.get(`${hub.origin}/api/v1/nodes/studio/fs/dirs?expected_machine=studio&path=${encodeURIComponent(peer.folders)}`,
    { headers: { "X-Orqella": "1" } });
  assert.equal(directories.status(), 409);
  assert.equal((await post("/consume", { target, code: beforeReplacement })).status(), 409);
  assert.equal((await post("", { target, path: "/" })).status(), 409);
});

test("board cards use the same picker and checked links and retire selection when permission is withdrawn", { timeout: 60000 }, async t => {
  const peer = await machine(t, { machineId: "studio", version: "2.0.0", permissions: ["fs.pick"] });
  const hub = await machine(t, { machineId: "desk", routes: [peer.routeAs("studio-route")] });
  const context = await browserFor(t);
  const home = await context.newPage();
  await hub.unlock(home, "/__orqella/recovery");
  await home.locator("#install").waitFor();
  await review(home, hub, "studio", ["fs.pick"]);
  const workspace = await (await home.request.get(hub.origin + "/api/v1/dashboards")).json();
  const saved = await home.request.put(hub.origin + "/api/v1/dashboards", {
    headers: { "X-Orqella": "1" }, data: { revision: workspace.revision,
      dashboards: [...workspace.dashboards, { id: "service-board", name: "Service board", visible: { "studio:sample": true } }] },
  });
  assert.equal(saved.ok(), true, await saved.text());
  const page = await context.newPage();
  await page.goto(hub.origin + destinationPath({ version: 1, hub: "desk", kind: "board", board: "service-board" }));
  const frame = page.frameLocator('[data-card="studio:sample"] iframe');
  await frame.locator("p", { hasText: "local:overview:sample:2.0.0" }).waitFor();
  await draft(frame, "Retain board card");
  await home.close();
  await beginPick(frame, { start: peer.folders });
  await page.locator(".folder-picker").getByRole("button", { name: "only-2.0.0", exact: true }).click();
  await page.locator(".folder-picker").getByRole("button", { name: "Choose this folder" }).click();
  assert.deepEqual(await choice(frame), { path: join(peer.folders, "only-2.0.0") });
  await frame.locator("body").evaluate(async () => window.orqella.call("modules.open", {
    module: "sample", node: "local", path: "/?private=board",
  }));
  await page.locator("#appLaunch").waitFor();
  const link = await page.locator("#appLaunch").getAttribute("href");
  assert.match(link, /node=studio/);
  assert.equal(link.includes("private"), false);
  assert.equal(await frame.locator("#draft").inputValue(), "Retain board card");
  await beginPick(frame, { start: peer.folders });
  await page.locator(".folder-picker").getByRole("button", { name: "only-2.0.0", exact: true }).waitFor();
  await review(page, hub, "studio", []);
  await page.locator(".folder-picker").waitFor({ state: "detached" });
  assert.deepEqual(await choice(frame), { failed: true });
  assert.equal(await frame.locator("#draft").inputValue(), "Retain board card");
});
