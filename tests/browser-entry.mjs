// Exercise the shipped dashboard and a real isolated app. Only Serve is
// simulated: Chromium sees an HTTPS tab and the daemon sees forwarded headers.
import assert from "node:assert/strict";
import { once } from "node:events";
import { readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { join } from "node:path";
import test from "node:test";
import { pathToFileURL } from "node:url";

const { machine } = await import(pathToFileURL(join(process.env.ORQELLA_SHELL_KIT, "conformance/fleet.mjs")));
const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
const serve = "https://127.0.0.1:9443";

test("Serve on Self uses one local browser identity; remote Serve never launches on localhost", async t => {
  const seen = [];
  const app = createServer((req, res) => {
    seen.push([req.url, req.headers.cookie]);
    if (req.url === "/pair") res.setHeader("Set-Cookie", "login=fixture; Path=/; HttpOnly; SameSite=Lax");
    res.writeHead(200, { "Content-Type": "text/html" }).end("<p>Isolated app</p>");
  });
  app.listen(0, "127.0.0.1");
  await once(app, "listening");
  t.after(() => { app.closeAllConnections(); app.close(); });
  const hub = await machine(t, { serve: true, apps: app.address().port });
  const fake = join(hub.home, "test-tailnet");
  const original = await readFile(fake, "utf8");
  await writeFile(fake, original.replace('"DNSName":"127.0.0.1."',
    '"DNSName":"127.0.0.1.","ID":"test","TailscaleIPs":["100.64.0.9"]'));
  await hub.restart();
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage();
  page.setDefaultTimeout(8000);
  const local = hub.origin.replace("127.0.0.1", "orqella.localhost");
  let source = "100.64.0.9";
  const requests = [];
  await page.route(serve + "/**", async route => {
    const req = route.request();
    const path = req.url().slice(serve.length);
    requests.push(path);
    const headers = { ...await req.allHeaders(), host: "127.0.0.1:9443", "x-forwarded-proto": "https",
      "x-forwarded-for": `100.64.0.9, ${source}`, "tailscale-user-login": "fixture@example.test" };
    if (req.isNavigationRequest()) headers["sec-fetch-dest"] = "document";
    if (req.method() === "POST") headers.origin = serve;
    const response = await page.request.fetch(hub.origin + path, { method: req.method(), headers,
      data: req.postDataBuffer() ?? undefined, maxRedirects: 0 });
    if (path.startsWith("/?module")) assert.match(await response.text(), /__orqella\/local\.js/);
    await route.fulfill({ response });
  });
  await page.goto(serve + "/?module=sample");
  await page.waitForURL(local + "/**");
  await page.frameLocator("#moduleFrame").getByText("local:page:sample:1.0.0").waitFor();
  assert.equal(page.url(), local + "/");
  const revision = () => page.evaluate(async () => (await (await fetch("/__orqella/session")).json()).session_revision);
  const before = await revision();
  assert.ok(before);
  await page.evaluate(() => localStorage.setItem("draft", "retained"));
  await page.goto(serve);
  await page.waitForURL(local + "/");
  assert.equal(await revision(), before);
  assert.equal(await page.evaluate(() => localStorage.getItem("draft")), "retained");
  const launch = handoff => page.evaluate(async handoff => {
    const { presentApp } = await import(new URL("./apps.js", document.querySelector('script[src*="/js/frames.js"]').src));
    const signal = new AbortController().signal;
    const info = await window.OrqellaApi.request("/api/v1/info", { signal });
    const host = "demo.orqella.localhost";
    try {
      await presentApp({ host, mount: "demo", node: "local", url: `http://${host}/`, handoff, path: "/panel" },
        { hub: window.OrqellaApi, info, signal, show: () => document.body.appendChild(document.createElement("iframe")) });
      return true;
    } catch (e) { return e.code; }
  }, handoff);
  await page.waitForFunction(() => window.__orqellaSessionReady);
  assert.equal(await launch("/pair"), true);
  assert.deepEqual(seen, [["/pair", undefined], ["/panel", "login=fixture"]]);
  assert.equal(await launch(""), true);
  assert.deepEqual(seen.at(-1), ["/panel", "login=fixture"]);
  source = "100.64.0.10";
  await writeFile(fake, original.replace("100.64.0.9", source).replace('"StableID":"test"', '"StableID":"other"'));
  await page.goto(serve);
  await page.waitForFunction(() => window.__orqellaSessionReady);
  assert.equal(page.url(), serve + "/");
  assert.equal(await launch("/never-send"), "adapter");
  await page.getByRole("link", { name: "Open Connect" }).waitFor();
  assert.ok(!requests.includes("/api/v1/apps/access"));
  assert.equal(seen.length, 3);
});
