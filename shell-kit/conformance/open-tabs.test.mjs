import assert from "node:assert/strict";
import { test } from "node:test";
import { join } from "node:path";
import { readFile, writeFile } from "node:fs/promises";
import { installProducts, machine } from "./fleet.mjs";

const packaged = { skip: !process.env.ORQELLA_OFFICIAL_PACKAGE && "requires packaged official UI", timeout: 45000 };
test("open tabs: changes offer a checked reload and protect ongoing work", packaged, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const hub = await machine(t);
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const profile = await browser.newContext();
  profile.setDefaultTimeout(6000);
  const page = await profile.newPage();
  const choices = await profile.newPage();
  await installProducts(hub, choices);
  const list = () => JSON.parse(hub.shell("list"));
  const change = (action, key, extra) =>
    hub.shell("change", list().revision, JSON.stringify({ action, key, ...extra }));
  const product = id => list().products.find(p => p.releases[0].product.id === id);
  const official = product("io.orqella.shell");
  const atlas = product("io.orqella.examples.atlas");
  const old = atlas.releases[0].generation;
  const original = `Atlas ${atlas.releases[0].version}`;
  change("select", official.key);
  const panel = page.getByLabel("Dashboard change");
  const button = label => panel.getByRole("button", { name: label, exact: true });
  const check = async () => {
    // A header event alone doesn't mean the tab consumed the selection.
    // Observe the completed resource in the tab, bounded by the page timeout.
    const [response] = await Promise.all([
      page.waitForResponse(r => r.url().endsWith("/api/v1/shell/products")),
      page.evaluate(() => {
        performance.clearResourceTimings();
        window.dispatchEvent(new Event("focus"));
      }),
    ]);
    assert.equal(response.status(), 200);
    await page.waitForFunction(() => performance.getEntriesByName(location.origin + "/api/v1/shell/products")
      .some(entry => entry.responseEnd > 0 && entry.decodedBodySize > 0));
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  };
  await page.goto(hub.origin);
  await page.click("[data-view=settings]");
  await page.click("[data-settings-tab=dashboards]");
  await page.fill("#newDashboardName", "Unsaved name");
  await check();
  change("select", atlas.key);
  await check();
  await panel.getByText(original).waitFor();
  assert.equal(await page.inputValue("#newDashboardName"), "Unsaved name");
  page.once("dialog", async dialog => {
    const [destination, warning] = dialog.message().split("\n");
    assert.ok(destination.includes(original));
    assert.match(warning, /Unsaved work/);
    await dialog.dismiss();
  });
  await button("Reload").press("Enter");
  await button("Later").click();
  change("confirm", atlas.key, { generation: old });
  await check();
  assert.equal(await panel.isVisible(), false, "unrelated registry revision must not nag");

  const file = join(hub.home, "atlas/shell.json");
  const input = JSON.parse(await readFile(file));
  await writeFile(file, JSON.stringify({ ...input, version: "0.2.0" }));
  hub.shell("pack", "atlas");
  const archive = "atlas/dist/orqella-shell-0.2.0.tar.gz";
  const preview = JSON.parse(hub.shell("install", archive));
  hub.shell("install", archive, "--approve", preview.digest);
  await check();
  await panel.getByText(/Atlas 0\.2\.0/).waitFor();
  // Rollback between displaying the offer and accepting it must invalidate
  // the old action without navigating away or changing the local form.
  change("rollback", atlas.key, { generation: old });
  page.once("dialog", dialog => dialog.accept());
  await button("Reload").click();
  await panel.getByText(original).waitFor();
  assert.equal(await page.inputValue("#newDashboardName"), "Unsaved name");
  await page.route("**/api/v1/shell/products", route => route.abort());
  page.once("dialog", dialog => dialog.accept());
  await button("Reload").click();
  await panel.getByText(/Could not verify/).waitFor();
  await page.unroute("**/api/v1/shell/products");
  assert.equal(await page.inputValue("#newDashboardName"), "Unsaved name");
  let finish;
  const saving = new Promise(resolve => { finish = resolve; });
  t.after(() => finish());
  const mutation = r => r.url().endsWith("/api/v1/dashboards") && r.method() === "PUT";
  await page.route("**/api/v1/dashboards", async route => {
    if (mutation(route.request())) await saving;
    await route.continue();
  });
  const sent = page.waitForRequest(mutation);
  const saved = page.waitForResponse(response => mutation(response.request()));
  await page.click("#createDashboard");
  await sent;
  const warning = page.waitForEvent("dialog");
  const review = button("Reload").click();
  const dialog = await warning;
  assert.match(dialog.message(), /still waiting to be saved/);
  await dialog.dismiss();
  await review;
  finish();
  assert.equal((await saved).status(), 200);
  await page.waitForFunction(() => document.querySelector("[data-dashboard][title='Unsaved name']"));
  page.once("dialog", dialog => dialog.accept());
  await button("Reload").click();
  await page.locator("nav[aria-label=Workspace] button").first().waitFor();
  assert.equal(await page.evaluate(() => OrqellaShell.generation), old);
  const document = await (await page.request.get(hub.origin + "/api/v1/dashboards")).json();
  assert.equal(document.dashboards.filter(d => d.name === "Unsaved name").length, 1);
  await check();
  await choices.reload();
  await choices.locator("article", { hasText: "io.orqella.shell" }).getByText("Use on this client").click();
  await panel.getByText(`${official.releases[0].version} · local`, { exact: false }).waitFor();
  await page.setViewportSize({ width: 360, height: 740 });
  assert.ok((await button("Reload").boundingBox()).height >= 44);
  page.once("dialog", dialog => dialog.accept());
  await button("Reload").click();
  await page.locator("#app").waitFor();
  assert.equal(await page.evaluate(() => OrqellaShell.generation), official.releases[0].generation);
  assert.deepEqual(await page.evaluate(() => OrqellaShell.descriptor.product), official.releases[0].product);
  assert.equal(await page.evaluate(() => Object.isFrozen(OrqellaShell.descriptor.product.profiles)), true);
  const info = await (await page.request.get(hub.origin + "/api/v1/info")).json();
  assert.equal(info.shell.product.id, "io.orqella.examples.atlas");
  assert.equal(list().default, atlas.key);
});

