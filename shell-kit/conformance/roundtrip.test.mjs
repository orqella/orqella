import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { test } from "node:test";
import { installProducts, machine } from "./fleet.mjs";
import { checkTraffic } from "./traffic.mjs";

const official = process.env.ORQELLA_OFFICIAL_PACKAGE;

async function copyBoard(page, button, count) {
  if (!(await button.innerText()).startsWith("Copy")) {
    await button.click();
    await page.locator("#toasts", {hasText:"Dashboard synced"}).waitFor();
    return;
  }
  await button.click();
  const review = page.locator("dialog.board-copy");
  const rows = review.locator("section");
  assert.equal(await rows.count(), count);
  for (let i = 0; i < count; i++) {
    const row = rows.nth(i);
    await row.getByRole("button",{name:"Preview",exact:true}).click();
    await row.getByRole("button",{name:/^Create /}).click();
    await row.getByText(/^Copied as /).waitFor();
    assert.equal(await row.getByRole("button").count(),0);
  }
  await review.getByText("Close",{exact:true}).click();
}
test("fleet board: independent duplicate modules, detail navigation, disconnect and both products",
  { skip: !official && "requires a packaged official UI", timeout: 75000 }, async t => {
    const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
    const permissions = ["storage"];
    const [b, c] = await Promise.all(["b", "c"].map((machineId, i) =>
      machine(t, { machineId, permissions, version: `${i + 2}.0.0` })));
    const hub = await machine(t, { permissions, machineId: "a", routes: [b.routeAs("b-link"), c.routeAs("c-link")] });
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    t.after(() => browser.close());
    const page = await browser.newPage();
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on("pageerror", e => errors.push(e.message));
    await checkTraffic(t, page, hub.origin);
    await installProducts(hub, page);
    const choose = product => page.locator("article", { hasText: product }).getByText("Use on this client").click();
    await choose("io.orqella.shell");
    const id = "dashboard-default";
    await page.click(`#moduleNav [data-dashboard="${id}"]`);
    await page.click("#overviewEditToggle");
    if (!await page.locator("#overviewFilter").count()) {
      // A separately pinned pre-fleet product must preserve the workspace
      // even though it cannot render it. Verify Atlas can open the same data.
      const path = hub.origin + "/api/v1/dashboards";
      const { revision, dashboards } = await (await page.request.get(path)).json();
      Object.assign(dashboards.find(d => d.id === id).visible, { "b:sample": true, "c:sample": true });
      const saved = await page.request.put(path, { headers: { "X-Orqella": "1" }, data: { revision, dashboards } });
      assert.equal(saved.status(), 200);
      await page.reload();
      await page.locator("[data-overview-card=sample]").waitFor();
      await page.goto(hub.origin + "/__orqella/recovery");
      await choose("io.orqella.examples.atlas");
      await page.getByRole("button", { name: "Dashboards", exact: true }).click();
      await page.getByText("View cards").click();
      await page.locator("main article iframe").nth(2).waitFor();
      return;
    }
    for (const key of ["b:sample", "c:sample"]) {
      const write = page.waitForResponse(r => r.url().endsWith("/dashboards") && r.request().method() === "PUT");
      await page.check(`[data-overview-toggle="${key}"]`);
      assert.equal((await write).status(), 200);
    }
    await page.click("#overviewEditDone");
    const body = key => page.frameLocator(`[data-overview-frame="${key}"]`).locator("p");
    const keys = ["sample", "b:sample", "c:sample"];
    for (const [i, key] of keys.entries()) {
      await body(key).filter({ hasText: `local:overview:sample:${i + 1}.0.0` }).waitFor();
      await body(key).evaluate((_, value) => window.orqella.call("storage.set", { key: "same", value }), key);
    }
    const read = key => body(key).evaluate(() => window.orqella.call("storage.get", { key: "same" }));
    assert.deepEqual(await Promise.all(keys.map(read)), keys);
    await body("sample").evaluate(p => p.dataset.draft = "unfinished");
    await page.click("#nodeButton");
    await page.click("#nodeMenu [data-node-id=c]");
    await page.waitForFunction(() => OrqellaStore.storage().getItem("orqella.node") === "c");
    await b.stop();
    await page.locator('[data-overview-card="b:sample"] [role=status]').filter({ hasText: /paused/i }).waitFor({ timeout: 18000 });
    assert.equal(await read("c:sample"), "c:sample");
    assert.equal(await body("sample").getAttribute("data-draft"), "unfinished");
    await b.restart();
    await page.locator('[data-overview-card="b:sample"] [role=status]').filter({ hasText: /paused/i }).waitFor({ state: "hidden", timeout: 20000 });
    const reopen = page.locator('[data-overview-card="b:sample"]').getByText("Reopen");
    if (await reopen.count()) {
      page.once("dialog", d => d.accept());
      await reopen.click();
    }
    assert.equal(await read("b:sample"), "b:sample");
    await page.click('[data-overview-card="b:sample"] .overview-open');
    await page.frameLocator("#moduleFrame").getByText("local:page:sample:2.0.0").waitFor();
    await page.click("#cardReturn");
    await body("sample").waitFor();
    await body("c:sample").evaluate(() => {
      // A successful navigation can retire the caller before the SDK reply.
      void window.orqella.call("module.open", { path: "/" }).catch(error => {
        if (error.message !== "Module disconnected.") throw error;
      });
    });
    await page.frameLocator("#moduleFrame").getByText("local:page:sample:3.0.0").waitFor();
    await page.click("#cardReturn");
    await body("b:sample").filter({ hasText: "local:overview:sample:2.0.0" }).waitFor();
    const peer = await browser.newPage();
    await b.unlock(peer, "/__orqella/recovery");
    await peer.locator("#install").waitFor();
    const change = action => peer.request.post(`${b.origin}/api/v1/modules/sample/${action}`, { headers: { "X-Orqella": "1" } });
    assert.ok((await change("disable")).ok());
    await page.locator('[data-overview-frame="b:sample"]').waitFor({ state: "detached" });
    assert.equal(await read("c:sample"), "c:sample");
    assert.equal(await read("sample"), "sample");
    assert.ok((await change("enable")).ok());
    await body("b:sample").filter({ hasText: "local:overview:sample:2.0.0" }).waitFor({ timeout: 17000 });
    await page.click("[data-view=settings]");
    await page.click("[data-settings-tab=dashboards]");
    await copyBoard(page, page.locator(`[data-dashboard-sync="${id}"]`), 2);
    await page.goto(hub.origin + "/__orqella/recovery");
    await choose("io.orqella.examples.atlas");
    await page.getByRole("button", { name: "Dashboards", exact: true }).click();
    await page.getByText("View cards").click();
    for (const version of [1, 2, 3]) {
      await page.frameLocator(`main article:nth-of-type(${version}) iframe`).getByText(`local:overview:sample:${version}.0.0`).waitFor();
    }
    const source = page.locator("main article").nth(1);
    const retained = page.frameLocator("main article:nth-of-type(3) iframe").locator("p");
    await retained.evaluate(p => p.dataset.draft = "keep");
    assert.ok((await change("disable")).ok());
    await source.getByText("Module disabled or removed.").waitFor();
    assert.ok((await change("enable")).ok());
    await source.frameLocator("iframe").getByText("local:overview:sample:2.0.0").waitFor({ timeout: 17000 });
    assert.equal(await retained.getAttribute("data-draft"), "keep");
    await source.getByRole("button", { name: "Open", exact: true }).click();
    await page.frameLocator("main article.expanded iframe").getByText("local:page:sample:2.0.0").waitFor();
    await page.getByRole("button", { name: "Back to dashboard" }).click();
    await retained.waitFor();
    assert.deepEqual(errors, []);
  });

