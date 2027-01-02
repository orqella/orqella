import assert from "node:assert/strict";
import { test } from "node:test";
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { machine } from "./fleet.mjs";
import { destinationPath } from "../destinations.js";

async function setup(t, hub) {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const context = await browser.newContext({ viewport: { width: 320, height: 740 } });
  context.setDefaultTimeout(12000);
  const home = await context.newPage();
  await hub.unlock(home, "/__orqella/recovery");
  await home.locator("#install").waitFor();
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  return { context, home, page, errors };
}
const descriptor = { version: 1, hub: "desk", kind: "module", node: "local", machine: "desk", module: "sample" };
const pane = (page, node) => page.frameLocator(node === "local"
  ? 'main > iframe:not([src*="/n/"])' : `main > iframe[src*="/n/${node}/"]`);
const tab = (page, node, id = 1) => page.getByRole("tab").filter({ hasText: `· ${node} · Task ${id}` });
async function create(page, node) {
  await page.getByRole("button", { name: "New tab", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "New tab on machine" });
  await dialog.getByRole("button").filter({ hasText: `· ${node}` }).click();
}

test("instance tabs isolate same-named machines and local tab IDs while retaining drafts through restart", { timeout: 90000 }, async t => {
  const studio = await machine(t, { machineId: "studio", instances: "tabs", version: "2.0.0" });
  const server = await machine(t, { machineId: "server", instances: "tabs", version: "3.0.0" });
  const hub = await machine(t, { machineId: "desk", instances: "tabs",
    routes: [studio.routeAs("different-alias"), server.routeAs("server-route")] });
  const { home, page, errors } = await setup(t, hub);
  const documents = [];
  page.on("request", request => {
    const url = new URL(request.url());
    if (/\/m\/sample\/$/.test(url.pathname)) documents.push(url.pathname);
  });
  await page.goto(hub.origin + destinationPath(descriptor));
  await tab(page, "local").waitFor();
  await pane(page, "local").getByLabel("Draft 1", { exact: true }).fill("Local unsaved work");
  await home.close();
  await create(page, "studio");
  await tab(page, "studio").waitFor();
  assert.match(await page.locator("h1").textContent(), /· studio$/);
  await pane(page, "studio").getByLabel("Draft 1", { exact: true }).fill("Studio unsaved work");
  assert.equal(await pane(page, "studio").locator("body").evaluate(() =>
    window.tabCommands.filter(command => command.type === "new").length), 1);
  await create(page, "server");
  await tab(page, "server").waitFor();
  await pane(page, "server").getByLabel("Draft 1", { exact: true }).fill("Server unsaved work");
  assert.equal(await page.locator("main > iframe").count(), 3);
  const loaded = documents.length;
  await tab(page, "local").click();
  assert.equal(await pane(page, "local").getByLabel("Draft 1", { exact: true }).inputValue(), "Local unsaved work");
  await tab(page, "studio").click();
  assert.equal(await pane(page, "studio").getByLabel("Draft 1", { exact: true }).inputValue(), "Studio unsaved work");
  await create(page, "studio");
  await tab(page, "studio", 2).waitFor();
  await pane(page, "studio").getByLabel("Draft 2", { exact: true }).fill("Second studio draft");
  assert.equal(documents.length, loaded, "same-machine new tab reuses its document");
  await page.getByRole("button", { name: "Tab actions", exact: true }).click();
  assert.equal(await pane(page, "studio").locator("body").evaluate(() => window.tabCommands.at(-1).type), "menu");
  await page.getByRole("button", { name: "Close Peer · studio · Task 2", exact: true }).click();
  await tab(page, "studio", 2).waitFor({ state: "detached" });
  assert.equal(await pane(page, "server").getByLabel("Draft 1", { exact: true }).inputValue(), "Server unsaved work");
  await studio.stop();
  await tab(page, "studio").filter({ hasText: "Disconnected" }).waitFor();
  await pane(page, "studio").getByLabel("Draft 1", { exact: true }).fill("Editable while disconnected");
  await tab(page, "server").click();
  assert.equal(await pane(page, "server").getByLabel("Draft 1", { exact: true }).inputValue(), "Server unsaved work");
  await studio.restart();
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await page.getByRole("tab", { name: "Peer · studio · Task 1", exact: true }).waitFor();
  await tab(page, "studio").click();
  assert.equal(await pane(page, "studio").getByLabel("Draft 1", { exact: true }).inputValue(), "Editable while disconnected");
  assert.equal(documents.length, loaded, "restart preserves all documents");
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  await page.getByRole("button", { name: "Close Peer · studio · Task 1", exact: true }).click();
  await tab(page, "studio").waitFor({ state: "detached" });
  assert.equal(await page.locator('main > iframe:not([src*="/n/"])').isVisible(), false, "empty remote never exposes a local prompt");
  await create(page, "studio");
  await tab(page, "studio", 3).waitFor();
  assert.equal(documents.length, loaded);
  await page.route("**/__orqella/session", route => route.fulfill({
    json: { privileged: false, dashboard: true, session_revision: null },
  }));
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await page.locator("#status", { hasText: "Sign in" }).waitFor();
  assert.equal(await page.locator("main iframe").count(), 0);
  assert.equal(await page.locator(".instance-bar").count(), 0);
  assert.deepEqual(errors, []);
});

