import assert from "node:assert/strict";
import test from "node:test";
import { machine } from "../shell-kit/conformance/fleet.mjs";

const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");

test("local entry preserves the bookmark until sign-in in the same profile", async t => {
  const hub = await machine(t);
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const profile = await browser.newContext();
  const page = await profile.newPage();
  page.on("pageerror", error => t.diagnostic(error.message));
  for (const url of [hub.origin + "/?focus=sample", hub.origin + "/__orqella/recovery"]) {
    await page.goto(url);
    await page.getByRole("heading", { name: "Sign in on this computer" }).waitFor({ timeout: 5000 });
    assert.equal(await page.locator("#localSignIn code").textContent(), "orqella open");
    assert.equal(page.url(), url);
  }
  await page.goto(hub.origin + "/?module=sample");
  await page.getByText("Unlock Orqella").waitFor({ timeout: 5000 });
  const other = await profile.newPage();
  await hub.unlock(other);
  await other.waitForSelector("#app:not([hidden])", { timeout: 8000 });
  await page.reload();
  await page.waitForSelector("#moduleHost:not([hidden])", { timeout: 8000 });
  assert.equal(await page.locator("#localSignIn").count(), 0);
  await page.goto(hub.origin + "/__orqella/recovery");
  await page.getByText("Try another interface · Focus").click({ timeout: 4000 });
  const requests = [];
  page.on("request", request => { if (request.method() === "POST") requests.push(request.method()); });
  await page.getByText("Fill in Focus publisher").click();
  assert.equal(await page.inputValue("#publisher [name=product]"), "io.orqella.focus");
  assert.equal(await page.inputValue("#publisher [name=repository]"), "orqella/orqella-focus");
  assert.equal(await page.inputValue("#publisher [name=key]"), "U0xHS6bY1dDBefxPJSkwytOk9q7nCebBZsyF9PVRqP5Qlkf9JMdncing");
  assert.deepEqual(requests, []);
});
