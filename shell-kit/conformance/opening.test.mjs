import assert from "node:assert/strict";
import { join } from "node:path";
import { test } from "node:test";
import { machine } from "./fleet.mjs";

test("normal launch stays on an opening canvas until the approved destination is ready", {
  timeout: 30000,
}, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const hub = await machine(t, { fresh: true });
  hub.shell("init", "opening", "--id", "org.example.opening", "--name", "Opening fixture");
  hub.shell("pack", "opening");
  const archive = join(hub.home, "opening/dist/orqella-shell-0.1.0.tar.gz");
  const { digest } = JSON.parse(hub.shell("install", archive, "--activate"));
  hub.shell("install", archive, "--activate", "--approve", digest);

  // Check the actual server-rendered response, before any JavaScript runs.
  const html = await (await fetch(hub.origin)).text();
  assert.match(html, /<title>Opening Orqella · Orqella<\/title>/);
  assert.match(html, /data-presentation="opening"/);
  assert.ok(!html.includes("{{"), "all initial presentation fields are rendered");

  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage({ viewport: { width: 390, height: 844 } });
  page.setDefaultTimeout(5000);
  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  let proceed;
  const blocked = new Promise(resolve => { proceed = resolve; });
  t.after(() => proceed());
  await page.route("**/api/v1/shell/products", async route => {
    await blocked;
    await route.continue();
  });
  await hub.unlock(page, "/");
  await page.locator('body[data-presentation="opening"]').waitFor();
  assert.equal(await page.locator("h1").textContent(), "Opening Orqella");
  assert.equal(await page.locator("#status").textContent(), "Connecting to your workspace…");
  assert.equal(await page.locator('nav[aria-label="Recovery"]').isVisible(), false);
  assert.equal(await page.locator("#controls").isVisible(), false);
  assert.equal(await page.locator("#openingHelp summary").isVisible(), true);
  assert.equal(await page.evaluate(() =>
    document.documentElement.scrollWidth <= document.documentElement.clientWidth), true);
  proceed();
  await page.waitForURL(/\/__orqella\/ui\//);
  assert.equal(await page.title(), "My shell", "the scaffold's own document is now presented");
  assert.deepEqual(errors, []);

  // Explicit recovery retains its own presentation.
  await page.goto(hub.origin + "/__orqella/recovery");
  await page.locator("#products article").first().waitFor();
  assert.equal(await page.locator("h1").textContent(), "Shells and recovery");
  assert.equal(await page.locator('nav[aria-label="Recovery"]').isVisible(), true);
  assert.equal(await page.locator("#openingHelp").isVisible(), false);

  // A new, unsigned-in browser gets usable in-place sign-in instructions.
  const locked = await browser.newPage();
  locked.setDefaultTimeout(5000);
  await locked.goto(hub.origin);
  await locked.locator("#localSignIn").waitFor();
  assert.equal(await locked.locator("h1").textContent(), "Sign in on this computer");
  assert.equal(await locked.locator("#openingHelp").isVisible(), false);

  // A connection error must reveal actions rather than leave an inert splash.
  const offline = await browser.newPage();
  offline.setDefaultTimeout(5000);
  await offline.route("**/__orqella/session", route => route.fulfill({ status: 503, body: "Unavailable" }));
  await offline.goto(hub.origin);
  await offline.locator('[role="alert"]', { hasText: "Could not verify hub access" }).waitFor();
  assert.equal(await offline.locator('nav[aria-label="Recovery"]').isVisible(), true);
  assert.equal(await offline.locator('[role="alert"]:focus').count(), 1);
});
