import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { once } from "node:events";
import { readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { atlasArchive, machine } from "./fleet.mjs";
import { checkTraffic } from "./traffic.mjs";

const binary = process.env.ORQELLA_TEST_DESKTOP;

async function alternate(hub, desktop, base) {
  await desktop.addInitScript(() => {
    window.addEventListener("orqella:shell-ready", () => {
      window.officialReady = window.OrqellaShell?.installation === "official";
    }, { once: true });
  });
  hub.shell("init", "alternate", "--id", "org.example.desktop", "--name", "Alternate");
  const spec = join(hub.home, "alternate/shell.json");
  const data = JSON.parse(await readFile(spec));
  data.product.clients.push("desktop");
  await writeFile(spec, JSON.stringify(data));
  const web = join(hub.home, "alternate/web");
  await writeFile(join(web, "index.html"), `<!DOCTYPE html><meta charset=utf-8>
    <SCRIPT data-early src = './assets/early.js'></SCRIPT><main>Alternate controls</main>`);
  await writeFile(join(web, "early.js"), `
    const bridge = window.OrqellaClient;
    window.early = bridge?.client === "desktop" && bridge.version === 1 && Object.isFrozen(bridge) &&
      OrqellaShell.descriptor.product.id === "org.example.desktop";
    window.dispatchEvent(new Event("orqella:shell-ready"));`);
  hub.shell("pack", "alternate");
  const archive = "alternate/dist/orqella-shell-0.1.0.tar.gz";
  const review = JSON.parse(hub.shell("install", archive));
  hub.shell("install", archive, "--approve", review.digest);
  await desktop.goto(base + "__orqella/recovery");
  await desktop.getByRole("article", { name: /Alternate/ }).getByText("Use once").click();
  await desktop.getByText("Alternate controls").waitFor();
  assert.equal(await desktop.evaluate(() => window.early), true);
  assert.deepEqual(await desktop.evaluate(async () => {
    const adapter = OrqellaClient;
    return [await adapter.settings(), await adapter.fullscreen(true), await adapter.fullscreen(false),
      await adapter.notify(""), await adapter.notify("Test")];
  }), [false, true, true, false, true]);
  await desktop.keyboard.press("Control+Shift+Period");
  await desktop.getByRole("link", { name: "Open official UI once" }).waitFor();
  const atlas = process.env.ORQELLA_ATLAS_PACKAGE || atlasArchive(hub);
  const { digest, manifest } = JSON.parse(hub.shell("install", atlas));
  assert.equal(manifest.product.id, "io.orqella.examples.atlas");
  hub.shell("install", atlas, "--approve", digest,
    ...manifest.connect_report ? ["--reviewed-connect", manifest.connect_report.tree_sha256] : []);
  await desktop.reload();
  await desktop.getByRole("article", { name: /Atlas/ }).getByText("Use on this client").click();
  const sample = desktop.frameLocator("main iframe").getByText("local:overview:sample:1.0.0");
  await sample.waitFor();
  assert.deepEqual(await sample.evaluate(() => [window.orqella.context.client, !!window.OrqellaClient]), ["desktop", false]);
  await desktop.locator("header summary").click();
  await desktop.getByRole("button", { name: "Desktop settings" }).click();
  await desktop.getByText("Desktop settings unavailable.", { exact: true }).waitFor();
  await desktop.getByRole("link", { name: "Shells and recovery" }).click();
  await desktop.getByRole("link", { name: "Open official UI once" }).click();
  await desktop.waitForFunction(() => window.officialReady);
  await desktop.goto(base);
  await sample.waitFor();
  await desktop.getByRole("link", { name: "Official UI" }).click();
  await desktop.waitForFunction(() => window.officialReady);
  assert.equal(JSON.parse(hub.shell("list")).default, "embedded");
}

async function gateway(t, origin) {
  const child = spawn(binary, [new URL(origin).port], { stdio: ["pipe", "pipe", "inherit"] });
  const done = once(child, "exit");
  t.after(async () => {
    child.stdin.end();
    const timer = setTimeout(() => child.kill(), 4000);
    try { assert.equal((await done)[0], 0); } finally { clearTimeout(timer); }
  });
  const lines = createInterface({ input: child.stdout });
  const [base] = await Promise.race([once(lines, "line"), done]);
  lines.close();
  assert.match(base, /^http:\/\/127\.0\.0\.1:\d+\/$/);
  return base;
}

test("Desktop gateway: native session, isolated app sign-in, socket and live device revocation",
  { skip: !binary, timeout: 45000 }, async t => {
    const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
    const seen = [];
    const app = createServer((req, res) => {
      seen.push([req.url, req.headers.cookie]);
      if (req.url === "/pair") {
        return res.writeHead(303, { Location: "/signed-in",
          "Set-Cookie": "login=ok; Path=/; HttpOnly; SameSite=None; Secure; Partitioned" }).end();
      }
      res.writeHead(200, { "Content-Type": "text/html" }).end("<p>App ready</p>");
    });
    const closed = Promise.withResolvers();
    app.on("upgrade", (req, socket) => {
      seen.push([req.url, req.headers.cookie]);
      const key = createHash("sha1").update(req.headers["sec-websocket-key"] +
        "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest("base64");
      socket.on("error", () => {});
      socket.on("close", closed.resolve);
      socket.on("end", () => socket.end());
      socket.resume();
      socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${key}\r\n\r\n`);
      socket.write(Buffer.from([0x81, 2, 111, 107]));
    });
    app.listen(0, "127.0.0.1");
    await once(app, "listening");
    t.after(() => app.close());
    const hub = await machine(t, { apps: app.address().port });
    const base = await gateway(t, hub.origin);
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    t.after(() => browser.close());
    const owner = await browser.newPage();
    const desktop = await browser.newPage();
    await checkTraffic(t, desktop, new URL(base).origin, "desktop",
      ["hub.info", "session.native", "desktop.shim", "desktop.app-origin", "apps.access", "apps.handoff",
        "desktop.fullscreen", "desktop.notify", "desktop.settings", "launch.product"]);
    desktop.setDefaultTimeout(6000);
    await hub.unlock(owner, "/__orqella/recovery");
    await owner.locator("#install").waitFor();
    const pairing = `${hub.origin}/api/v1/pairing`;
    const post = async (client, path, data = {}, headers = {}) => {
      const res = await client.request.post(`${pairing}/${path}`, { data, headers: { "X-Orqella": "1", ...headers } });
      assert.equal(res.status(), 200, path);
      return res.json();
    };
    const source = { machine_id: "reader", name: "Desktop", kind: "desktop", transport: "direct" };
    const { code } = await post(owner, "start");
    const claim = await post(desktop, "claim", { code, source });
    const native = await post(desktop, "native/start", {}, { Authorization: `Bearer ${claim.token}` });
    let leaked = false;
    desktop.on("request", req => {
      if (req.url().includes(native.code) || req.headers().referer?.includes(native.code)) leaked = true;
    });
    try { await desktop.goto(`${base}?module=sample#orqella_native=${native.code}`); }
    catch { throw new Error("Gateway navigation failed"); }
    await desktop.frameLocator("#moduleFrame").getByText("local:page:sample:1.0.0").waitFor();
    assert.equal(await desktop.evaluate(() => window.OrqellaClient?.client), "desktop");
    await alternate(hub, desktop, base);
    const revision = (await (await desktop.request.get(base + "__orqella/session")).json()).session_revision;
    assert.match(revision, /^[a-f0-9]{64}$/);
    const access = desktop.waitForRequest(req => req.url().endsWith("/api/v1/apps/access"));
    const outcome = await desktop.evaluate(async () => {
      const entry = [...document.scripts].find(script => new URL(script.src, location.href).pathname.endsWith("/app.js"));
      const { createSession } = await import(new URL("./js/kit.js", entry.src));
      const { presentApp } = await import(new URL("./js/apps.js", entry.src));
      const hub = window.reader = createSession();
      await hub.connect();
      const info = await hub.describe();
      try {
        await presentApp({ node: "local", host: "demo.orqella.localhost", mount: "demo",
          url: "http://demo.orqella.localhost/", handoff: "/pair", path: "/view" },
        { hub, info, signal: new AbortController().signal,
          show: () => document.body.appendChild(Object.assign(document.createElement("iframe"), { id: "independent" })) });
        return "opened";
      } catch (error) { return error.code || error.name; }
    });
    assert.equal(outcome, "opened");
    assert.ok((await access).headers()["x-orqella-session-revision"] === revision);
    const frame = desktop.frameLocator("#independent").locator("p");
    await frame.waitFor();
    assert.equal(await frame.evaluate(() => window.OrqellaClient === undefined && document.cookie === ""), true);
    let notices = 0;
    desktop.on("request", req => { if (req.url() === base + "__orqella/native/notify") notices++; });
    const notified = desktop.waitForResponse(r => r.url() === base + "__orqella/native/notify" && r.ok());
    await desktop.evaluate(() => {
      const view = document.getElementById("independent");
      // The correct source and origin must both belong to the live lease.
      for (const [source, origin] of [[view.contentWindow, location.origin], [window, new URL(view.src).origin]]) {
        dispatchEvent(new MessageEvent("message", { source, origin, data: { type: "orqella:notify", title: "wrong" } }));
      }
    });
    await frame.evaluate(() => parent.postMessage({ type: "orqella:notify", title: "App ready" }, "*"));
    await notified;
    assert.equal(notices, 1);
    assert.equal(await frame.evaluate(() => new Promise(resolve => {
      const socket = window.live = new WebSocket(`ws://${location.host}/live`);
      socket.onmessage = event => resolve(event.data);
      socket.onclose = () => resolve("closed");
    })), "ok");
    assert.deepEqual(seen.filter(([path]) => path !== "/favicon.ico"),
      [["/pair", undefined], ["/signed-in", "login=ok"], ["/view", "login=ok"], ["/live", "login=ok"]]);
    const { devices } = await (await owner.request.get(pairing)).json();
    const { machine_id, revision: reviewed } = devices.find(d => d.machine_id === source.machine_id);
    await post(owner, "revoke", { machine_id, revision: reviewed });
    await closed.promise;
    assert.equal(await frame.evaluate(async () => (await fetch("/private")).status), 401);
    assert.equal(await desktop.evaluate(async () => (await reader.check()).phase), "locked");
    assert.equal((await owner.request.get(pairing)).status(), 200);
    assert.equal(seen.some(([path]) => path === "/private"), false);
    assert.equal(leaked, false);
  });
