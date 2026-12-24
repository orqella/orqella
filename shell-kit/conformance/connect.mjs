// Exercise the actual public controller, injected adapter and service worker
// with two disposable hubs. Only tailnet discovery and HTTP transport are fake.
import assert from "node:assert/strict";
import { once } from "node:events";
import { readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { join } from "node:path";
import { trafficRecorder } from "./traffic.mjs";

async function gateway(fixture, site) {
  const server = createServer(async (req, res) => {
    const path = new URL(req.url, "http://localhost").pathname;
    const fail = () => res.writeHead(404).end();
    if (path !== "/connect-sw.js" && !/^\/connect\/(?:[a-z-]+\.(?:js|css)|vendor\/pkg\.js)?$/.test(path)) return fail();
    res.setHeader("Content-Type", path.endsWith(".js") ? "text/javascript" :
      path.endsWith(".css") ? "text/css" : "text/html");
    if (path === "/connect/vendor/pkg.js") return res.end("export const createIPN = null;");
    if (path === "/connect/transport.js") return res.end(`
      export class TailnetTransport {
        async request(url, init = {}) {
          const result = await window.fixture(String(url), init.method || "GET", init.headers, Array.from(init.body || []));
          const body = Uint8Array.from(result.body);
          return { status: result.status, ok: result.status >= 200 && result.status < 300,
            headers: new Headers(result.headers), body, json: () => JSON.parse(new TextDecoder().decode(body)) };
        }
      }`);
    try {
      const data = await readFile(join(site, path === "/connect/" ? "connect/index.html" : path));
      res.end(path !== "/connect-sw.js" ? data : `${data}
        self.addEventListener("message", event => {
          if (event.data !== "fixture.lose-binding") return;
          controllers.clear(); bindings.clear(); appClients.clear();
          event.ports[0].postMessage(true);
        });`);
    } catch { fail(); }
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  fixture.after(() => { server.closeAllConnections(); server.close(); });
  return `http://127.0.0.1:${server.address().port}/connect/`;
}

export async function verifyConnect({ machine, fixture, browser, path, manifest, scenario, site, recover }) {
  const checks = ["startup", "tab-binding", "recovery", "reconnect"];
  const report = { suite: 1, product_id: manifest.product.id, version: manifest.version,
    tree_sha256: manifest.tree_sha256, status: "passed", checks };
  const test = (name, fn) => scenario(`connect-shared-origin.${name}`, fn);
  const audits = [];
  let failed = false;
  let first, second;
  await test(checks[0], async () => {
    const url = await gateway(fixture, site);
    const context = await browser.newContext();
    context.setDefaultTimeout(10000);
    async function open(name) {
      const hub = await machine(fixture, { machineId: name, indexUrl: "http://127.0.0.1:1/index.json" });
      const record = await trafficRecorder({ after: fn => audits.push(fn) }, "connect",
        ["hub.info", "launch.product", "session.status"]);
      // Only the first, report-free run needs a prospective manifest. Test
      // final candidates as supplied; never silently repair stale evidence.
      let archive = path;
      if (manifest.connect_report) {
        assert.deepEqual(manifest.connect_report, report);
      } else {
        const provisional = join(hub.home, "provisional.json");
        await writeFile(provisional, JSON.stringify(report));
        hub.shell("pack", path, "--output", "test", "--connect-report", provisional);
        archive = join(hub.home, "test", `orqella-shell-${manifest.version}.tar.gz`);
      }
      const review = JSON.parse(hub.shell("install", archive, "--activate"));
      assert.deepEqual(review.manifest, { ...manifest, connect_report: report });
      hub.shell("install", archive, "--activate", "--approve", review.digest, "--reviewed-connect", report.tree_sha256);
      const registry = JSON.parse(hub.shell("list"));
      const generation = registry.products[0].releases[0].generation;
      const owner = await browser.newPage();
      await hub.unlock(owner, "/__orqella/recovery");
      await owner.locator("#install").waitFor();
      const page = await context.newPage();
      page.on("pageerror", () => { failed = true; });
      await page.addInitScript(name => {
        if (window === top) {
          window.__ORQELLA_TEST_DIAL__ = async () => { throw new Error("Unexpected network access"); };
          window.__ORQELLA_TEST_NETMAP__ = { peers: [{ name }] };
        } else {
          window.addEventListener("orqella:shell-ready", () => { window.__fixtureReady = true; });
        }
      }, name);
      await page.exposeFunction("fixture", async (url, method, headers = {}, bytes) => {
        const target = new URL(url);
        if (target.hostname !== name) {
          failed = true;
          throw new Error("Transport mismatch");
        }
        record(target, method, headers);
        const response = await owner.request.fetch(hub.origin + target.pathname + target.search, {
          method, headers: { ...headers, origin: hub.origin, referer: hub.origin + "/" },
          data: bytes.length ? Buffer.from(bytes) : undefined, maxRedirects: 0,
        });
        return { status: response.status(), headers: response.headers(), body: [...await response.body()] };
      });
      await page.goto(url);
      const frame = page.frameLocator("#shell");
      const ready = async () => {
        await page.waitForFunction(id => {
          const host = document.getElementById("shell")?.contentWindow;
          return host?.__fixtureReady && host.OrqellaShell?.generation === id &&
            host.OrqellaClient?.client === "connect" && host.OrqellaClient.sharedOrigin &&
            Object.isFrozen(host.OrqellaClient) && !!host.OrqellaClient.transportId;
        }, generation);
        return frame.locator("body").evaluate(() => OrqellaClient.transportId);
      };
      return { page, frame, ready, id: await ready(), registry, hub };
    }
    first = await open("studio");
    second = await open("office");
  });
  const identity = ui => ui.frame.locator("body").evaluate(async () =>
    (await (await fetch("/api/v1/shell/products", { headers: { "X-Orqella": "1" } })).json()).hub);
  await test(checks[1], async () => {
    assert.notEqual(first.id, second.id);
    assert.deepEqual(await Promise.all([identity(first), identity(second)]), ["studio", "office"]);
    assert.equal(await first.frame.locator("body").evaluate(async (_, other) => {
      const url = "/api/v1/shell/products?__orqella_transport=" + other;
      const response = await fetch(url, { headers: { "X-Orqella": "1" } });
      try { OrqellaClient.documentUrl(url); } catch { return response.status; }
    }, second.id), 503);
  });
  await test(checks[2], async () => {
    await recover(first.frame);
    if (!await first.frame.locator("#products").count()) {
      await first.frame.locator('a[href*="/__orqella/recovery"]:visible').first().click();
    }
    await first.frame.locator("#status", { hasText: "studio" }).waitFor();
    assert.equal(await identity(second), "office");
    assert.equal(JSON.parse(first.hub.shell("list")).revision, first.registry.revision);
    await first.page.close();
  });
  await test(checks[3], async () => {
    await second.page.evaluate(async () => {
      const channel = new MessageChannel();
      const lost = new Promise(resolve => { channel.port1.onmessage = resolve; });
      navigator.serviceWorker.controller.postMessage("fixture.lose-binding", [channel.port2]);
      await lost;
      channel.port1.close();
      window.dispatchEvent(new Event("focus"));
    });
    const button = second.page.getByRole("button", { name: /^Reconnect( this tab)?$/ });
    await button.waitFor();
    assert.equal(await second.page.locator("#shellSection").isVisible(), false);
    await button.click();
    assert.notEqual(await second.ready(), second.id);
    assert.equal(await identity(second), "office");
    assert.equal(JSON.parse(second.hub.shell("list")).revision, second.registry.revision);
    assert.equal(failed, false);
    for (const audit of audits) audit();
  });
  return report;
}
