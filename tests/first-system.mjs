import test from "node:test";
import assert from "node:assert/strict";
import { machine } from "../shell-kit/conformance/fleet.mjs";

// Explicit opt-in: the normal fixture never fetches the public catalog.
test("packaged Dashboard: fresh hub, catalog recovery, live System with metrics only", {
  skip: !process.env.ORQELLA_OFFICIAL_PACKAGE || !process.env.ORQELLA_TEST_SYSTEM_VERSION,
  timeout: 90000,
}, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const hub = await machine(t, { fresh:true,
    indexUrl:"https://raw.githubusercontent.com/orqella/orqella-module-index/main/index.json" });
  const bundle = process.env.ORQELLA_OFFICIAL_PACKAGE;
  const review = JSON.parse(hub.shell("install", bundle, "--activate"));
  assert.equal(review.manifest.product.id, "io.orqella.shell");
  hub.shell("install", bundle, "--activate", "--approve", review.digest,
    ...review.manifest.connect_report ? ["--reviewed-connect",review.manifest.connect_report.tree_sha256] : []);
  const browser = await chromium.launch({executablePath:process.env.CHROMIUM_PATH});
  t.after(() => browser.close());
  const page = await browser.newPage({viewport:{width:390,height:820},reducedMotion:"reduce"});
  page.setDefaultTimeout(25000);
  const writes = [];
  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  page.on("request", r => {
    if (r.url().endsWith("/modules/lifecycle")) {
      const {action,preview} = r.postDataJSON();
      if (action !== "index_sources") writes.push(`${action}:${preview ? "preview" : "apply"}`);
    }
    if (r.url().endsWith("/permissions/reviewed")) writes.push("grant");
  });
  const index = "**/nodes/local/module-index";
  await page.route(index, r => r.fulfill({status:503,body:"Catalog offline"}));
  await hub.unlock(page);
  await page.locator("#trySystem").press("Enter");
  await page.getByText("Module index unavailable").waitFor();
  await page.unroute(index);
  await page.locator("#moduleIndexRefresh").press("Enter");
  const install = page.locator("[data-install-index=system]");
  await install.press("Enter");
  const dialog = page.locator("dialog.change-review");
  await dialog.waitFor();
  const text = await dialog.innerText();
  assert.ok(text.includes(`system v${process.env.ORQELLA_TEST_SYSTEM_VERSION}`));
  assert.match(text,/New access on install: node.metrics/);
  assert.match(text,/Off until approved: .*backend/);
  const start = performance.now();
  await dialog.locator("[value=apply]").press("Enter");
  const card = page.frameLocator("[data-overview-frame=system]");
  for (const id of ["cpu","mem"]) await card.locator(`#${id}`).filter({hasText:/^\d+%$/}).waitFor();
  t.diagnostic(`Confirmation to first CPU and memory: ${Math.round(performance.now()-start)} ms, ${browser.version()}`);
  const session = hub.origin + "/__orqella/session";
  await page.route(session, r => r.abort());
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  const notice = page.locator("[data-overview-card=system] [role=status]").filter({hasText:/Access paused/});
  await notice.waitFor();
  const before = await card.locator("#updated").textContent();
  await page.unroute(session);
  const restored = performance.now();
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  await notice.waitFor({state:"hidden"});
  await card.locator("#updated").evaluate((el,previous) => new Promise((resolve,reject) => {
    const timer = setTimeout(() => reject(Error("Card still stale")),12000);
    const sample = () => {
      if (el.textContent === previous || !/\d/.test(el.textContent) ||
          document.querySelector("#state")?.textContent !== "live") return requestAnimationFrame(sample);
      clearTimeout(timer);
      resolve();
    };
    sample();
  }),before);
  t.diagnostic(`Restored access to a new card timestamp: ${Math.round(performance.now()-restored)} ms`);
  const inventory = await (await page.request.get(hub.origin + "/api/v1/nodes/local/modules")).json();
  assert.deepEqual(inventory.map(m => [m.id,m.version,m.source,m.granted_permissions]),
    [["system",process.env.ORQELLA_TEST_SYSTEM_VERSION,"index:system",["node.metrics"]]]);
  assert.deepEqual(writes,["install:preview","install:apply"]);
  assert.deepEqual(errors,[]);
});