test("pins: offline sibling tabs recover independently, keep a newer hub choice and offer a checked override",
  { skip: !official, timeout: 45000 }, async t => {
    const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
    const peer = await machine(t);
    const hub = await machine(t, { peer });
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    t.after(() => browser.close());
    const profile = await browser.newContext();
    profile.setDefaultTimeout(7000);
    const a = await profile.newPage(), b = await profile.newPage();
    await checkTraffic(t, a, hub.origin);
    await installProducts(hub, a);
    const path = "/api/v1/ecosystem/pins";
    const checked = path + "/checked";
    const key = "local\0sample", remote = "peer\0sample";
    const read = async () => (await a.request.get(hub.origin + path)).json();
    const write = async value => {
      const { revision } = await read();
      const response = await a.request.put(hub.origin + checked, {
        headers: { "X-Orqella": "1" }, data: { changes: { [key]: value }, expected: { [key]: revision } },
      });
      assert.deepEqual((await response.json()).conflicts, []);
    };
    await write(1234);
    const tile = (page, node, pinned) =>
      page.locator(`[data-pin-module=sample][data-node=${node}][aria-pressed=${pinned}]`).first();
    async function chooser(page) {
      const choose = page.locator("[data-choose-machine=sample]");
      if (await choose.count()) {
        await choose.click();
        await page.locator("#ecoOverlayClose").waitFor();
      }
    }
    await a.locator("article", { hasText: "io.orqella.shell" }).getByText("Use on this client").click();
    await tile(a, "local", true).waitFor();
    await b.goto(hub.origin);
    await tile(b, "local", true).waitFor();
    const offline = async (page, node, pinned) => {
      await page.route("**" + checked, route => route.request().method() === "PUT"
        ? route.fulfill({ status: 503, json: { error: "offline" } }) : route.continue());
      await chooser(page);
      const target = await page.locator("#ecoOverlayClose").isVisible() ? page.locator("#ecoOverlay") : page;
      const failed = page.waitForResponse(r => r.url().endsWith(checked) && r.status() === 503);
      await tile(target, node, pinned).click();
      await failed;
      await tile(page, node, !pinned).waitFor();
    };
    await offline(a, "local", true);
    await offline(b, "peer", false);
    await b.close();
    await write(null);
    await write(1234);
    await a.unroute("**" + checked);
    await a.reload();
    const apply = a.getByRole("button", { name: "Unpin instead" });
    await apply.waitFor();
    await tile(a, "local", true).waitFor();
    await tile(a, "peer", true).waitFor();
    const merged = (await read()).pins;
    assert.equal(merged[key], 1234);
    assert.ok(merged[remote] > 0);
    // A second race while the notice is visible must require a fresh click.
    await write(null);
    await write(5678);
    const save = async () => {
      const reply = a.waitForResponse(r => r.url().endsWith(checked) && r.request().method() === "PUT");
      await apply.click();
      return (await reply).json();
    };
    const stale = await save();
    assert.deepEqual(stale.conflicts, [key]);
    assert.equal(stale.pins[key], 5678);
    await apply.waitFor();
    const saved = await save();
    assert.deepEqual(saved.conflicts, []);
    assert.ok(saved.pins[remote] > 0);
    assert.deepEqual(Object.keys(saved.pins), [remote]);
    await apply.waitFor({ state: "hidden" });
    await a.reload();
    await tile(a, "peer", true).waitFor();
    await chooser(a);
    await tile(a, "local", false).waitFor();
    await tile(a, "peer", true).waitFor();
    assert.deepEqual((await read()).pins, saved.pins);
  });

