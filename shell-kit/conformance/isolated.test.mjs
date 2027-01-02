import assert from "node:assert/strict";
import { test } from "node:test";
import { copyFile, mkdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { machine } from "./fleet.mjs";

// Observe the disposable profile only. Stop the selected partition's worker,
// not all workers: sibling mounts must remain live throughout.
async function monitorWorkers(page) {
  const session = await page.context().newCDPSession(page);
  const versions = new Map(), registrations = new Map(), listeners = new Set();
  for (const [event, field, key, map] of [
    ["workerVersionUpdated", "versions", "versionId", versions],
    ["workerRegistrationUpdated", "registrations", "registrationId", registrations],
  ]) {
    session.on(`ServiceWorker.${event}`, payload => {
      for (const item of payload[field]) map.set(item[key], item);
      for (const notify of listeners) notify();
    });
  }
  await session.send("ServiceWorker.enable");
  function until(read, message) {
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => { listeners.delete(check); reject(new Error(message)); }, 7000);
      function check() {
        const value = read();
        if (!value) return;
        listeners.delete(check);
        clearTimeout(timer);
        resolve(value);
      }
      listeners.add(check);
      check();
    });
  }
  const running = origin => until(() => [...versions.values()].find(item =>
    new URL(item.scriptURL).origin === origin && item.status === "activated" && item.runningStatus === "running"),
  "No running worker for the module");
  return {
    async evict(origin) {
      const { versionId } = await running(origin);
      await session.send("ServiceWorker.stopWorker", { versionId });
      await until(() => versions.get(versionId)?.runningStatus === "stopped", "Worker did not stop");
    },
    running,
    retired: id => until(() => registrations.get(id)?.isDeleted, "Empty module registration was not retired"),
  };
}

