import assert from "node:assert/strict";
import { copyFile, mkdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { machine } from "./fleet.mjs";
import { observeWire, verifyWire } from "./traffic.mjs";

async function kitHost(home) {
  const web = join(home, "wire-kit");
  await mkdir(web);
  for (const name of ["kit", "surfaces", "origins", "broker", "recording"]) {
    await copyFile(new URL(`../${name}.js`, import.meta.url), join(web, `${name}.js`));
  }
  await copyFile(new URL("./probe/index.html", import.meta.url), join(web, "index.html"));
  await writeFile(join(web, "entry.js"), `
    import { createSession, shellReady } from "./kit.js";
    import { mount } from "./surfaces.js";
    async function run() {
      const hub = createSession();
      await hub.connect();
      window.views = {};
      for (const node of await hub.nodes()) {
        const [module] = await hub.target(node.id).modules();
        views[node.id] = mount(document.body, { hub, node, module });
        views[node.id].frame.title = node.id;
      }
      return "mounted";
    }
    document.querySelector("output").textContent = await run().catch(error => error.code);
    shellReady();
  `);
  return web;
}

for (const implementation of ["wire", "kit"]) {
  test(`${implementation}: adapter negotiation, isolated worker, denial and disposal`, { timeout: 30000 }, async t => {
    const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
    const peer = await machine(t, { version: "2.0.0" });
    const web = implementation === "wire" ? fileURLToPath(new URL("./probe/", import.meta.url)) : await kitHost(peer.home);
    const hub = await machine(t, { peer, web });
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    t.after(() => browser.close());
    const page = await browser.newPage();
    await observeWire(page);
    page.setDefaultTimeout(6500);
    const requests = [];
    page.on("request", request => requests.push(new URL(request.url()).pathname));
    await page.addInitScript(() => {
      if (window !== top) return;
      window.registered = [];
      window.OrqellaClient = Object.freeze({
        get version() {
          // Also exercise each host's own check if the bridge changes
          // between daemon validation and the host's module entry point.
          return location.search === "?future" || (location.search === "?late" && window.OrqellaShell) ? 2 : 1;
        },
        client: "desktop",
        requireIsolation: true, moduleOriginSuffix: ".modules.orqella.localhost",
        registerFrame({ frame, origin, kind }) {
          registered.push([kind, new URL(frame.src).origin === origin]);
          return () => registered.push(["closed", frame.title]);
        },
      });
    });
    // The daemon stops the parser on an unsupported bridge, so there
    // will be neither a load event nor a product-owned output element.
    await page.goto(`${hub.origin}/?future#orqella_native=fixture`, { waitUntil: "commit" });
    await page.getByRole("alert").filter({ hasText: "Update or restore the client" }).waitFor();
    assert.ok(await page.evaluate(() => !window.OrqellaShell && !location.hash && !document.querySelector("output")));
    await page.goto(`${hub.origin}/?late`);
    await page.locator("output", { hasText: "adapter" }).waitFor();
    assert.equal(requests.some(path => path.startsWith("/api/") || path === "/__orqella/session"), false);
    await hub.unlock(page, "/?isolated");
    await page.locator("output", { hasText: "mounted" }).waitFor();
    const origins = new Set();
    for (const target of ["local", "peer"]) {
      const frame = page.frameLocator(`iframe[title="${target}"]`);
      const result = await frame.locator("p", { hasText: `local:page:sample:${target === "local" ? "1" : "2"}.0.0` })
        .evaluate(async element => {
          const { module, nodes, client, ws_token } = orqella.context;
          const style = getComputedStyle(element);
          const denied = await orqella.call("system.info").then(() => false, () => true);
          return { origin: location.origin, worker: !!navigator.serviceWorker.controller, client, denied,
            target: module.remote_node || "local", nodes: nodes.map(n => n.id), private: !!ws_token ||
              !!module.grant_ids || !!module.instance_id || !!style.getPropertyValue("--private-override"),
            border: style.borderTopStyle, theme: style.getPropertyValue("--bg").trim(),
            wrongHost: (await fetch("/api/v1/info")).status, wrongModule: (await fetch("/m/other/file.css")).status };
        });
      origins.add(result.origin);
      assert.match(result.origin, /^http:\/\/m-[0-9a-f]{16}-[0-9a-f]{24}\.modules\.orqella\.localhost:\d+$/);
      assert.deepEqual(result, { origin: result.origin, worker: true, client: "desktop", denied: true,
        target, nodes: ["local"], private: false, border: "solid", theme: "#1e1e2e", wrongHost: 421, wrongModule: 403 });
      assert.equal(requests.filter(path => path === `/api/v1/nodes/${target}/modules/sample/rpc`).length, 1);
    }
    assert.equal(origins.size, 2);
    assert.deepEqual(await page.evaluate(() => {
      for (const id of ["peer", "peer", "local"]) views[id].dispose();
      return registered;
    }), [["module", true], ["module", true], ["closed", "peer"], ["closed", "local"]]);
    assert.equal(await page.locator("iframe").count(), 0);
    await verifyWire(page);
    if (implementation === "wire") assert.ok(!requests.some(path => path.endsWith("/kit.js")));
  });
}

test("wire 01: private context and RPC on both machines, without stock assets", { timeout: 60000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const peer = await machine(t, { version: "2.0.0" });
  const hub = await machine(t, { peer, web: fileURLToPath(new URL("./probe/", import.meta.url)) });
  const browser = await chromium.launch({ headless: true, executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage();
  page.setDefaultTimeout(5000);
  const paths = [];
  page.on("request", request => paths.push(new URL(request.url()).pathname));
  await page.goto(hub.origin);
  await page.locator("output", { hasText: "locked" }).waitFor();
  assert.equal(paths.some(path => path.startsWith("/api/")), false);
  assert.equal((await page.request.get(`${hub.origin}/api/v1/modules`)).status(), 401);
  await hub.unlock(page);
  await page.waitForFunction(() => document.querySelector("output")?.textContent !== "checking");
  assert.equal(new URL(page.url()).hash.length, 0);
  assert.equal(await page.textContent("output"), "mounted");
  const support = node => page.request.get(`${hub.origin}/api/v1/nodes/${node}/capabilities`, { headers: { "X-Orqella": "1" } });
  assert.equal((await page.request.get(`${hub.origin}/api/v1/nodes/peer/capabilities`)).status(), 403);
  assert.equal((await support("missing")).status(), 404);
  const local = await (await support("local")).json();
  const remote = await (await support("peer")).json();
  assert.equal(remote.state, "known");
  assert.equal(remote.node, "peer");
  assert.deepEqual(remote.support.features.sort(), local.support.features.sort());
  assert.ok(remote.support.features.includes("build.workshop"));
  assert.deepEqual(Object.keys(remote.support).sort(), ["api", "broker", "dashboard_document", "features", "sdk"]);
  const entry = paths.find(path => path.endsWith("/entry.js"));
  assert.match(entry, /^\/assets\/_shell\/[a-f0-9]{64}\/entry\.js$/);
  assert.ok(paths.includes(entry.replace("entry.js", "probe.js")));
  for (const [node, version] of [["peer", "2.0.0"], ["local", "1.0.0"]]) {
    const document = await page.request.get(`${hub.origin}${node === "local" ? "" : "/n/peer"}/m/sample/`,
      { headers: { "If-None-Match": '"unrelated"' } });
    assert.equal(document.status(), 200);
    assert.equal(document.headers()["cache-control"], "no-store");
    for (const surface of ["page", "overview", "settings"]) {
      const name = `${node}-${surface}`;
      const frame = page.frameLocator(`iframe[title="${name}"]`);
      const button = page.locator("button:enabled", { hasText: name });
      await button.waitFor();
      assert.equal(await frame.locator("p").textContent(), "waiting");
      await button.click();
      await frame.locator("p", { hasText: `local:${surface}:sample:${version}` }).waitFor();
      const style = await frame.locator("p").evaluate(element => {
        const css = getComputedStyle(element);
        return [css.getPropertyValue("--bg").trim(), css.borderTopStyle,
          css.getPropertyValue("--private-override").trim()];
      });
      assert.deepEqual(style, ["#1e1e2e", "solid", ""]);
    }
  }
  for (const node of ["local", "peer"]) {
    assert.equal(paths.filter(path => path === `/api/v1/nodes/${node}/modules/sample/rpc`).length, 3);
  }
  const dirs = `${hub.origin}/api/v1/nodes/peer/fs/dirs?path=${encodeURIComponent(peer.folders)}`;
  assert.equal((await page.request.get(dirs)).status(), 403);
  const listing = await page.request.get(dirs, { headers: { "X-Orqella": "1" } });
  assert.equal(listing.status(), 200);
  assert.deepEqual((await listing.json()).entries.map(item => item.name), ["only-2.0.0"]);
  await peer.stop();
  assert.equal((await (await support("peer")).json()).code, "target_unavailable");
  const offline = await page.request.get(`${hub.origin}/api/v1/nodes/peer/modules`);
  assert.equal(offline.ok(), false, "peer unavailable must not return local inventory");
  assert.equal((await page.request.get(`${hub.origin}/api/v1/nodes/local/modules`)).ok(), true);
});
