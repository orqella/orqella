import assert from "node:assert/strict";
import { test } from "node:test";
import { copyFile, mkdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { machine } from "./fleet.mjs";

test("read-only shell: machine navigation cancels stale inventories and never writes shared data",
  { timeout: 30000 }, async t => {
    const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
    const peer = await machine(t, { version: "2.0.0" });
    const web = join(peer.home, "reader");
    await mkdir(join(web, "ui"), { recursive: true });
    await copyFile(new URL("../kit.js", import.meta.url), join(web, "kit.js"));
    await copyFile(new URL("./reader.js", import.meta.url), join(web, "ui/reader.js"));
    await writeFile(join(web, "index.html"), '<!doctype html><body><script type="module" src="/assets/ui/reader.js"></script>');
    const hub = await machine(t, { peer, web });
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    t.after(() => browser.close());
    const page = await browser.newPage();
    page.setDefaultTimeout(5000);
    const writes = [], errors = [];
    page.on("pageerror", () => errors.push("Dashboard script error"));
    page.on("request", req => {
      const path = new URL(req.url()).pathname;
      if (path.startsWith("/api/") && req.method() !== "GET") writes.push(path);
    });
    await hub.unlock(page);
    const menu = page.getByLabel("Machine");
    await page.getByText("Showing local").waitFor();
    const block = Promise.withResolvers(), started = Promise.withResolvers();
    t.after(() => block.resolve());
    await page.route("**/api/v1/nodes/peer/modules", async route => {
      started.resolve();
      await block.promise;
      await route.continue().catch(() => {});
    }, { times: 1 });
    const cancelled = page.waitForEvent("requestfailed", req => req.url().endsWith("/nodes/peer/modules"));
    await menu.selectOption("peer");
    await started.promise;
    await menu.selectOption("local");
    block.resolve();
    await cancelled;
    await page.getByText("Showing local").waitFor();
    assert.equal(await page.locator("li").textContent(), "Probe · 1.0.0");
    await menu.selectOption("peer");
    await page.getByText("Showing peer").waitFor();
    assert.equal(await page.locator("li").textContent(), "Probe · 2.0.0");
    await page.context().clearCookies();
    await page.evaluate(() => window.dispatchEvent(new Event("focus")));
    await page.getByText("expired").waitFor();
    assert.equal(await page.locator("option, li").count(), 0);
    assert.deepEqual(writes, []);
    assert.deepEqual(errors, []);
  });
