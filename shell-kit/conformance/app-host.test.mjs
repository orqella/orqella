import assert from "node:assert/strict";
import { test } from "node:test";
import { createServer } from "node:http";
import { once } from "node:events";
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { machine } from "./fleet.mjs";
import { destinationPath } from "../destinations.js";

async function application(t, name) {
  const requests = [];
  const server = createServer((req, res) => {
    requests.push({ path: req.url, method: req.method, headers: req.headers });
    if (req.url.startsWith("/denied")) return res.writeHead(403).end("Denied");
    res.writeHead(200, { "Content-Type": "text/html" });
    res.end(`<p>${name}</p><textarea id="draft"></textarea>`);
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => { server.closeAllConnections(); server.close(); });
  return { port: server.address().port, requests };
}

const descriptor = { version: 1, hub: "desk", kind: "app", node: "local", machine: "desk", mount: "demo" };

test("independent app verifies the exact remote mount and retains its document across interruptions", { timeout: 60000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const upstream = await application(t, "Remote app");
  const namesake = await application(t, "Other app");
  const peer = await machine(t, { machineId: "studio", apps: upstream.port });
  const hub = await machine(t, { machineId: "desk", apps: namesake.port, routes: [peer.routeAs("studio-route")] });
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const context = await browser.newContext();
  const home = await context.newPage();
  await hub.unlock(home, "/__orqella/recovery");
  await home.locator("#install").waitFor();
  const page = await context.newPage();
  page.setDefaultTimeout(10000);
  const errors = [], calls = [];
  page.on("pageerror", error => errors.push(error.message));
  page.on("request", request => {
    const url = new URL(request.url());
    if (url.pathname.startsWith("/api/v1/apps/")) calls.push({ path: url.pathname, method: request.method() });
  });
  await page.goto(hub.origin + destinationPath({ ...descriptor, node: "studio", machine: "studio" }));
  const frame = page.frameLocator("main > iframe");
  await frame.getByText("Remote app", { exact: true }).waitFor();
  await frame.locator("#draft").fill("Retain remote work");
  await page.waitForFunction(() => document.querySelector("aside").hidden);
  await home.close();
  const documents = () => upstream.requests.filter(request => request.path === "/" && request.method === "GET").length;
  const opened = documents();
  assert.equal(namesake.requests.length, 0, "never uses the hub's same-name mount");
  await peer.stop();
  await page.locator("#status", { hasText: "Your app is paused" }).waitFor();
  assert.equal(await frame.locator("#draft").inputValue(), "Retain remote work");
  await peer.restart();
  await page.click("#retry");
  await page.waitForFunction(() => document.querySelector("aside").hidden);
  assert.equal(await frame.locator("#draft").inputValue(), "Retain remote work");
  assert.equal(await frame.locator("body").evaluate(async () => (await fetch("/write", { method: "POST" })).status), 200);
  assert.equal(documents(), opened);
  assert.equal(calls.filter(call => call.path === "/api/v1/apps/access").length, 1, "no launch replay during resume");

  let interrupted = true;
  await page.route("**/__orqella/session", route => interrupted
    ? route.fulfill({ status: 503, body: "Temporary interruption" }) : route.continue());
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await page.locator("#status", { hasText: "Your app is paused" }).waitFor();
  interrupted = false;
  await page.click("#retry");
  await page.waitForFunction(() => document.querySelector("aside").hidden);
  assert.equal(await frame.locator("#draft").inputValue(), "Retain remote work");
  assert.equal(documents(), opened);
  await page.unroute("**/__orqella/session");

  // The same machine/mount name now points at a different configured app.
  await peer.stop();
  const config = join(peer.home, "config/config.toml");
  const original = await readFile(config, "utf8");
  await writeFile(config, original.replace(`127.0.0.1:${upstream.port}`, `127.0.0.1:${namesake.port}`));
  await peer.restart();
  await page.locator("#status", { hasText: "destination changed" }).waitFor();
  assert.equal(await frame.locator("#draft").inputValue(), "Retain remote work");
  await frame.locator("#draft").fill("Still editable while paused");
  assert.equal(await frame.locator("body").evaluate(async () => (await fetch("/never", { method: "POST" })).status), 409);
  assert.equal(namesake.requests.length, 0, "old access cannot forward even background writes to the replacement app");
  assert.equal(documents(), opened);
  assert.ok(upstream.requests.every(request => !Object.keys(request.headers).some(key => key.startsWith("x-orqella-app-"))));
  await page.route("**/__orqella/session", route => route.fulfill({
    json: { privileged: false, dashboard: true, session_revision: null },
  }));
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await page.locator("#status", { hasText: "Sign in to this hub" }).waitFor();
  assert.equal(await page.locator("main iframe").count(), 0);
  assert.deepEqual(errors, []);
});

test("app launch envelopes deliver a handoff once after the launcher closes and never replay failures", { timeout: 60000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const upstream = await application(t, "Local app");
  const hub = await machine(t, { machineId: "desk", apps: upstream.port, permissions: ["app.open"] });
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const context = await browser.newContext();
  const launcher = await context.newPage();
  launcher.setDefaultTimeout(10000);
  await hub.unlock(launcher, "/__orqella/recovery");
  await launcher.locator("#install").waitFor();
  const [installed] = await (await launcher.request.get(hub.origin + "/api/v1/nodes/local/modules")).json();
  const reviewed = await launcher.request.post(hub.origin + "/api/v1/nodes/local/modules/sample/permissions/reviewed", {
    headers: { "X-Orqella": "1" }, data: { permission_revision: installed.permission_revision, permissions: ["app.open"] },
  });
  assert.equal(reviewed.ok(), true, await reviewed.text());
  await launcher.goto(hub.origin + destinationPath({ version: 1, hub: "desk", kind: "module", node: "local", machine: "desk", module: "sample" }));
  const module = launcher.frameLocator("main > iframe");
  await module.locator("p", { hasText: "local:page:sample" }).waitFor();
  await module.locator("body").evaluate(async () => window.orqella.call("app.open", {
    mount: "demo", path: "/work?item=a%20b", handoff: "/login?proof=synthetic",
  }));
  await launcher.locator("#appLaunch").waitFor();
  const link = await launcher.locator("#appLaunch").getAttribute("href");
  assert.equal(link.includes("synthetic"), false);
  assert.equal(link.includes("/work"), false);
  await launcher.close();
  const page = await context.newPage();
  page.setDefaultTimeout(10000);
  await page.goto(hub.origin + link);
  await page.frameLocator("main > iframe").getByText("Local app", { exact: true }).waitFor();
  await page.waitForFunction(() => document.querySelector("aside").hidden);
  assert.equal(new URL(page.url()).hash, "");
  assert.equal(await page.evaluate(() => JSON.stringify(history.state)), "null");
  assert.equal(upstream.requests.filter(request => request.path === "/login?proof=synthetic").length, 1);
  assert.equal(upstream.requests.filter(request => request.path === "/work?item=a%20b").length, 1);
  await page.frameLocator("main > iframe").locator("#draft").fill("Keep existing app");
  const replay = await context.newPage();
  await replay.goto(hub.origin + link);
  await replay.locator("#status", { hasText: "Could not open this app" }).waitFor();
  assert.equal(upstream.requests.filter(request => request.path.startsWith("/login")).length, 1);

  const prepared = await page.request.post(hub.origin + "/api/v1/apps/entry", {
    headers: { "X-Orqella": "1" }, data: { node: "local", mount: "demo", machine: "desk", path: "/never", handoff: "/denied?proof=synthetic" },
  });
  assert.equal(prepared.ok(), true, await prepared.text());
  assert.equal(prepared.headers()["cache-control"], "no-store");
  const { code } = await prepared.json();
  await page.goto(hub.origin + destinationPath(descriptor) + `#orqella_launch=${code}`);
  await page.getByRole("link", { name: "Open new app view" }).waitFor();
  assert.equal(new URL(page.url()).hash, "", "fragment-only entry also removes its private code");
  assert.equal(await page.frameLocator("main > iframe").locator("#draft").inputValue(), "Keep existing app");
  const failedLaunch = await context.newPage();
  failedLaunch.setDefaultTimeout(10000);
  await failedLaunch.goto(hub.origin + destinationPath(descriptor) + `#orqella_launch=${code}`);
  await failedLaunch.locator("#status", { hasText: "fresh sign-in link" }).waitFor();
  assert.equal(await failedLaunch.locator("iframe[hidden]").count(), 0);
  assert.equal(upstream.requests.some(request => request.path === "/never"), false);
  await failedLaunch.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  assert.equal(upstream.requests.filter(request => request.path.startsWith("/denied")).length, 1);
  assert.ok(upstream.requests.every(request => !request.path.includes("__orqella") &&
    !request.headers.cookie?.includes("orqella_")));
});

test("app entries reject wrong hub, machine, mount, binding and session-owned envelope", { timeout: 30000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const upstream = await application(t, "Must stay unopened");
  const peer = await machine(t, { machineId: "replacement", apps: upstream.port });
  const hub = await machine(t, { machineId: "desk", apps: upstream.port, routes: [peer.routeAs("saved", "studio")] });
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage();
  page.setDefaultTimeout(7000);
  await hub.unlock(page, "/__orqella/recovery");
  await page.locator("#install").waitFor();
  for (const target of [
    { ...descriptor, hub: "other", machine: "other" },
    { ...descriptor, node: "studio", machine: "studio" },
    { ...descriptor, mount: "missing" },
  ]) {
    await page.goto(hub.origin + destinationPath(target));
    await page.locator("#status", { hasText: /different hub|Could not open this app/ }).waitFor();
    assert.equal(await page.locator("main iframe").count(), 0);
  }
  const current = await (await page.request.get(hub.origin + "/api/v1/apps/destination?node=local&mount=demo&machine=desk")).json();
  const denied = await page.request.post(hub.origin + "/api/v1/apps/access", {
    headers: { "X-Orqella": "1" }, data: { node: "local", mount: "demo", host: current.host,
      expected: { machine: "desk", binding: "0".repeat(64) } },
  });
  assert.equal(denied.status(), 409);
  const prepared = await page.request.post(hub.origin + "/api/v1/apps/entry", {
    headers: { "X-Orqella": "1" }, data: { node: "local", mount: "demo", machine: "desk", handoff: "/login" },
  });
  const { code } = await prepared.json();
  const other = await browser.newPage();
  await hub.unlock(other, "/__orqella/recovery");
  await other.locator("#install").waitFor();
  const response = await other.request.post(hub.origin + "/api/v1/apps/entry/consume", {
    headers: { "X-Orqella": "1" }, data: { code, node: "local", mount: "demo", machine: "desk" },
  });
  assert.equal(response.status(), 403);
  assert.equal(upstream.requests.length, 0);
});