test("dashboard list: offline reorder keeps hub order, survives reload and rechecks Apply my order",
  { skip: !official, timeout: 45000 }, async t => {
    const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
    const hub = await machine(t);
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    t.after(() => browser.close());
    const page = await browser.newPage({ viewport: { width: 1360, height: 850 } });
    page.setDefaultTimeout(6500);
    await installProducts(hub, page);
    const path = "/api/v1/dashboards";
    const read = async () => (await page.request.get(hub.origin + path)).json();
    const ids = doc => doc.dashboards.map(d => d.id);
    const write = async list => {
      const dashboards = list.map(id => ({ id, name: id === "a" ? "🚀".repeat(58) : id.toUpperCase(),
        visible: { sample: true, absent: false }, future: { id } }));
      const reply = await page.request.put(hub.origin + path, {
        headers: { "X-Orqella": "1" }, data: { revision: (await read()).revision, dashboards },
      });
      assert.equal(reply.status(), 200);
      return reply.json();
    };
    await write(["a", "b", "c", "d"]);
    await page.locator("article", { hasText: "io.orqella.shell" }).getByText("Use on this client").click();
    const nav = id => page.locator(`#moduleNav [data-page-key="dashboard:${id}"]`);
    const rail = () => page.locator('#moduleNav [data-page-key^="dashboard:"]').evaluateAll(
      buttons => buttons.map(button => button.dataset.pageKey.slice("dashboard:".length)));
    const notice = page.locator("#dashboardSync");
    const apply = notice.getByRole("button", { name: "Apply my order" });
    const response = status => page.waitForResponse(r => r.url().endsWith(path) &&
      r.request().method() === "PUT" && r.status() === status);
    await nav("b").click();
    await page.click("#overviewEditToggle");
    await page.route("**" + path, route => route.request().method() === "PUT"
      ? route.fulfill({ status: 503, json: { error: "offline" } }) : route.continue());
    const failed = response(503);
    await nav("b").press("Shift+ArrowUp");
    await failed;
    await notice.getByText("Retry").waitFor();
    assert.deepEqual(await rail(), ["b", "a", "c", "d"]);
    const newer = await write(["a", "extra", "c", "b"]);
    await page.unroute("**" + path);
    await notice.getByText("Retry").click();
    await apply.waitFor();
    assert.deepEqual(await rail(), ids(newer));
    assert.deepEqual(await read(), newer);
    await page.reload();
    await apply.waitFor();
    await notice.getByText("Compare orders").click();
    assert.match(await notice.innerText(), /Mine: B → EXTRA → 🚀/);
    const changed = await write(["c", "extra", "a", "b"]);
    const stale = response(409);
    await apply.click();
    await stale;
    await apply.waitFor();
    assert.deepEqual(await rail(), ids(changed));
    assert.deepEqual(await read(), changed);
    const committed = response(200);
    await apply.click();
    await committed;
    await notice.waitFor({ state: "hidden" });
    const after = await read();
    assert.deepEqual(ids(after), ["b", "extra", "a", "c"]);
    assert.deepEqual(after.dashboards, [3, 1, 2, 0].map(i => changed.dashboards[i]));
    await page.reload();
    await nav("b").waitFor();
    assert.deepEqual(await rail(), ids(after));
    assert.equal(await apply.count(), 0);
    await page.click("#overviewEditToggle");
    const newerAgain = await write(["extra", "b", "a", "c"]);
    await nav("c").press("Shift+ArrowUp");
    await apply.waitFor();
    await notice.getByRole("button", { name: "Dismiss" }).click();
    await page.reload();
    await nav("b").waitFor();
    assert.equal(await apply.count(), 0);
    assert.deepEqual(await read(), newerAgain);
  });