test("board detail tabs stay private and cancel a selection when returning to the board", { timeout: 60000 }, async t => {
  const peer = await machine(t, { machineId: "studio", instances: "tabs" });
  const hub = await machine(t, { machineId: "desk", instances: "tabs", routes: [peer.routeAs("route-alias")] });
  const { page, context, errors } = await setup(t, hub);
  await page.goto(hub.origin + destinationPath({ version: 1, hub: "desk", kind: "board", board: "dashboard-default" }));
  const overview = page.frameLocator('[data-card="sample"] iframe');
  await overview.locator("p", { hasText: "local:overview:sample" }).waitFor();
  await overview.locator("body").evaluate(body => {
    const field = document.createElement("textarea"); field.id = "draft"; field.value = "Overview draft"; body.append(field);
  });
  assert.equal(await page.locator(".instance-bar").count(), 0, "overview does not advertise tab presentation");
  await page.locator('[data-card="sample"]').getByRole("button", { name: "Open", exact: true }).click();
  await tab(page, "local").waitFor();
  await create(page, "studio");
  await tab(page, "studio").waitFor();
  const remote = page.frameLocator('.board-detail iframe[src*="/n/studio/"]');
  await remote.getByLabel("Draft 1", { exact: true }).fill("Detail draft");
  const independent = await context.newPage();
  await independent.goto(hub.origin + destinationPath({ ...descriptor, node: "studio", machine: "studio" }));
  await tab(independent, "studio").waitFor();
  await pane(independent, "studio").getByLabel("Draft 1", { exact: true }).fill("Independent draft");
  await create(page, "studio");
  await tab(page, "studio", 2).waitFor();
  assert.equal(await independent.getByRole("tab").count(), 1);
  assert.equal(await pane(independent, "studio").getByLabel("Draft 1", { exact: true }).inputValue(), "Independent draft");
  // Leave the detail while the chooser is open through the board's lifecycle.
  await page.getByRole("button", { name: "New tab", exact: true }).click();
  await page.getByRole("dialog", { name: "New tab on machine" }).waitFor();
  await page.getByRole("button", { name: "Back to board" }).evaluate(button => button.click());
  await page.locator(".board-detail").waitFor({ state: "hidden" });
  assert.equal(await page.locator("dialog[open]").count(), 0);
  assert.equal(await page.locator(".instance-bar").isVisible(), false);
  assert.equal(await overview.locator("#draft").inputValue(), "Overview draft");
  assert.equal(await pane(independent, "studio").getByLabel("Draft 1", { exact: true }).inputValue(), "Independent draft");
  await page.goBack();
  await tab(page, "studio", 2).waitFor();
  assert.equal(await remote.getByLabel("Draft 1", { exact: true }).inputValue(), "Detail draft");
  assert.deepEqual(errors, []);
});

test("tab selection changed before confirmation creates no secondary document or new command", { timeout: 60000 }, async t => {
  const peer = await machine(t, { machineId: "studio", instances: "tabs" });
  const hub = await machine(t, { machineId: "desk", instances: "tabs", routes: [peer.routeAs("route-alias")] });
  const { page, errors } = await setup(t, hub);
  await page.goto(hub.origin + destinationPath(descriptor));
  await tab(page, "local").waitFor();
  await pane(page, "local").getByLabel("Draft 1", { exact: true }).fill("Caller draft");
  await page.getByRole("button", { name: "New tab", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "New tab on machine" });
  await dialog.waitFor();
  await peer.restart();
  await dialog.getByRole("button").filter({ hasText: "· studio" }).click();
  await page.locator(".instance-status", { hasText: "Could not create" }).waitFor();
  assert.equal(await page.locator("main > iframe").count(), 1);
  assert.equal(await pane(page, "local").getByLabel("Draft 1", { exact: true }).inputValue(), "Caller draft");
  assert.equal(await pane(page, "local").locator("body").evaluate(() => window.tabCommands.length), 0);
  await create(page, "studio");
  await tab(page, "studio").waitFor();
  assert.equal(await pane(page, "studio").locator("body").evaluate(() => window.tabCommands.filter(c => c.type === "new").length), 1);
  assert.deepEqual(errors, []);
});

