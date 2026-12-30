import assert from "node:assert/strict";
import { test } from "node:test";
import { machine } from "./fleet.mjs";
import { destinationPath } from "../destinations.js";

const local = { version: 1, hub: "host-fixture", kind: "module", node: "local", machine: "host-fixture", module: "sample" };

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
  await page.locator("#status", { hasText: "not supported" }).waitFor();
  assert.equal((await fetch(hub.origin + "/__orqella/view-assets/unknown.js")).status, 404);
});