test("isolated surfaces: target CSP, duplicate cards, worker and inline nested documents", { timeout: 60000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const peer = await machine(t, { version: "2.0.0", providers: ["https://peer.example"] });
  const web = join(peer.home, "consumer");
  await mkdir(web);
  for (const file of ["kit.js", "surfaces.js", "origins.js", "broker.js", "recording.js", "admin.js"]) {
    await copyFile(new URL(`../${file}`, import.meta.url), join(web, file));
  }
  await writeFile(join(web, "index.html"), '<!doctype html><script type="module" src="/assets/start.js"></script><main></main>');
  await writeFile(join(web, "start.js"), `
    import { createSession } from "./kit.js";
    import { mount } from "./surfaces.js";
    import { themeAdmin } from "./admin.js";
    const nativeFetch = globalThis.fetch.bind(globalThis), NativeSocket = globalThis.WebSocket;
    const hub = createSession({ transport: nativeFetch });
    await hub.connect();
    const themes = themeAdmin(hub);
    let catalog = await themes.catalog();
    const theme = () => ({ ...catalog.themes.find(item => item.id === catalog.selected), stamp: catalog.stamp });
    window.changeTheme = async id => {
      catalog = await themes.select(catalog, id);
      for (const view of views) view.update({ theme: theme() });
    };
    const nodes = await hub.nodes();
    window.views = [];
    window.viewRequests = [];
    globalThis.fetch = () => { throw new Error("Unbound module fetch"); };
    globalThis.WebSocket = class { constructor() { throw new Error("Unbound module socket"); } };
    for (const id of ["local", "peer", "peer"]) {
      const node = nodes.find(n => n.id === id);
      const [module] = await hub.target(id).modules();
      const root = document.createElement("section");
      document.querySelector("main").append(root);
      const slot = views.length;
      const transport = {
        fetch(path, init) {
          viewRequests.push({ slot, path });
          return nativeFetch(path, init);
        },
        socket(path, protocols) {
          const url = new URL(path, location.href);
          url.protocol = "ws:";
          return new NativeSocket(url, protocols);
        },
      };
      views.push(mount(root, { hub, node, module, surface: "overview", theme: theme(),
        transport,
        onEvent(e) {
          if (["loading", "ready", "timeout", "closed", "error", "replaced", "paused", "resumed"].includes(e.type)) root.dataset.phase = e.type;
        } }));
    }
  `);
  const hub = await machine(t, { web, peer, providers: ["https://hub.example"] });
  const browser = await chromium.launch({ headless: true, executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  for (const inline of [false, true]) {
    const page = await browser.newPage();
    const workers = !inline && await monitorWorkers(page);
    let retired;
    if (inline) await page.addInitScript(() => {
      if (location.hostname.includes(".modules.")) delete Navigator.prototype.serviceWorker;
    });
    page.setDefaultTimeout(8000);
    const policies = new Map();
    page.on("response", response => {
      const url = new URL(response.url());
      if (url.pathname === "/module-bootstrap.html") {
        policies.set(url.origin, response.headers()["content-security-policy"]?.split("; ").find(s => s.startsWith("frame-src")));
      }
    });
    const errors = [];
    page.on("pageerror", () => errors.push("Dashboard script error"));
    await hub.unlock(page);
    try {
      await page.waitForFunction(() => document.querySelectorAll("section[data-phase=ready]").length === 3);
      const paths = await page.evaluate(() => viewRequests);
      for (const slot of [0, 1, 2]) assert.ok(paths.some(item => item.slot === slot && item.path.endsWith("/m/sample/overview")));
      assert.equal(policies.size, 3);
      for (const [index, version] of ["1.0.0", "2.0.0", "2.0.0"].entries()) {
        const frame = page.locator("section").nth(index).frameLocator("iframe");
        const body = frame.locator("p", { hasText: `local:overview:sample:${version}` });
        const scope = await body.evaluate(element => ({
          origin: location.origin, inline: window.__ORQELLA_MODULE_INLINE,
          token: !!window.orqella.context.ws_token, nodes: window.orqella.context.nodes.length,
          private: getComputedStyle(element).getPropertyValue("--private-override"),
          border: getComputedStyle(element).borderTopStyle,
        }));
        assert.equal(policies.get(scope.origin), `frame-src 'self' https://${index ? "peer" : "hub"}.example`);
        assert.deepEqual({ ...scope, origin: undefined },
          { origin: undefined, inline, token: false, nodes: 1, private: "", border: "solid" });
        await frame.frameLocator("iframe").locator("b", { hasText: `child-${version}` }).waitFor();
      }
      if (!inline) {
        const card = page.locator("section").nth(1).frameLocator("iframe");
        const child = card.frameLocator("iframe").locator("b");
        const body = card.locator("p");
        const original = await body.evaluate(async el => {
          const worker = navigator.serviceWorker;
          const changed = new Promise(resolve => worker.addEventListener("controllerchange", resolve, { once: true }));
          const original = worker.controller;
          el.dataset.preserved = "yes";
          await worker.register("/module-sw.js?upgrade", { scope: "/", updateViaCache: "none" });
          await changed;
          if (worker.controller === original) throw new Error("Worker did not change");
          return location.origin;
        });
        for (const el of [body, child]) {
          assert.equal(await el.evaluate(async () =>
            (await (await fetch("/m/sample/child.js")).text()).includes("child-2.0.0")), true);
        }
        assert.equal(await body.getAttribute("data-preserved"), "yes");
        await body.evaluate(() => location.reload());
        await card.locator("p:not([data-preserved])", { hasText: "local:overview:sample:2.0.0" }).waitFor();
        assert.equal(await body.evaluate(() => location.origin), original);
        await card.frameLocator("iframe").getByText("child-2.0.0").waitFor();
        await workers.evict(original);
        const read = async element => element.evaluate(async () => {
          const response = await fetch("/m/sample/child.js");
          const text = await response.text();
          return [response.status, response.ok ? text.includes("child-2.0.0") : text];
        });
        assert.deepEqual(await read(child), [200, true]);
        retired = (await workers.running(original)).registrationId;
        await peer.stop();
        const result = await read(body);
        if (result[0] !== 503) assert.deepEqual(result, [502, "remote module request failed"]);
        await page.waitForFunction(() => document.querySelectorAll("section[data-phase=paused]").length === 2);
        assert.equal((await read(body))[0], 503);
        const local = page.locator("section").first().frameLocator("iframe").locator("p");
        assert.deepEqual(await read(local), [200, false]);
        await peer.restart();
        await page.waitForFunction(() => document.querySelectorAll("section[data-phase=resumed]").length === 2);
        assert.deepEqual(await read(child), [200, true]);
        assert.equal(await body.evaluate(() => location.origin), original);
      }
      const next = inline ? "nocturne" : "daybreak";
      const expected = inline ? "#1e1e2e" : "#eff1f5";
      await page.evaluate(id => changeTheme(id), next);
      for (let index = 0; index < 3; index++) {
        const frame = page.locator("section").nth(index).frameLocator("iframe");
        for (const element of [frame.locator("p"), frame.frameLocator("iframe").locator("b")]) {
          const result = await element.evaluate(async (el, expected) => {
            const deadline = Date.now() + 3000;
            const css = getComputedStyle(el);
            while (css.getPropertyValue("--bg").trim() !== expected && Date.now() < deadline) {
              await new Promise(resolve => setTimeout(resolve, 30));
            }
            return [css.getPropertyValue("--bg").trim(), css.getPropertyValue("--private-override")];
          }, expected);
          assert.deepEqual(result, [expected, ""]);
        }
        assert.deepEqual(await frame.locator("p").evaluate(() => [orqella.context.theme_id, orqella.context.theme]),
          [next, inline ? "dark" : "light"]);
      }
      await page.evaluate(() => {
        views[1].dispose();
        views[1].dispose();
        views[2].navigate();
      });
      await page.waitForFunction(() => document.querySelectorAll("section[data-phase=ready]").length === 2);
      assert.equal(await page.locator("iframe").count(), 2);
      await page.locator("section").nth(2).frameLocator("iframe").frameLocator("iframe")
        .getByText("child-2.0.0").waitFor();
      if (retired) await workers.retired(retired);
      assert.deepEqual(errors, []);
    } catch (error) {
      t.diagnostic(JSON.stringify({ inline, errors, policies: [...policies.values()],
        phases: await page.locator("section").evaluateAll(list => list.map(s => s.dataset.phase)) }));
      throw error;
    } finally { await page.close(); }
  }
});
