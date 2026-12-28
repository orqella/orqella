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
  await page.waitForURL(local + "/?module=sample", { waitUntil: "commit" });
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
  await page.waitForFunction(() => window.__orqellaSessionReady);
  assert.equal(await launch(page, "/pair"), true);
  assert.deepEqual(seen, [["/pair", undefined], ["/panel", "login=fixture"]]);
  assert.equal(await launch(page, ""), true);
  assert.deepEqual(seen.at(-1), ["/panel", "login=fixture"]);
  const loopback = [];
  await page.route(local + "/__orqella/probe", async route => {
    const req = route.request();
    loopback.push(req.method());
    await route.fulfill({ json: { origin: serve, answer: "0".repeat(32) } });
  });
  await page.goto(serve);
  await page.getByRole("link", { name: "Continue over Tailscale" }).waitFor();
  assert.equal(page.url(), serve + "/__orqella/local");
  assert.deepEqual(loopback, ["POST"]);
  await page.unroute(local + "/__orqella/probe");
  source = "100.64.0.10";
  await writeFile(fake, original.replace("100.64.0.9", source).replace('"StableID":"test"', '"StableID":"other"'));
  await page.goto(serve);
  await page.waitForFunction(() => window.__orqellaSessionReady);
  assert.equal(page.url(), serve + "/");
  assert.equal(await launch(page, "/never-send"), "adapter");
  await page.getByRole("link", { name: "Open Connect" }).waitFor();
  assert.ok(!requests.includes("/api/v1/apps/access"));
  assert.equal(seen.length, 3);
});

function launch(page, handoff, mount = "demo", node = "local") {
  return page.evaluate(async ({ handoff, mount, node }) => {
    const { presentApp } = await import(new URL("./apps.js", document.querySelector('script[src*="/js/frames.js"]').src));
    const signal = new AbortController().signal;
    const info = await window.OrqellaApi.request("/api/v1/info", { signal });
    const host = `${mount}${node === "local" ? "" : "." + node}.orqella.localhost`;
    try {
      await presentApp({ host, mount, node, url: `http://${host}/`, handoff, path: "/panel" },
        { hub: window.OrqellaApi, info, signal, show: () => document.body.appendChild(document.createElement("iframe")) });
      return true;
    } catch (e) { return e.code; }
  }, { handoff, mount, node });
}

test("OpenCode pairing finishes once even with an offline worker serving the app root", async t => {
  const seen = [];
  const app = createServer((req, res) => {
    assert.equal(req.headers["x-orqella-app-handoff"], undefined);
    if (req.url === "/sw.js") return res.writeHead(200, { "Content-Type": "text/javascript" }).end(`
      self.addEventListener("fetch", e => {
        if (new URL(e.request.url).pathname === "/") e.respondWith(new Response("cached root"));
      });`);
    seen.push([req.url, req.headers.cookie]);
    if (req.url.startsWith("/auth/connect/")) {
      assert.equal(req.headers.accept, "application/json");
      if (req.url.endsWith("/rune")) {
        return res.writeHead(200, { "Content-Type": "application/json; charset=utf-8" })
          .end(JSON.stringify({ token: "fixture-session" }));
      }
      if (req.url.endsWith("/missing")) {
        return res.writeHead(200, { "Content-Type": "application/json" }).end("{}");
      }
      if (req.url.endsWith("/fragment")) {
        return res.writeHead(302, { Location: "/#pair=fixture" }).end();
      }
      res.setHeader("Set-Cookie", "login=paired; HttpOnly; Path=/; SameSite=Lax");
      if (req.url.endsWith("/truncated")) {
        res.writeHead(302, { Location: "/", "Content-Length": 99, Connection: "close" });
        return res.end("short");
      }
      return res.writeHead(302, { Location: req.url.endsWith("/rejected") ? "/error" : "/" }).end();
    }
    if (req.url === "/api/info") {
      const expected = `Basic ${Buffer.from("opencode:fixture-session").toString("base64")}`;
      return res.writeHead(req.headers.authorization === expected ? 200 : 401).end();
    }
    assert.equal(req.headers.authorization, undefined);
    res.writeHead(200, { "Content-Type": "text/html" }).end("<p>Workspace</p>");
  });
  app.listen(0, "127.0.0.1");
  await once(app, "listening");
  t.after(() => { app.closeAllConnections(); app.close(); });
  const setup = async peer => {
    const machineUnderTest = await machine(t, { peer });
    const file = join(machineUnderTest.home, "config/config.toml");
    await writeFile(file, (await readFile(file, "utf8")).replace(/^proxy = \[\]$/m, "") + `
[[proxy]]
id = "opencode"
title = "OpenCode"
base_url = "http://127.0.0.1:${app.address().port}"
host = "opencode.orqella.localhost"
`);
    await machineUnderTest.restart();
    return machineUnderTest;
  };
  const hub = await setup(await setup());
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage();
  page.setDefaultTimeout(8000);
  await hub.unlock(page, "/", true);
  await page.waitForFunction(() => window.__orqellaSessionReady);
  for (const node of ["local", "peer"]) {
    const open = code => launch(page, code && "/auth/connect/" + code, "opencode", node);
    const receipt = async code => {
      const [response, launched] = await Promise.all([
        page.waitForResponse(r => new URL(r.url()).pathname === "/auth/connect/" + code && r.status() === 200),
        open(code),
      ]);
      assert.equal(launched, true);
      // The private app client checks the mount on the receipt itself,
      // before accepting any upstream cookie or confirming delivery.
      assert.equal(response.headers()["x-orqella-proxy"], "opencode");
    };
    assert.equal(await open(""), true);
    const frame = page.frames().find(f => f.url().includes(node === "local" ? "opencode.orqella" : "opencode.peer"));
    await frame.evaluate(async () => {
      await navigator.serviceWorker.register("/sw.js");
      await navigator.serviceWorker.ready;
    });
    await frame.goto(new URL("/", frame.url()).href);
    assert.match(await frame.content(), /cached root/);
    await receipt("fixture");
    assert.deepEqual(seen.splice(0), [["/panel", undefined], ["/auth/connect/fixture", undefined], ["/panel", "login=paired"]]);
    assert.equal(await open("rejected"), "handoff_failed");
    assert.equal(await open("truncated"), "handoff_failed");
    assert.equal(await open("missing"), "handoff_failed");
    assert.equal(await open("fragment"), "handoff_failed");
    assert.deepEqual(seen.splice(0).map(([path]) => path), [
      "/auth/connect/rejected", "/auth/connect/truncated", "/auth/connect/missing", "/auth/connect/fragment",
    ]);
    await receipt("rune");
    const active = page.frames().filter(f => f.url() === new URL("/panel", frame.url()).href).at(-1);
    assert.equal(await active.evaluate(async () => (await fetch("/api/info")).status), 200);
    assert.equal(await active.evaluate(() => document.cookie.includes("opencode_session_")), false);
    assert.deepEqual(seen.splice(0), [
      ["/auth/connect/rune", "login=paired"], ["/panel", "login=paired"], ["/api/info", "login=paired"],
    ]);
  }
});