test("workspace: two packaged products, desktop and compact profiles, conflict copy and peer round trip",
  { skip: !official && "requires a packaged official UI", timeout: 60000 }, async t => {
    const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
    const peer = await machine(t, { secondCard: true, machineId:"peer" });
    const hub = await machine(t, { peer, secondCard: true });
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    t.after(() => browser.close());
    const profile = await browser.newContext({ viewport: { width: 1400, height: 960 } });
    const desktop = await profile.newPage();
    const compact = await browser.newPage({ viewport: { width: 390, height: 840 } });
    for (const page of [desktop, compact]) await checkTraffic(t, page, hub.origin);
    const destination = await browser.newPage();
    for (const page of [desktop, compact, destination]) {
      page.setDefaultTimeout(6000);
      page.on("pageerror", () => t.diagnostic("Dashboard script error"));
    }
    const recovery = "/__orqella/recovery";
    const read = async (page = desktop, machine = hub) =>
      (await page.request.get(machine.origin + "/api/v1/dashboards")).json();
    const use = (page, product) => page.locator("article", { hasText: product }).getByText("Use on this client").click();
    await installProducts(hub, desktop);
    await use(desktop, "io.orqella.shell");
    const settings = async () => {
      await desktop.click("[data-view=settings]");
      await desktop.click("[data-settings-tab=dashboards]");
    };
    await settings();
    await desktop.fill("#newDashboardName", "Studio");
    await desktop.click("#createDashboard");
    await desktop.locator("#toasts", { hasText: "Dashboard created" }).waitFor();
    await desktop.click("#overviewEditToggle");
    for (const id of ["sample", "second"]) {
      const write = desktop.waitForResponse(r => r.url().endsWith("/dashboards") && r.request().method() === "PUT");
      await desktop.check(`[data-overview-toggle="${id}"]`);
      assert.equal((await write).status(), 200);
    }
    const base = await read();
    const id = base.dashboards.find(d => d.name === "Studio").id;
    assert.equal(base.layouts[id], undefined);
    await hub.unlock(compact, recovery);
    await use(compact, "io.orqella.examples.atlas");
    await compact.getByRole("button", { name: "Dashboards", exact: true }).click();
    const studio = compact.locator("article", { hasText: "Studio" });
    const move = studio.getByRole("button", { name: "Move Second first · mobile" });
    await move.waitFor();
    assert.deepEqual(await read(), base, "opening Atlas must not seed layouts");
    const resize = async () => {
      const saved = desktop.waitForResponse(r => r.url().endsWith(`/${id}/layout/desktop`));
      await desktop.locator("[data-overview-resize=sample]").press("ArrowDown");
      assert.equal((await saved).status(), 200);
    };
    await resize();
    await move.click();
    await studio.getByText("Move Probe first · mobile").waitFor();
    const first = await read();
    assert.deepEqual(first.layouts[id].mobile.order, ["second", "sample"]);
    const geometry = first.layouts[id].desktop;
    assert.ok(geometry.sizes.sample.height > 1);
    await studio.getByText("View cards").click();
    assert.deepEqual(await compact.locator("main h2").allTextContents(), ["Second", "Probe"]);
    await compact.setViewportSize({ width: 1200, height: 900 });
    await compact.getByRole("button", { name: "Dashboards", exact: true }).click();
    const race = studio.getByText("Move Second first · desktop");
    await race.waitFor();
    await resize();
    await race.click();
    await compact.locator("[role=status]", { hasText: "Both edits kept" }).waitFor();
    const kept = await read();
    const copy = kept.dashboards.find(item => item.name === "Studio (copy 1)");
    assert.ok(copy);
    assert.deepEqual(kept.layouts[copy.id].desktop.order, ["second", "sample"]);
    assert.equal(kept.layouts[id].desktop.sizes.sample.height, geometry.sizes.sample.height + 1);
    assert.deepEqual(kept.layouts[id].mobile, kept.layouts[copy.id].mobile);
    await desktop.reload();
    await settings();
    const template = desktop.locator(`[data-dashboard-template="${id}"]`);
    await copyBoard(desktop, await template.count() ? template : desktop.locator(`[data-dashboard-sync="${id}"]`), 1);
    await peer.unlock(destination, recovery);
    await destination.locator("#install").waitFor();
    const received = await read(destination, peer);
    assert.deepEqual(received.layouts[id], kept.layouts[id]);
    assert.equal(received.dashboards.some(row => row.id === copy.id), false);
    await compact.goto(hub.origin + recovery);
    await compact.setViewportSize({ width: 390, height: 840 });
    await use(compact, "io.orqella.shell");
    await compact.click("#mobileMenuButton");
    await compact.click(`#mobileMenu [data-page-key="dashboard:${id}"]`);
    await compact.waitForSelector("[data-overview-card=second]");
    assert.deepEqual(await compact.locator("[data-overview-card]").evaluateAll(
      cards => cards.map(card => card.dataset.overviewCard)), ["second", "sample"]);
    assert.deepEqual(await read(), kept);

    // The list fills just before an official edit conflicts. The new copy
    // cannot fit. Neither the other tab nor a different product may submit it.
    const replace = async (doc, dashboards) => {
      const saved = await desktop.request.put(hub.origin + "/api/v1/dashboards", {
        headers: { "X-Orqella": "1" }, data: { revision: doc.revision, dashboards },
      });
      assert.equal(saved.status(), 200);
      return saved.json();
    };
    const full = await replace(kept, [...kept.dashboards,
      ...Array.from({ length: 50 - kept.dashboards.length }, (_, index) =>
        ({ id: `extra-${index}`, name: `Extra ${index}`, visible: {} }))]);
    await desktop.reload();
    await settings();
    await desktop.fill(`[data-dashboard-name="${id}"]`, "Local studio");
    const competing = await replace(full, full.dashboards.map(item =>
      item.id === id ? { ...item, name: "Remote studio" } : item));
    await desktop.click(`[data-dashboard-rename="${id}"]`);
    const warning = desktop.locator("#dashboardSync", { hasText: "50 dashboards" });
    await warning.waitFor();
    await desktop.click(`[data-dashboard-sync="${id}"]`);
    const dialog = desktop.locator("dialog.board-copy");
    if (await dialog.count()) {
      await dialog.getByText("Preview", { exact:true }).click();
      await dialog.getByText(/Finish saving/).waitFor();
      assert.equal(await dialog.getByRole("button", {name:/^Create /}).count(), 0);
      await dialog.getByText("Close", { exact:true }).click();
    } else await desktop.locator("#toasts", { hasText: "Finish saving" }).waitFor();
    const download = desktop.waitForEvent("download");
    await warning.getByText("Download private draft").click();
    const file = JSON.parse(await readFile(await (await download).path(), "utf8"));
    assert.equal(file.format, "orqella.private-workspace-draft");
    const pending = file.record.data.draft.dashboards.find(row => row.name === "Local studio (copy 1)");
    assert.ok(pending);
    assert.deepEqual(await read(), competing);
    const sibling = await profile.newPage();
    sibling.setDefaultTimeout(6000);
    await sibling.goto(hub.origin);
    await sibling.click("[data-view=settings]");
    await sibling.click("[data-settings-tab=dashboards]");
    await sibling.getByText("Recover edits").waitFor();
    assert.deepEqual(await read(), competing);
    await sibling.close();
    await desktop.goto(hub.origin + recovery);
    await use(desktop, "io.orqella.examples.atlas");
    await desktop.getByRole("button", { name: "Dashboards", exact: true }).click();
    await desktop.getByText("Remote studio", { exact: true }).waitFor();
    assert.equal(await desktop.getByText("Retry save").count(), 0);
    assert.deepEqual(await read(), competing);
    await replace(competing, competing.dashboards.slice(0, -1));
    await desktop.goto(hub.origin + recovery);
    await use(desktop, "io.orqella.shell");
    await settings();
    desktop.once("dialog", dialog => dialog.accept());
    const retry = desktop.waitForResponse(r => r.url().endsWith("/dashboards") &&
      r.request().method() === "PUT" && r.ok());
    await desktop.getByText("Recover edits").click();
    assert.ok((await retry).request().postDataJSON().initialLayouts[pending.id]);
    await desktop.getByText("Recover edits").waitFor({ state: "detached" });
    const after = await read();
    assert.equal(after.dashboards.length, 50);
    assert.equal(after.dashboards.find(row => row.id === id).name, "Remote studio");
    assert.deepEqual(after.dashboards.find(row => row.id === pending.id), pending);
    assert.deepEqual(after.layouts[pending.id].mobile.order, kept.layouts[id].mobile.order);
    assert.deepEqual(after.layouts[pending.id].desktop.sizes, kept.layouts[id].desktop.sizes);
  });