test("startup: a slow saved peer, a lost session and an offline hub have separate recovery paths", packaged, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const peer = await machine(t, { version: "2.0.0" });
  const hub = await machine(t, { peer });
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const profile = await browser.newContext({ viewport: { width: 390, height: 844 }, hasTouch: true });
  const page = await profile.newPage();
  page.setDefaultTimeout(7000);
  const paths = [];
  page.on("request", request => { if (request.url().includes("peer-only")) paths.push(request.url()); });
  await page.addInitScript(() => {
    window.addEventListener("orqella:shell-ready", () => { window.navigationReady = true; });
  });
  await installProducts(hub, page);
  const registry = await (await page.request.get(`${hub.origin}/api/v1/shell/products`)).json();
  const official = registry.products.find(p => p.releases[0].product.id === "io.orqella.shell");
  const prefix = `orqella.preferences.v1:io.orqella.shell:${official.key}:${registry.hub}::`;
  await page.evaluate(prefix => {
    localStorage.setItem(prefix + "orqella.node", "peer");
    localStorage.setItem(prefix + "orqella.view.v1", JSON.stringify({ view: "module:sample", modulePath: "/peer-only" }));
  }, prefix);
  let release;
  const stalled = new Promise(resolve => { release = resolve; });
  t.after(() => release());
  await page.route("**/api/v1/nodes/peer/modules", async route => {
    await stalled;
    await route.continue().catch(() => {});
  });
  const use = page.locator("article", { hasText: "io.orqella.shell" }).getByText("Use on this client");
  await use.tap();
  await page.getByRole("heading", { name: "Waiting for Peer" }).waitFor();
  assert.equal(await page.evaluate(() => window.navigationReady), true);
  assert.equal(await page.locator("#sessionRecovery").isVisible(), true);
  await page.getByRole("button", { name: "Open this hub instead" }).tap();
  await page.locator("#ecosystem").waitFor();
  release();
  assert.equal(await page.evaluate(prefix => localStorage.getItem(prefix + "orqella.node"), prefix), "local");
  assert.deepEqual(paths, []);

  // Drop the connection after the chooser admits a document, before the
  // product's own bootstrap. No blank page, automatic switch or retry loop.
  let outcome = "offline";
  await page.route("**/__orqella/session", async route => {
    if (!await page.evaluate(() => !!window.OrqellaShell)) return route.continue();
    if (outcome === "offline") return route.abort();
    return route.fulfill({ json: { authenticated: false, privileged: false, tailnet: false, dashboard: outcome !== "disabled" } });
  });
  await page.reload();
  await page.getByText("Can’t check access").waitFor();
  assert.equal(await page.evaluate(() => window.navigationReady), true);
  outcome = "locked";
  await page.getByRole("button", { name: "Try again" }).tap();
  await page.getByText("Unlock Orqella").waitFor();
  assert.equal(await page.evaluate(() => window.navigationReady), true);
  assert.equal(await page.locator("#app").isVisible(), false);
  outcome = "disabled";
  await page.getByRole("button", { name: "Try again" }).tap();
  await page.getByText("Dashboard disabled", { exact: true }).waitFor();
  assert.equal(await page.locator("#unlockCommand").isVisible(), false);
  await page.unroute("**/__orqella/session");
  await page.getByText("Open recovery").tap();
  await page.locator("article", { hasText: "io.orqella.shell" }).getByText("Client preference").waitFor();
  assert.equal(JSON.parse(hub.shell("list")).default, registry.default);
});
