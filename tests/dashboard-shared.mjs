// Two browser profiles visit both independently serving hubs. Keep the second
// profile storage-denied throughout, including across product switches.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";
import { pathToFileURL } from "node:url";

const kit = pathToFileURL(join(process.env.ORQELLA_SHELL_KIT, "conformance/fleet.mjs"));
const { buildAgent, installProducts, machine } = await import(kit);
const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
const headers = { "X-Orqella": "1" };
const button = (root, name) => root.getByRole("button", { name, exact: true });

async function choose(page, hub, atlas) {
  await hub.unlock(page, "/__orqella/recovery", hub.canonical);
  const id = atlas ? "io.orqella.examples.atlas" : "io.orqella.shell";
  await button(page.locator("article", { hasText: id }), "Use once").click();
  await page.waitForFunction(id => window.OrqellaShell?.descriptor.product.id === id, id);
}

async function settings(page) {
  await page.click("[data-view=settings]");
  await page.click("[data-settings-tab=dashboards]");
  await page.getByLabel("Dashboard to export").waitFor();
}

test("checked edits, recipe transfer, Sync and review progress survive a full switch-back on both hubs",
  { timeout: 60000 }, async t => {
    const options = { secondCard: true, permissions: ["storage"], buildAgent };
    const peer = { ...await machine(t, options), canonical: true };
    // Different ports on the same hostname share cookies. Use both supported
    // loopback hostnames so each profile keeps independently unlocked hubs.
    const hub = await machine(t, { ...options, peer });
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    t.after(() => browser.close());
    const profile = await browser.newContext();
    const desktop = await profile.newPage();
    const compact = await browser.newPage({ viewport: { width: 390, height: 820 } });
    for (const page of [desktop, compact]) page.setDefaultTimeout(8000);
    await compact.addInitScript(() => {
      for (const key of ["localStorage", "sessionStorage"]) {
        Object.defineProperty(window, key, { get() { throw new DOMException("Blocked", "SecurityError"); } });
      }
    });
    await installProducts(peer, desktop);
    await installProducts(hub, desktop);
    const observers = new Map();
    for (const target of [hub, peer]) {
      const observer = await profile.newPage();
      await target.unlock(observer, "/__orqella/recovery", target.canonical);
      await observer.locator("#install").waitFor();
      observers.set(target, observer);
    }
    const request = async (target, path, method = "GET", data) => {
      return observers.get(target).evaluate(async ({ path, method, headers, data }) => {
        const response = await fetch(`/api/v1/${path}`, {
          method, headers: { ...headers, "Content-Type": "application/json" }, body: JSON.stringify(data),
        });
        if (!response.ok) throw new Error(`${method} ${path}: ${response.status}`);
        return response.json();
      }, { path, method, headers, data });
    };
    const sample = async target => (await request(target, "nodes/local/modules")).find(m => m.id === "sample");
    await request(peer, "nodes/local/modules/sample/permissions/reviewed", "POST", {
      permission_revision: (await sample(peer)).permission_revision, permissions: [],
    });
    const grants = async () => Promise.all([hub, peer].map(async target => (await sample(target)).granted_permissions));
    assert.deepEqual(await grants(), [["storage"], []]);
    const read = target => request(target, "dashboards");
    const before = await read(hub);
    const existing = await read(peer);
    await request(peer, "dashboards", "PUT", {
      revision: existing.revision,
      dashboards: [...existing.dashboards, { id: "studio", name: "Peer studio", visible: {}, future: { flag: 9 } }],
      initialLayouts: { studio: {
        desktop: { sizes: { sample: { height: 6, future: 10 } } },
        mobile: { future: [3] },
      } },
    });
    const seeded = await request(hub, "dashboards", "PUT", {
      revision: before.revision,
      dashboards: [...before.dashboards, { id: "studio", name: "Private studio",
        visible: { sample: true, second: true, missing: false }, future: { flag: 4 } }],
      initialLayouts: { studio: {
        desktop: { order: ["sample", "second"], sizes: { sample: { height: 4, future: 7 } } },
        mobile: { order: ["sample", "second"], future: [1, 2] },
      } },
    });
    const board = doc => doc.dashboards.find(d => d.id === "studio");
    await choose(desktop, hub, false);
    await settings(desktop);
    await choose(compact, hub, true);
    await button(compact, "Dashboards").click();
    const row = compact.locator("article", { hasText: "Renamed studio" });
    await desktop.fill("[data-dashboard-name=studio]", "Renamed studio");
    const route = "**/api/v1/dashboards/studio/layout/mobile";
    await compact.route(route, r => r.fulfill({ status: 503, json: { error: "offline" } }));
    await button(compact.locator("article", { hasText: "Private studio" }), "Move Second first · mobile").click();
    await compact.getByText(/Only in this tab/).waitFor();
    assert.deepEqual(await read(hub), seeded);
    await desktop.click("[data-dashboard-rename=studio]");
    await desktop.locator("#toasts", { hasText: "Dashboard renamed" }).waitFor();
    await compact.unroute(route);
    await button(compact, "Retry save").click();
    await button(row, "Move Probe first · mobile").waitFor();
    const saved = await read(hub);
    assert.deepEqual(board(saved), { ...board(seeded), name: "Renamed studio" });
    assert.deepEqual(saved.layouts.studio.desktop, seeded.layouts.studio.desktop);
    assert.deepEqual(saved.layouts.studio.mobile, { future: [1, 2], order: ["second", "sample"] });
    await row.locator("summary", { hasText: /^Sync$/ }).click();
    await button(row, "Sync to all machines").click();
    await row.getByText(/Peer \(peer\) · Saved/).waitFor();
    const synced = await read(peer);
    assert.deepEqual(synced.layouts.studio, {
      desktop: { order: ["sample", "second"], sizes: { sample: { height: 4, future: 10 } } },
      mobile: { order: ["second", "sample"], future: [3] },
    });
    assert.deepEqual(board(synced).future, { flag: 9 });
    assert.equal(board(synced).name, "Renamed studio");

    // Export only from a freshly opened view of the saved revision.
    await choose(desktop, hub, false);
    await settings(desktop);
    await desktop.getByLabel("Dashboard to export").selectOption("studio");
    const [download] = await Promise.all([desktop.waitForEvent("download"), button(desktop, "Export recipe").click()]);
    const bytes = await readFile(await download.path());
    const recipe = JSON.parse(bytes);
    assert.equal(recipe.format, "orqella.dashboard-recipe");
    assert.doesNotMatch(bytes.toString(), /studio|future|missing|permissions|storage/i);
    assert.deepEqual(recipe.layout.profiles.mobile.order, ["second", "sample"]);
    await choose(desktop, peer, false);
    await settings(desktop);
    await desktop.locator("article", { hasText: "Dashboard recipes" }).locator('input[type=file]')
      .setInputFiles({ name: "recipe.json", mimeType: "application/json", buffer: bytes });
    await desktop.locator("[data-preview] input").fill("Imported cards");
    await button(desktop, "Import dashboard").click();
    await desktop.locator("#toasts", { hasText: "Recipe imported" }).waitFor();
    const imported = await read(peer);
    const copy = imported.dashboards.find(d => d.name === "Imported cards");
    assert.deepEqual(imported.layouts[copy.id].mobile.order, ["second", "sample"]);
    assert.equal(imported.layouts[copy.id].desktop.sizes.sample.height, 4);
    assert.deepEqual(imported.layouts.studio, synced.layouts.studio);
    assert.deepEqual(board(imported), board(synced));
    await choose(compact, peer, true);
    await button(compact, "Dashboards").click();
    await button(compact.locator("article", { hasText: "Imported cards" }), "View cards").click();
    assert.deepEqual(await compact.locator("main h2").allTextContents(), ["Second", "Probe"]);

    await desktop.click("[data-view=build]");
    await desktop.fill("#buildPrompt", "Create fixture for review");
    await desktop.check("#buildReview");
    await desktop.click("#startBuild");
    const ready = desktop.locator("#buildResult [role=status]", { hasText: "Ready for review" });
    await ready.waitFor();
    const jobs = target => request(target, "nodes/local/build");
    const [pending] = await jobs(peer);
    assert.equal(pending.status, "review");
    await choose(desktop, peer, true);
    await button(desktop, "Build review").click();
    await button(desktop, "Review changes").click();
    await desktop.getByText(/Some content was omitted/).waitFor();
    await choose(compact, peer, false);
    await compact.click("#mobileMenuButton");
    await compact.click(`#mobileMenu [data-page-key="dashboard:${copy.id}"]`);
    await compact.waitForSelector("[data-overview-card=second]");
    await choose(desktop, peer, false);
    await desktop.click("[data-view=build]");
    await ready.waitFor();
    await choose(compact, peer, true);
    await button(compact, "Dashboards").click();
    await compact.getByText("Imported cards", { exact: true }).waitFor();
    await choose(desktop, hub, true);
    await button(desktop, "Dashboards").click();
    await desktop.getByText("Renamed studio", { exact: true }).waitFor();
    await choose(compact, hub, false);
    await compact.click("#mobileMenuButton");
    await compact.click('#mobileMenu [data-page-key="dashboard:studio"]');
    await compact.waitForSelector("[data-overview-card=second]");
    await choose(desktop, hub, false);
    await settings(desktop);
    assert.equal(await desktop.inputValue("[data-dashboard-name=studio]"), "Renamed studio");
    await choose(compact, hub, true);
    await button(compact, "Dashboards").click();
    await button(row, "Move Probe first · mobile").waitFor();
    assert.deepEqual(await read(hub), saved);
    assert.deepEqual(await read(peer), imported);
    assert.deepEqual(await grants(), [["storage"], []]);
    assert.deepEqual(await jobs(hub), []);
    assert.deepEqual((await jobs(peer)).map(j => [j.id, j.status, j.progress]), [[pending.id, "review", pending.progress]]);
  });
