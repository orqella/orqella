import assert from "node:assert/strict";
import { test } from "node:test";
import { readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { once } from "node:events";
import { join } from "node:path";
import { machine } from "./fleet.mjs";
import { destinationPath } from "../destinations.js";

const local = { version: 1, hub: "host-fixture", kind: "module", node: "local", machine: "host-fixture", module: "sample" };

async function application(t, name) {
  const requests = [];
  const server = createServer((req, res) => {
    requests.push({ path: req.url, method: req.method });
    res.writeHead(200, { "Content-Type": "text/html" });
    res.end(`<p>${name}</p><textarea id="draft"></textarea>`);
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => { server.closeAllConnections(); server.close(); });
  return { port: server.address().port, requests };
}
async function recoveryRows(page) {
  return page.evaluate(async () => {
    const { openRecoveryStore } = await import("/__orqella/view-assets/recovery-store.js");
    const store = openRecoveryStore();
    try { return await store.list(); } finally { await store.close(); }
  });
}

test("built-in module entry survives closing Home and a recoverable interruption", { timeout: 30000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const hub = await machine(t, { machineId: local.hub });
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const context = await browser.newContext({ viewport: { width: 320, height: 740 } });
  const home = await context.newPage();
  await home.goto(hub.origin);
  const page = await context.newPage();
  page.setDefaultTimeout(5000);
  const errors = [], requests = [];
  page.on("pageerror", error => errors.push(error.message));
  page.on("request", request => requests.push(new URL(request.url()).pathname));
  const path = destinationPath(local);
  const response = await fetch(hub.origin + path);
  assert.match(await response.text(), /Opening app · Orqella/);
  assert.equal(response.headers.get("referrer-policy"), "no-referrer");
  await hub.unlock(page, path);
  const frame = page.frameLocator("main > iframe");
  await frame.locator("p", { hasText: "local:page:sample:1.0.0" }).waitFor();
  await page.waitForFunction(() => document.querySelector("aside").hidden);
  assert.equal(new URL(page.url()).hash, "", "bootstrap proof is consumed");
  assert.equal(new URL(page.url()).pathname, "/__orqella/view/v1");
  await frame.locator("body").evaluate(body => {
    const input = document.createElement("textarea");
    input.id = "draft";
    body.append(input);
  });
  await frame.locator("#draft").fill("Keep this work");
  const documents = requests.filter(path => path === "/m/sample/").length;
  await home.close();
  assert.equal(await frame.locator("#draft").inputValue(), "Keep this work");

  let interrupted = true;
  await page.route("**/__orqella/session", route => interrupted
    ? route.fulfill({ status: 503, body: "Temporary interruption" }) : route.continue());
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await page.locator("#status", { hasText: "Your app is paused" }).waitFor();
  interrupted = false;
  await page.click("#retry");
  await page.waitForFunction(() => document.querySelector("aside").hidden);
  assert.equal(await frame.locator("#draft").inputValue(), "Keep this work");
  assert.equal(requests.filter(path => path === "/m/sample/").length, documents, "resume keeps the document");
  assert.equal(requests.includes("/api/v1/shell/products"), false, "no Focus or dashboard chooser dependency");
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  await page.unroute("**/__orqella/session");
  await page.route("**/__orqella/session", route => route.fulfill({
    json: { privileged: false, dashboard: true, session_revision: null },
  }));
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await page.locator("#status", { hasText: "Sign in to this hub" }).waitFor();
  assert.equal(await page.locator("main > iframe").count(), 0, "terminal session loss clears private content");
  assert.deepEqual(errors, []);
});

test("built-in entries stop before module reads when sign-in or hub identity is missing", { timeout: 30000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const hub = await machine(t, { machineId: local.hub });
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage();
  page.setDefaultTimeout(5000);
  const requests = [];
  page.on("request", request => requests.push(new URL(request.url()).pathname));
  await page.goto(hub.origin + destinationPath(local));
  await page.locator("#status", { hasText: "Sign in to this hub" }).waitFor();
  assert.equal(requests.some(path => path.startsWith("/api/") || path.startsWith("/m/")), false);
  await hub.unlock(page, destinationPath({ ...local, hub: "other-hub", machine: "other-hub" }));
  await page.locator("#status", { hasText: "different hub" }).waitFor();
  assert.equal(requests.some(path => path.includes("/modules") || path.startsWith("/m/")), false);
  assert.equal(await page.locator("main > iframe").count(), 0);
  await page.goto(hub.origin + destinationPath({ ...local, module: "missing" }));
  await page.locator("#status", { hasText: "unavailable on this computer" }).waitFor();
  assert.equal(await page.locator("main > iframe").count(), 0);
  await page.goto(hub.origin + destinationPath({ version: 1, hub: local.hub, kind: "board", board: "default" }));
  await page.locator("#status", { hasText: "board is no longer available" }).waitFor();
  assert.equal((await fetch(hub.origin + "/__orqella/view-assets/unknown.js")).status, 404);
});

test("independent board keeps per-machine documents through layout changes, detail navigation and peer restart", { timeout: 60000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const peer = await machine(t, { machineId: "studio", version: "2.0.0" });
  const other = await machine(t, { machineId: "other", version: "3.0.0" });
  const hub = await machine(t, { machineId: local.hub, routes: [peer.routeAs("studio-route"), other.routeAs("other-route")] });
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const context = await browser.newContext({ viewport: { width: 1100, height: 850 } });
  const home = await context.newPage();
  await hub.unlock(home, "/__orqella/recovery");
  async function request(path, method = "GET", data) {
    const result = await home.request.fetch(hub.origin + path, { method, data, headers: { "X-Orqella": "1" } });
    assert.equal(result.ok(), true, await result.text());
    return result.json();
  }
  const workspace = await request("/api/v1/dashboards");
  const order = ["sample", "studio:sample", "other:sample", "missing:sample"];
  await request("/api/v1/dashboards", "PUT", {
    revision: workspace.revision,
    dashboards: [...workspace.dashboards, { id: "ops", name: "Operations", visible: Object.fromEntries(order.map(key => [key, true])) }],
    initialLayouts: { ops: {
      desktop: { columns: 4, order, sizes: { "studio:sample": { width: 2, height: 4 } },
        positions: { sample: { x: 0, y: 0 }, "studio:sample": { x: 2, y: 0 } } },
      mobile: { order: order.slice().reverse() },
    } },
  });
  const page = await context.newPage();
  page.setDefaultTimeout(12000);
  const requests = [], errors = [];
  page.on("request", request => requests.push({ url: new URL(request.url()), method: request.method() }));
  page.on("pageerror", error => errors.push(error.message));
  await page.goto(hub.origin + destinationPath({ version: 1, hub: local.hub, kind: "board", board: "ops" }));
  const frame = key => page.frameLocator(`[data-card="${key}"] iframe`);
  for (const [key, version] of [["sample", "1.0.0"], ["studio:sample", "2.0.0"], ["other:sample", "3.0.0"]]) {
    await frame(key).locator("p", { hasText: `local:overview:sample:${version}` }).waitFor();
    await frame(key).locator("body").evaluate((body, key) => {
      const input = document.createElement("textarea");
      input.id = "draft"; input.value = key; body.append(input);
    }, key);
  }
  await page.locator('[data-card="missing:sample"]', { hasText: "unavailable" }).waitFor();
  assert.equal(await page.locator('[data-card="missing:sample"] iframe').count(), 0);
  assert.equal(await page.locator('[data-card="studio:sample"]').evaluate(el => el.style.gridColumn), "3 / span 2");
  assert.equal(await page.locator('[data-card="studio:sample"]').evaluate(el => el.style.gridRow), "1 / span 4");
  const documents = () => requests.filter(({ url }) => /^\/(?:n\/[^/]+\/)?m\/sample\/overview$/.test(url.pathname)).length;
  const opened = documents();
  assert.ok(opened >= 3);
  await home.close();
  await page.locator('[data-card="studio:sample"]').getByRole("button", { name: "Open", exact: true }).click();
  await page.frameLocator(".board-detail iframe").locator("p", { hasText: "local:page:sample:2.0.0" }).waitFor();
  await page.getByRole("button", { name: "Back to board" }).click();
  assert.equal(await frame("studio:sample").locator("#draft").inputValue(), "studio:sample");
  await page.setViewportSize({ width: 320, height: 740 });
  await page.waitForFunction(() => document.querySelector('[data-card="missing:sample"]').style.order === "0");
  assert.equal(await page.locator('[data-card="missing:sample"]').evaluate(el => el.style.order), "0");
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  await page.setViewportSize({ width: 1100, height: 850 });
  const saved = await (await page.request.get(hub.origin + "/api/v1/dashboards")).json();
  const changed = await page.request.put(hub.origin + "/api/v1/dashboards/ops/layout/desktop", {
    headers: { "X-Orqella": "1" }, data: { revision: saved.layoutRevisions.ops.desktop,
      layout: { columns: 4, order: order.slice().reverse() } },
  });
  assert.equal(changed.ok(), true, await changed.text());
  await page.getByRole("button", { name: "Refresh board", exact: true }).click();
  await page.waitForFunction(() => document.querySelector('[data-card="missing:sample"]').style.order === "0");
  assert.equal(documents(), opened, "layout and detail changes retain overview documents");
  await peer.stop();
  await page.locator('[data-card="studio:sample"]', { hasText: "card is paused" }).waitFor();
  assert.equal(await frame("sample").locator("body").evaluate(async () => (await window.orqella.call("module.info")).version), "1.0.0");
  assert.equal(await frame("other:sample").locator("#draft").inputValue(), "other:sample");
  await peer.restart();
  await page.waitForFunction(() => document.querySelector('[data-card="studio:sample"] > p').hidden);
  assert.equal(await frame("studio:sample").locator("#draft").inputValue(), "studio:sample");
  assert.equal(await frame("studio:sample").locator("body").evaluate(async () => (await window.orqella.call("module.info")).version), "2.0.0");
  assert.equal(documents(), opened, "peer restart retains all overview documents");
  let interrupted = true;
  await page.route("**/__orqella/session", route => interrupted
    ? route.fulfill({ status: 503, body: "Temporary interruption" }) : route.continue());
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await page.locator("#status", { hasText: "Connection interrupted" }).waitFor();
  interrupted = false;
  await page.click("#retry");
  await page.waitForFunction(() => document.querySelector("aside").hidden);
  assert.equal(await frame("sample").locator("#draft").inputValue(), "sample");
  assert.equal(await frame("studio:sample").locator("#draft").inputValue(), "studio:sample");
  assert.equal(documents(), opened, "hub interruption retains all overview documents");
  await page.unroute("**/__orqella/session");

  await peer.stop();
  const config = join(peer.home, "config/config.toml");
  const original = await readFile(config, "utf8");
  await writeFile(config, original.replace('machine_id = "studio"', 'machine_id = "replacement"'));
  const unverified = page.waitForResponse(response =>
    /\/api\/v1\/nodes\/studio\/(?:modules|module-access)$/.test(new URL(response.url()).pathname) &&
    response.status() === 409);
  await peer.restart();
  await unverified;
  await page.locator('[data-card="studio:sample"]', { hasText: "card is paused" }).waitFor();
  assert.equal(await frame("studio:sample").locator("#draft").inputValue(), "studio:sample");
  assert.equal(documents(), opened, "a replacement identity cannot remount or substitute a card");
  const inventories = requests.filter(({ url }) => /^\/api\/v1\/nodes\/[^/]+\/(?:modules|module-access)$/.test(url.pathname));
  assert.ok(inventories.some(({ url }) => url.pathname.endsWith("/module-access")));
  assert.ok(inventories.every(({ url }) => {
    const node = url.pathname.split("/")[4];
    return url.searchParams.get("expected_machine") === (node === "local" ? local.hub : node);
  }));
  assert.equal(requests.some(({ method, url }) => method !== "GET" && url.pathname.startsWith("/api/v1/dashboards")), false,
    "the host never writes a projected layout");
  assert.deepEqual(errors, []);

  await page.route("**/__orqella/session", route => route.fulfill({
    json: { privileged: false, dashboard: true, session_revision: null },
  }));
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await page.locator("#status", { hasText: "Sign in to this hub" }).waitFor();
  assert.equal(await page.locator("main iframe").count(), 0);
});

test("board entry preserves unavailable slots and refreshes confirmed visibility and deletion", { timeout: 30000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const peer = await machine(t, { machineId: "replacement", version: "2.0.0" });
  const hub = await machine(t, { machineId: local.hub, routes: [peer.routeAs("saved", "studio")] });
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage();
  page.setDefaultTimeout(7000);
  await hub.unlock(page, "/__orqella/recovery");
  async function update(dashboards) {
    const workspace = await (await page.request.get(hub.origin + "/api/v1/dashboards")).json();
    const result = await page.request.put(hub.origin + "/api/v1/dashboards", {
      headers: { "X-Orqella": "1" }, data: { revision: workspace.revision, dashboards },
    });
    assert.equal(result.ok(), true, await result.text());
  }
  const board = { id: "ops", name: "Ops", visible: { sample: true, "studio:sample": true } };
  await update([board]);
  await page.goto(hub.origin + destinationPath({ version: 1, hub: local.hub, kind: "board", board: "ops" }));
  await page.frameLocator('[data-card="sample"] iframe').locator("p", { hasText: "local:overview:sample:1.0.0" }).waitFor();
  await page.locator('[data-card="studio:sample"]', { hasText: "unavailable" }).waitFor();
  assert.equal(await page.locator('[data-card="studio:sample"] iframe').count(), 0);
  await page.route("**/api/v1/dashboards", route => route.fulfill({ status: 503, body: "Temporary outage" }));
  await page.getByRole("button", { name: "Refresh board", exact: true }).click();
  await page.locator("#status", { hasText: "open cards are retained" }).waitFor();
  assert.equal(await page.locator('[data-card="sample"] iframe').count(), 1);
  await page.unroute("**/api/v1/dashboards");
  await update([{ ...board, visible: { sample: false, "studio:sample": true } }]);
  await page.getByRole("button", { name: "Refresh board", exact: true }).click();
  await page.locator('[data-card="sample"]').waitFor({ state: "detached" });
  await update([]);
  await page.getByRole("button", { name: "Refresh board", exact: true }).click();
  await page.locator("#status", { hasText: "board is no longer available" }).waitFor();
  assert.equal(await page.locator("[data-card]").count(), 0);
});

test("remote entry pins the exact machine and retains its document across peer restart", { timeout: 45000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const peer = await machine(t, { machineId: "studio", version: "2.0.0" });
  const namesake = await machine(t, { machineId: "other", version: "3.0.0" });
  const hub = await machine(t, {
    machineId: local.hub, routes: [peer.routeAs("studio-route"), namesake.routeAs("other-route")],
  });
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const context = await browser.newContext();
  const home = await context.newPage();
  await home.goto(hub.origin);
  const page = await context.newPage();
  page.setDefaultTimeout(12000);
  const requests = [], errors = [];
  page.on("request", request => requests.push(new URL(request.url())));
  page.on("pageerror", error => errors.push(error.message));
  await hub.unlock(page, destinationPath({ ...local, node: "studio", machine: "studio" }));
  const frame = page.frameLocator("main > iframe");
  await frame.locator("p", { hasText: "local:page:sample:2.0.0" }).waitFor();
  await page.waitForFunction(() => document.querySelector("aside").hidden);
  assert.equal(await frame.locator("body").evaluate(() => window.orqella.context.module.remote_node), "studio");
  await frame.locator("body").evaluate(body => {
    const input = document.createElement("textarea");
    input.id = "draft";
    input.value = "Remote work";
    body.append(input);
  });
  const documents = () => requests.filter(url => url.pathname === "/n/studio/m/sample/").length;
  const opened = documents();
  assert.ok(opened > 0);
  await home.close();
  await peer.stop();
  await page.locator("#status", { hasText: "Your app is paused" }).waitFor();
  assert.equal(await frame.locator("#draft").inputValue(), "Remote work");
  await peer.restart();
  await page.waitForFunction(() => document.querySelector("aside").hidden);
  assert.equal(await frame.locator("#draft").inputValue(), "Remote work");
  assert.equal(documents(), opened, "peer restart revalidates the existing document");
  assert.equal(await frame.locator("body").evaluate(async () =>
    (await window.orqella.call("module.info")).version), "2.0.0", "RPC resumes on the same target");
  assert.equal(requests.some(url => url.pathname === "/m/sample/" || url.pathname.startsWith("/n/other/m/")), false);
  const checked = requests.filter(url => ["/api/v1/nodes/studio/modules", "/api/v1/nodes/studio/module-access"].includes(url.pathname));
  assert.ok(checked.some(url => url.pathname.endsWith("/module-access")));
  assert.ok(checked.every(url => url.searchParams.get("expected_machine") === "studio"));

  // Change only the synthetic fixture's machine identity at the same address.
  // A retained view must stay paused rather than adopting that replacement.
  await peer.stop();
  const config = join(peer.home, "config/config.toml");
  const original = await readFile(config, "utf8");
  await writeFile(config, original.replace('machine_id = "studio"', 'machine_id = "replacement"'));
  const unverified = page.waitForResponse(response =>
    ["/api/v1/nodes/studio/modules", "/api/v1/nodes/studio/module-access"].includes(new URL(response.url()).pathname) &&
    response.status() === 409);
  await peer.restart();
  await unverified;
  await page.locator("#status", { hasText: "Your app is paused" }).waitFor();
  assert.equal(await frame.locator("#draft").inputValue(), "Remote work");
  assert.equal(documents(), opened);
  assert.deepEqual(errors, []);
});

test("remote entry refuses a mismatched bookmark or live peer identity without local fallback", { timeout: 30000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const peer = await machine(t, { machineId: "replacement", version: "2.0.0" });
  const hub = await machine(t, { machineId: local.hub, routes: [peer.routeAs("saved-route", "studio")] });
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage();
  page.setDefaultTimeout(7000);
  const requests = [];
  page.on("request", request => requests.push(new URL(request.url()).pathname));
  await hub.unlock(page, destinationPath({ ...local, node: "studio", machine: "studio" }));
  await page.locator("#status", { hasText: "Cannot verify the bookmarked computer" }).waitFor();
  await page.goto(hub.origin + destinationPath({ ...local, node: "studio", machine: "another-machine" }));
  await page.locator("#status", { hasText: "Cannot verify the bookmarked computer" }).waitFor();
  assert.equal(await page.locator("main > iframe").count(), 0);
  assert.equal(requests.some(path => path.startsWith("/m/") || /^\/n\/[^/]+\/m\//.test(path)), false);
  assert.equal((await fetch(hub.origin + "/api/v1/nodes/studio/modules?expected_machine=studio")).status, 401);
});


test("Open another view forks module recovery without copying private launch data and hides on lock", { timeout: 60000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const hub = await machine(t, { machineId: "desk", instances: "recovery" });
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const context = await browser.newContext();
  context.setDefaultTimeout(12000);
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  await hub.unlock(page, "/__orqella/recovery");
  await page.locator("#install").waitFor();
  const descriptor = { version: 1, hub: "desk", kind: "module", node: "local", machine: "desk", module: "sample" };
  const prepared = await page.request.post(hub.origin + "/api/v1/views/module/entry", {
    headers: { "X-Orqella": "1" },
    data: { target: { node: "local", machine: "desk", module: "sample" }, path: "/?item=secret" },
  });
  assert.equal(prepared.ok(), true, await prepared.text());
  const { code } = await prepared.json();
  let release, requested;
  const held = new Promise(resolve => { release = resolve; });
  const loading = new Promise(resolve => { requested = resolve; });
  let first = true;
  await page.route("**/api/v1/nodes/local/modules?**", async route => {
    if (first) { first = false; requested(); await held; }
    await route.continue();
  });
  const navigation = page.goto(hub.origin + destinationPath(descriptor) + `#orqella_module_launch=${code}`);
  await loading;
  const action = page.locator("#openAnotherView");
  assert.equal(await action.isVisible(), false, "hidden until the verified surface is ready");
  assert.equal(await action.getAttribute("href"), null);
  release();
  await navigation;
  const frame = page.frameLocator("main > iframe");
  await frame.locator("p", { hasText: "local:page:sample:1.0.0" }).waitFor();
  await frame.locator("#draft:not(:disabled)").waitFor();
  await action.waitFor();
  await page.unroute("**/api/v1/nodes/local/modules?**");
  const link = await action.getAttribute("href");
  assert.equal(link, destinationPath(descriptor));
  assert.equal(await action.getAttribute("target"), "_blank");
  assert.equal(await action.getAttribute("rel"), "noopener noreferrer");
  for (const privatePart of [code, "secret", "item=", "orqella_module_launch"]) {
    assert.equal(link.includes(privatePart), false);
  }
  assert.equal(new URL(page.url()).hash, "");
  assert.equal(await frame.locator("body").evaluate(() => location.search.includes("item=secret")), true);
  await frame.getByLabel("Draft", { exact: true }).fill("Source draft");
  await frame.locator("body").evaluate(() => window.saveDraft());
  await frame.locator("#saved", { hasText: "Saved" }).waitFor();
  const sourceRoot = await page.evaluate(() => history.state.orqellaView);
  assert.match(sourceRoot, /^[a-f0-9-]{36}$/);
  await page.evaluate(() => { window.__sourceFrame = document.querySelector("main > iframe"); });
  const sourceSrc = await page.locator("main > iframe").getAttribute("src");
  const [other] = await Promise.all([context.waitForEvent("page"), action.click()]);
  other.setDefaultTimeout(12000);
  const otherErrors = [];
  other.on("pageerror", error => otherErrors.push(error.message));
  const otherFrame = other.frameLocator("main > iframe");
  await otherFrame.locator("p", { hasText: "local:page:sample:1.0.0" }).waitFor();
  await otherFrame.locator("#draft:not(:disabled)").waitFor();
  await other.locator("#openAnotherView").waitFor();
  assert.equal(new URL(other.url()).hash, "");
  assert.equal(new URL(other.url()).pathname, "/__orqella/view/v1");
  assert.equal(new URL(other.url()).search, new URL(hub.origin + destinationPath(descriptor)).search);
  assert.equal(await other.locator("#openAnotherView").getAttribute("href"), destinationPath(descriptor));
  const otherRoot = await other.evaluate(() => history.state.orqellaView);
  assert.match(otherRoot, /^[a-f0-9-]{36}$/);
  assert.notEqual(otherRoot, sourceRoot);
  assert.equal(JSON.stringify(await other.evaluate(() => history.state)).includes(sourceRoot), false);
  assert.equal(await page.evaluate(() => history.state.orqellaView), sourceRoot);
  assert.equal(await page.evaluate(() =>
    window.__sourceFrame === document.querySelector("main > iframe") && window.__sourceFrame.isConnected), true);
  assert.equal(await page.locator("main > iframe").getAttribute("src"), sourceSrc);
  assert.equal(await frame.getByLabel("Draft", { exact: true }).inputValue(), "Source draft");
  await otherFrame.getByLabel("Draft", { exact: true }).fill("Other view draft");
  await otherFrame.locator("body").evaluate(() => window.saveDraft());
  await otherFrame.locator("#saved", { hasText: "Saved" }).waitFor();
  const saved = await recoveryRows(page);
  const sourceRow = saved.find(row => row.root === sourceRoot);
  const otherRow = saved.find(row => row.root === otherRoot);
  assert.ok(sourceRow && otherRow);
  assert.equal(sourceRow.state.text, "Source draft");
  assert.equal(otherRow.state.text, "Other view draft");
  assert.equal(await frame.getByLabel("Draft", { exact: true }).inputValue(), "Source draft");
  assert.equal(await otherFrame.getByLabel("Draft", { exact: true }).inputValue(), "Other view draft");
  await page.route("**/__orqella/session", route => route.fulfill({
    json: { privileged: false, dashboard: true, session_revision: null },
  }));
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await page.locator("#status", { hasText: "Sign in to this hub" }).waitFor();
  assert.equal(await action.isVisible(), false);
  assert.equal(await action.getAttribute("href"), null);
  assert.equal(await page.locator("main iframe").count(), 0);
  assert.deepEqual(errors, []);
  assert.deepEqual(otherErrors, []);
});

test("forwarded app Open another view keeps only the canonical descriptor and bypasses native focus", { timeout: 60000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const upstream = await application(t, "Forwarded app");
  const hub = await machine(t, { machineId: "desk", apps: upstream.port, permissions: ["app.open"] });
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const context = await browser.newContext();
  await context.addInitScript(() => {
    window.OrqellaClient = Object.freeze({
      version: 1, client: "browser",
      async focusApp() {
        window.__focusCalls = (window.__focusCalls || 0) + 1;
        return true;
      },
    });
  });
  const setup = await context.newPage();
  setup.setDefaultTimeout(12000);
  await hub.unlock(setup, "/__orqella/recovery");
  await setup.locator("#install").waitFor();
  const [installed] = await (await setup.request.get(hub.origin + "/api/v1/nodes/local/modules")).json();
  const reviewed = await setup.request.post(hub.origin + "/api/v1/nodes/local/modules/sample/permissions/reviewed", {
    headers: { "X-Orqella": "1" },
    data: { permission_revision: installed.permission_revision, permissions: ["app.open"] },
  });
  assert.equal(reviewed.ok(), true, await reviewed.text());
  const prepared = await setup.request.post(hub.origin + "/api/v1/apps/entry", {
    headers: { "X-Orqella": "1" },
    data: { node: "local", mount: "demo", machine: "desk", path: "/private/work?item=secret",
      handoff: "/login?proof=synthetic" },
  });
  assert.equal(prepared.ok(), true, await prepared.text());
  const { code } = await prepared.json();
  await setup.close();
  const descriptor = { version: 1, hub: "desk", kind: "app", node: "local", machine: "desk", mount: "demo" };
  const page = await context.newPage();
  page.setDefaultTimeout(12000);
  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  await page.goto(hub.origin + destinationPath(descriptor) + `#orqella_launch=${code}`);
  const frame = page.frameLocator("main > iframe");
  await frame.getByText("Forwarded app", { exact: true }).waitFor();
  await page.waitForFunction(() => document.querySelector("aside").hidden);
  const action = page.getByRole("link", { name: "Open another view", exact: true });
  await action.waitFor();
  const link = await action.getAttribute("href");
  assert.equal(link, destinationPath(descriptor) + "#orqella_duplicate=1");
  assert.equal(await action.getAttribute("target"), "_blank");
  assert.equal(await action.getAttribute("rel"), "noopener noreferrer");
  for (const privatePart of [code, "synthetic", "private", "orqella_launch"]) {
    assert.equal(link.includes(privatePart), false);
  }
  assert.equal(new URL(page.url()).hash, "");
  assert.equal(await page.evaluate(() => JSON.stringify(history.state)), "null");
  assert.equal(await page.evaluate(() => window.__focusCalls || 0), 0);
  const handoffs = () => upstream.requests.filter(request =>
    request.method === "GET" && request.path === "/login?proof=synthetic").length;
  const privatePaths = () => upstream.requests.filter(request =>
    request.method === "GET" && request.path.startsWith("/private/work")).length;
  const roots = () => upstream.requests.filter(request =>
    request.method === "GET" && request.path === "/").length;
  assert.equal(handoffs(), 1);
  assert.equal(privatePaths(), 1);
  const rootCount = roots();
  await frame.locator("#draft").fill("Source app work");
  await page.evaluate(() => { window.__sourceAppFrame = document.querySelector("main > iframe"); });
  const [other] = await Promise.all([context.waitForEvent("page"), action.click()]);
  other.setDefaultTimeout(12000);
  const otherErrors = [];
  other.on("pageerror", error => otherErrors.push(error.message));
  const otherFrame = other.frameLocator("main > iframe");
  await otherFrame.getByText("Forwarded app", { exact: true }).waitFor();
  await other.waitForFunction(() => document.querySelector("aside").hidden);
  await other.locator("#openAnotherView").waitFor();
  assert.equal(new URL(other.url()).hash, "", "duplicate marker is consumed");
  assert.equal(new URL(other.url()).pathname, "/__orqella/view/v1");
  assert.equal(new URL(other.url()).search, new URL(hub.origin + destinationPath(descriptor)).search);
  assert.equal(await other.evaluate(() => JSON.stringify(history.state)), "null");
  assert.equal(await other.evaluate(() => window.__focusCalls || 0), 0, "explicit new view skips native focus");
  assert.equal(await page.evaluate(() => window.__focusCalls || 0), 0);
  assert.equal(handoffs(), 1, "one-time handoff is not copied or replayed");
  assert.equal(privatePaths(), 1, "private inner path is not copied");
  assert.ok(roots() > rootCount, "new view starts from the canonical app root");
  assert.equal(upstream.requests.some(request => request.path.includes("orqella_duplicate")), false);
  await otherFrame.locator("#draft").fill("Other app work");
  assert.equal(await frame.locator("#draft").inputValue(), "Source app work");
  assert.equal(await page.evaluate(() =>
    window.__sourceAppFrame === document.querySelector("main > iframe") && window.__sourceAppFrame.isConnected), true);
  await other.route("**/__orqella/session", route => route.fulfill({
    json: { privileged: false, dashboard: true, session_revision: null },
  }));
  await other.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await other.locator("#status", { hasText: "Sign in to this hub" }).waitFor();
  assert.equal(await other.locator("#openAnotherView").isVisible(), false);
  assert.equal(await other.locator("#openAnotherView").getAttribute("href"), null);
  assert.deepEqual(errors, []);
  assert.deepEqual(otherErrors, []);
});

test("Open another view follows the active verified machine for multi-machine module tabs", { timeout: 60000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const peer = await machine(t, { machineId: "studio", instances: "tabs", version: "2.0.0" });
  const hub = await machine(t, { machineId: "desk", instances: "tabs", routes: [peer.routeAs("route-alias")] });
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const context = await browser.newContext();
  context.setDefaultTimeout(12000);
  const setup = await context.newPage();
  await hub.unlock(setup, "/__orqella/recovery");
  await setup.locator("#install").waitFor();
  await setup.close();
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  const localDescriptor = { version: 1, hub: "desk", kind: "module", node: "local", machine: "desk", module: "sample" };
  const remoteDescriptor = { version: 1, hub: "desk", kind: "module", node: "studio", machine: "studio", module: "sample" };
  await page.goto(hub.origin + destinationPath(localDescriptor));
  const action = page.getByRole("link", { name: "Open another view", exact: true });
  const localTab = page.getByRole("tab").filter({ hasText: "· local · Task 1" });
  await localTab.waitFor();
  await action.waitFor();
  assert.equal(await action.getAttribute("href"), destinationPath(localDescriptor));
  await page.getByRole("button", { name: "New tab", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "New tab on machine" });
  await dialog.getByRole("button").filter({ hasText: "· studio" }).click();
  const remoteTab = page.getByRole("tab").filter({ hasText: "· studio · Task 1" });
  await remoteTab.waitFor();
  await page.frameLocator('main > iframe[src*="/n/studio/"]').locator("p", { hasText: "local:page:sample:2.0.0" }).waitFor();
  await page.waitForFunction(expected => document.querySelector("#openAnotherView").getAttribute("href") === expected,
    destinationPath(remoteDescriptor));
  const link = await action.getAttribute("href");
  assert.equal(link, destinationPath(remoteDescriptor));
  assert.equal(link.includes("route-alias"), false);
  await localTab.click();
  await page.waitForFunction(expected => document.querySelector("#openAnotherView").getAttribute("href") === expected,
    destinationPath(localDescriptor));
  assert.equal(await action.getAttribute("href"), destinationPath(localDescriptor));
  await remoteTab.click();
  await page.waitForFunction(expected => document.querySelector("#openAnotherView").getAttribute("href") === expected,
    destinationPath(remoteDescriptor));
  const [other] = await Promise.all([context.waitForEvent("page"), action.click()]);
  other.setDefaultTimeout(12000);
  const otherFrame = other.frameLocator("main > iframe");
  await otherFrame.locator("p", { hasText: "local:page:sample:2.0.0" }).waitFor();
  assert.equal(new URL(other.url()).hash, "");
  assert.equal(new URL(other.url()).search, new URL(hub.origin + destinationPath(remoteDescriptor)).search);
  assert.equal(new URL(other.url()).search.includes("route-alias"), false);
  assert.deepEqual(errors, []);
});