test("instance tab chooser rejects changed identity and keeps existing remote work without local fallback", { timeout: 60000 }, async t => {
  const peer = await machine(t, { machineId: "studio", instances: "tabs" });
  const hub = await machine(t, { machineId: "desk", instances: "tabs", routes: [peer.routeAs("studio-route")] });
  const { page, errors } = await setup(t, hub);
  await page.goto(hub.origin + destinationPath(descriptor));
  await tab(page, "local").waitFor();
  await create(page, "studio");
  await tab(page, "studio").waitFor();
  await pane(page, "studio").getByLabel("Draft 1", { exact: true }).fill("Original studio work");
  const original = await page.locator('iframe[src*="/n/studio/"]').getAttribute("src");
  const config = join(peer.home, "config/config.toml");
  await writeFile(config, (await readFile(config, "utf8")).replace('machine_id = "studio"', 'machine_id = "replacement"'));
  await peer.restart();
  await tab(page, "studio").filter({ hasText: "Disconnected" }).waitFor();
  assert.equal(await page.locator('iframe[src*="/n/studio/"]').getAttribute("src"), original);
  assert.equal(await pane(page, "studio").getByLabel("Draft 1", { exact: true }).inputValue(), "Original studio work");
  assert.equal(await page.locator('main > iframe:not([src*="/n/"])').isVisible(), false);
  await tab(page, "local").click();
  await page.getByRole("button", { name: "New tab", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "New tab on machine" });
  await dialog.waitFor();
  assert.equal(await dialog.getByRole("button").filter({ hasText: "· studio" }).count(), 0);
  await dialog.getByRole("button", { name: "Cancel" }).click();
  assert.equal(await page.getByRole("tab").count(), 2);
  assert.deepEqual(errors, []);
});

test("renderer reload restores each machine's tab collection without issuing new gestures", { timeout: 60000 }, async t => {
  const peer = await machine(t, { machineId: "studio", instances: "tabs" });
  const hub = await machine(t, { machineId: "desk", instances: "tabs", routes: [peer.routeAs("route-alias")] });
  const { page, errors } = await setup(t, hub);
  await page.goto(hub.origin + destinationPath(descriptor));
  await tab(page, "local").waitFor();
  await pane(page, "local").getByLabel("Draft 1", { exact: true }).fill("Local checkpoint");
  await pane(page, "local").locator("body").evaluate(() => window.saveTabs());
  await create(page, "studio");
  await tab(page, "studio").waitFor();
  await pane(page, "studio").getByLabel("Draft 1", { exact: true }).fill("Remote checkpoint");
  await pane(page, "studio").locator("body").evaluate(() => window.saveTabs());
  await create(page, "studio");
  await tab(page, "studio", 2).waitFor();
  await pane(page, "studio").getByLabel("Draft 2", { exact: true }).fill("Second remote checkpoint");
  await pane(page, "studio").locator("body").evaluate(() => window.saveTabs());
  page.once("dialog", dialog => dialog.accept());
  await page.reload();
  await tab(page, "local").waitFor();
  await tab(page, "studio", 2).waitFor();
  assert.equal(await pane(page, "local").getByLabel("Draft 1", { exact: true }).inputValue(), "Local checkpoint");
  assert.equal(await pane(page, "studio").getByLabel("Draft 1", { exact: true }).inputValue(), "Remote checkpoint");
  assert.equal(await pane(page, "studio").getByLabel("Draft 2", { exact: true }).inputValue(), "Second remote checkpoint");
  assert.equal(await page.locator('main > iframe[src*="/n/studio/"]').isVisible(), true);
  for (const node of ["local", "studio"]) {
    assert.equal(await pane(page, node).locator("body").evaluate(() =>
      window.tabCommands.some(command => command.type === "new")), false);
  }
  assert.deepEqual(errors, []);
});
