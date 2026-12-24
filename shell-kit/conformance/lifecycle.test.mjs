import assert from "node:assert/strict";
import { copyFile, mkdir, readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { test } from "node:test";
import { catalogFixture, installProducts, machine } from "./fleet.mjs";

// Run a standalone consumer using only files shipped in the public archive.
async function consumer(t, peer) {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const web = join(peer.home, "consumer");
  await mkdir(web);
  for (const name of ["admin", "kit", "surfaces", "recording", "broker", "origins"]) {
    await copyFile(new URL(`../${name}.js`, import.meta.url), join(web, `${name}.js`));
  }
  await writeFile(join(web, "index.html"), '<!doctype html><script type="module" src="/assets/start.js"></script>');
  await writeFile(join(web, "start.js"), `
    import { createSession } from "./kit.js";
    import { moduleAdmin } from "./admin.js";
    import { createDownload, mount, permissionReview } from "./surfaces.js";
    const hub = createSession();
    await hub.connect();
    window.readArchive = async admin => {
      const chunks = [];
      const file = await hub.stream(admin.exportPath("sample"), {
        limit: 64 * 1024 * 1024, onChunk: bytes => { chunks.push(bytes); },
      });
      const blob = new Blob(chunks);
      if (blob.size !== file.size || file.type !== "application/zip") throw new Error("Incorrect ZIP receipt");
      return new Uint8Array(await blob.arrayBuffer());
    };
    window.local = moduleAdmin(hub, "local");
    window.remote = moduleAdmin(hub, "peer");
    window.reviewAccess = module => permissionReview(hub.target("peer"), module);
    window.find = async (admin, id) => (await admin.inventory()).find(item => item.id === id);
    window.mountPair = async (id, module, count = 2, surface = "page") => {
      const node = (await hub.nodes()).find(n => n.id === id);
      const before = location.href;
      const views = [];
      for (let index = 0; index < count; index++) {
        const isolated = index % 2;
        history.replaceState(null, "", "/?moduleOrigins=" + isolated);
        const parent = document.createElement("section");
        document.body.append(parent);
        views.push(mount(parent, { hub, node, module, surface, handlers: { download: createDownload() }, onEvent(event) {
          if (event.type === "focus") parent.dataset.focused = event.focused;
          else if (event.type === "shortcut") parent.dataset.shortcut = event.action;
          else if (event.type !== "scroll") parent.dataset.phase = event.type;
        } }));
      }
      history.replaceState(null, "", before);
      window.views = views;
    };
  `);
  const hub = await machine(t, { peer, web, permissions: ["storage"] });
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage();
  page.setDefaultTimeout(6000);
  await hub.unlock(page);
  // window.find exists in Chromium even before the fixture finishes
  // connecting. Wait for the last helper installed after both clients.
  await page.waitForFunction(() => typeof window.mountPair === "function");
  return { page, hub };
}

const audit = async (machine, id) => (await readFile(join(machine.home, "data/audit.jsonl"), "utf8"))
  .trim().split("\n").map(line => JSON.parse(line)).filter(entry => entry.detail.module === id);

test("catalog: digest pinning, customized updates, source switch, data retention and destination audit",
  { timeout: 45000 }, async t => {
    const { peer, source, publish, versions, indexUrl } = await catalogFixture(t);
    const { page } = await consumer(t, peer);
    await publish("1.0.0");
    const item = async () => page.evaluate(async () => (await remote.catalog()).modules[0]);
    assert.equal((await item()).latest_version, "1.0.0");
    const install = () => page.evaluate(async () =>
      (await remote.preview({ action: "install", index_id: "widget", index_version: "1.0.0" })).apply());
    const digest = versions[0].distributions[0].tree_sha256;
    versions[0].distributions[0].tree_sha256 = "0".repeat(64);
    await assert.rejects(install(), /digest|checksum|hash/i);
    assert.equal((await item()).installed, false);
    versions[0].distributions[0].tree_sha256 = digest;
    const first = await install();
    assert.equal(first.module.source, `index:widget@${indexUrl}`);
    assert.deepEqual(first.module.granted_permissions, ["storage"]);
    await publish("2.0.0");
    assert.equal((await item()).update_available, true);
    const checkout = join(peer.home, "data/modules/widget");
    const compare = () => page.evaluate(async () => {
      window.proposal = await remote.preview({ action: "update", id: "widget" });
      return { eligible: proposal.bulkEligible, plan: proposal.plan };
    });
    assert.equal((await compare()).eligible, true);
    await writeFile(join(checkout, "index.html"), "custom");
    await assert.rejects(page.evaluate(() => proposal.apply()), /expired|changed/);
    assert.equal(await readFile(join(checkout, "index.html"), "utf8"), "custom");
    const custom = await compare();
    assert.equal(custom.eligible, false);
    assert.equal(custom.plan.action, "customized");
    assert.ok(custom.plan.changed_files.some(file => file.includes("index.html")));
    assert.equal((await page.evaluate(() => proposal.apply())).module.version, "2.0.0");
    await mkdir(join(checkout, "data"), { recursive: true });
    await writeFile(join(checkout, "data/state"), "private");
    const switched = await page.evaluate(async path => {
      const review = await remote.preview({ action: "install", path });
      if (!review.plan.source_changed || review.bulkEligible) throw new Error("Expected individual source review");
      return review.apply();
    }, source);
    assert.deepEqual(switched.module.granted_permissions, []);
    await assert.rejects(readFile(join(checkout, "data/state")), { code: "ENOENT" });
    const retained = await page.evaluate(async () => (await remote.history()).retained.find(r => r.id === "widget"));
    assert.equal(retained.source, first.module.source);
    await page.evaluate(record => remote.deleteData(record), retained);
    assert.equal(await page.evaluate(async () => (await remote.history()).retained.some(r => r.id === "widget")), false);
    assert.equal(await page.evaluate(() => find(local, "widget")), undefined);
    const events = await audit(peer, "widget");
    assert.deepEqual(events.map(e => e.action), ["module.install", "module.update", "module.install", "module.delete_data"]);
    assert.equal(events[0].detail.digest, digest);
    assert.equal(events[1].detail.customized, true);
    assert.equal(events[2].detail.source_changed, true);
  });

const running = `
  require("node:http").createServer((req, res) => res.end("ok"))
    .listen(Number(process.env.ORQELLA_MODULE_PORT), "127.0.0.1", () => console.log("fixture ready", process.pid));
`;

for (const sdk of ["current", "previous"]) {
  test(`protocol 1 ${sdk}: queued calls, live context, same-document changes and fresh channels on every surface`,
    { skip: sdk === "previous" && !process.env.ORQELLA_PREVIOUS_SDK, timeout: 30000 }, async t => {
      const peer = await machine(t);
      const { page } = await consumer(t, peer);
      const errors = [];
      page.on("pageerror", () => errors.push("Dashboard script error"));
      if (sdk === "previous") {
        const source = await readFile(process.env.ORQELLA_PREVIOUS_SDK, "utf8");
        await page.route(/\/m\/sample\/(overview|settings)?\?/, route => route.fulfill({
          contentType: "text/html", body: `<!doctype html><script>${source}</script><p></p>
            <script>window.queued = orqella.call("module.info").then(m => m.id);</script>`,
        }));
      }
      for (const surface of ["page", "overview", "settings"]) {
        await page.evaluate(async surface => {
          const module = await find(local, "sample");
          await mountPair("local", module, 1, surface);
          window.module = module;
        }, surface);
        const section = page.locator("section").last();
        const frame = section.frameLocator("iframe");
        const ready = section.locator("iframe");
        await frame.locator("html[data-orqella-theme]").waitFor({ state: "attached" });
        await page.waitForFunction(() => [...document.querySelectorAll("section")].at(-1).dataset.phase === "ready");
        assert.equal(await ready.evaluate(el => el.sandbox.contains("allow-same-origin")), false);
        const p = frame.locator("p");
        if (sdk === "previous") assert.equal(await p.evaluate(() => window.queued), "sample");
        assert.deepEqual(await p.evaluate(async el => {
          window.events = [];
          orqella.onContext(ctx => events.push(ctx.config.caption));
          orqella.ready(ctx => events.push(ctx.surface));
          el.dataset.original = "1";
          location.hash += "&test=1";
          return [orqella.context.surface, (await orqella.call("module.info")).id];
        }), [surface, "sample"]);
        await page.evaluate(() => {
          const [view] = views;
          view.frame.hidden = true;
          view.frame.dispatchEvent(new Event("load"));
          view.update({ module: { ...window.module, config: { caption: "fresh" } } });
          view.frame.hidden = false;
        });
        await frame.locator("html").evaluate(async () => {
          if ((await orqella.call("module.info")).id !== "sample") throw new Error("Wrong module");
        });
        assert.deepEqual(await p.evaluate(() => events), [surface, "fresh"]);
        await page.evaluate(() => views[0].navigate());
        await frame.locator("html[data-orqella-theme] body p:not([data-original])").waitFor({ state: "attached" });
        assert.equal(await p.evaluate(() => orqella.context.config.caption), "fresh");
        await page.evaluate(() => { views[0].dispose(); views[0].dispose(); });
        assert.equal(await section.locator("iframe").count(), 0);
      }
      // Teardown can happen before a child announces or before its inventory
      // monitor is registered. Only the final target may receive a context.
      await page.evaluate(async () => {
        for (let i = 0; i < 6; i++) {
          await mountPair("local", window.module, 2);
          for (const view of views) {
            view.update({ node: { id: "peer" } });
            view.dispose();
            if (view.frame.isConnected) throw new Error("Old frame survived a target switch");
          }
        }
        await mountPair("local", window.module, 1);
      });
      await page.locator("section[data-phase=ready] iframe").waitFor();
      assert.equal(await page.locator("iframe").count(), 1);
      assert.equal(await page.frameLocator("iframe").locator("p").evaluate(async () =>
        (await orqella.call("module.info")).id), "sample");
      assert.deepEqual(errors, []);
    });
}

test("opaque children: scoped static and dynamic peer pages, cancellation and parent retirement",
  { timeout: 30000 }, async t => {
    const peer = await machine(t, { providers: ["https://peer.example"], version: "2.0.0" });
    const { page, hub } = await consumer(t, peer);
    const path = "/n/peer/m/sample/nested.html";
    assert.equal((await fetch(hub.origin + path)).status, 401);
    await page.evaluate(async () => mountPair("peer", await find(remote, "sample"), 1));
    const sample = page.frameLocator("section > iframe");
    await sample.frameLocator("iframe").getByText("child-2.0.0").waitFor();
    const body = sample.locator("body");
    assert.deepEqual(await body.evaluate(async () => {
      const child = window.guest = document.createElement("iframe");
      document.body.append(child);
      const paths = ["/m/sample/nested.html", "/n/other/m/sample/nested.html",
        "../other/index.html", "https://peer.example/frame.html", "media/token/x.html",
        "ws/x.html", "nested.html?__orqella_ws=invalid"];
      return Promise.all(paths.map(path => orqella.loadFrame(child, path).then(() => true, () => false)));
    }), Array(7).fill(false));
    const stalled = [];
    await page.route("**/nested.html?stall=*", route => { stalled.push(route); });
    for (const action of ["abort", "replace", "dispose"]) {
      const waiting = page.waitForRequest(request => request.url().endsWith(`?stall=${action}`));
      await body.evaluate((_, action) => {
        window.cancel = new AbortController();
        window.outcome = orqella.loadFrame(guest, `nested.html?stall=${action}`, { signal: cancel.signal })
          .then(() => "loaded", error => error.message);
      }, action);
      await waiting;
      if (action === "dispose") {
        await page.evaluate(() => views[0].dispose());
        assert.equal(await page.locator("section iframe").count(), 0);
      } else {
        const result = await body.evaluate(async (_, action) => {
          if (action === "abort") cancel.abort();
          else await orqella.loadFrame(guest, "nested.html?fresh");
          return outcome;
        }, action);
        assert.match(result, /cancelled/i);
        if (action === "abort") assert.equal(await body.evaluate(() => guest.hasAttribute("srcdoc")), false);
        else await sample.frameLocator("iframe:last-of-type").getByText("child-2.0.0").waitFor();
      }
      await stalled.shift().abort().catch(() => {});
    }
  });

test("only recovery crosses the focused module boundary; it requires a current document and confirmation",
  { timeout: 30000 }, async t => {
    const peer = await machine(t);
    const { page, hub } = await consumer(t, peer);
    await page.evaluate(async () => mountPair("peer", await find(remote, "sample")));
    const dialog = page.getByRole("dialog", { name: "Open dashboard recovery?" });
    const path = page.url();
    for (const index of [0, 1]) {
      const section = page.locator("section").nth(index);
      const body = section.frameLocator("iframe").getByText("local:page:sample:1.0.0");
      await body.evaluate(el => {
        const input = document.createElement("input");
        el.after(input);
        input.value = "unsaved";
        window.localKeys = [];
        window.addEventListener("keydown", event => {
          if (["KeyK", "Escape", "Period"].includes(event.code)) {
            localKeys.push(event.code);
            event.preventDefault();
          }
        });
        input.focus();
        parent.postMessage({ type: "orqella:recovery" }, "*");
      });
      // Disposal can close the first channel before it delivers blur. Its
      // empty section is never evidence about the next document's focus.
      await page.waitForFunction(index => {
        const current = document.querySelectorAll("section")[index];
        return current.dataset.focused === "true" && current.querySelector("iframe") === document.activeElement;
      }, index);
      await page.keyboard.press("Control+k");
      await page.keyboard.press("Escape");
      assert.equal(await dialog.count(), 0);
      await page.keyboard.press("Control+Shift+Period");
      await dialog.getByText(/unsaved work/).waitFor();
      assert.equal(await section.getAttribute("data-shortcut"), "recovery");
      assert.equal(page.url(), path);
      await dialog.getByRole("button", { name: "Cancel" }).click();
      await section.frameLocator("iframe").locator("input:focus").waitFor();
      assert.equal(await body.evaluate(() => document.hasFocus() && document.activeElement.value), "unsaved");
      assert.deepEqual(await body.evaluate(() => localKeys), ["KeyK", "Escape"]);
      await page.keyboard.press("Meta+Shift+Period");
      await dialog.waitFor();
      if (index === 0) {
        await page.evaluate(() => views[0].dispose());
        await dialog.waitFor({ state: "detached" });
        assert.equal(page.url(), path);
      } else {
        await dialog.getByRole("button", { name: "Open recovery" }).click();
        await page.waitForURL(hub.origin + "/__orqella/recovery" + new URL(path).search);
        await page.getByRole("heading", { name: "Shells and recovery" }).waitFor();
      }
    }
  });

test("packaged surfaces: a late receipt preserves edits; explicit retry retires only the stalled document",
  { skip: !process.env.ORQELLA_OFFICIAL_PACKAGE, timeout: 45000 }, async t => {
    const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
    const hub = await machine(t);
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    t.after(() => browser.close());
    const official = await browser.newPage(), atlas = await browser.newPage();
    await installProducts(hub, official);
    await hub.unlock(atlas, "/__orqella/recovery");
    const errors = [];
    await Promise.all([official, atlas].map(async (page, index) => {
      page.setDefaultTimeout(7000);
      page.on("pageerror", () => errors.push("Dashboard script error"));
      const match = index ? "**/m/sample/overview?*" : "**/m/sample/?*";
      let loads = 0;
      await page.route(match, async route => {
        if (++loads !== 1) return route.continue();
        // The document loads and receives context, but doesn't acknowledge
        // until the test allows it. No SDK-specific application dependency.
        await route.fulfill({ contentType: "text/html", body: `<input value="unsaved"><script>
          const nonce = new URLSearchParams(location.hash.slice(1)).get("__orqella_frame");
          addEventListener("message", event => {
            if (event.data?.type !== "orqella:init") return;
            const port = event.ports[0];
            port.onmessage = ({data}) => {
              if (data.type !== "orqella:context") return;
              document.body.dataset.received = "1";
              window.acknowledge = () => port.postMessage({type:"orqella:context-ready", nonce});
            };
          });
          parent.postMessage({type:"orqella:frame-ready", documentId:"slow", nonce}, "*");
        </script>` });
      });
      await page.locator("article", { hasText: index ? "io.orqella.examples.atlas" : "io.orqella.shell" })
        .getByText("Use on this client").click();
      if (!index) await page.click("[data-module=sample]");
      const frame = page.frameLocator(index ? "iframe" : "#moduleFrame");
      const input = frame.locator("body[data-received] input");
      await input.waitFor();
      const retry = page.getByRole("button", { name: "Retry", exact: true });
      await retry.waitFor({ timeout: 21000 });
      assert.equal(loads, 1);
      page.once("dialog", dialog => dialog.dismiss());
      await retry.click();
      assert.equal(await input.inputValue(), "unsaved");
      if (index) {
        page.once("dialog", dialog => dialog.accept());
        await retry.click();
        await frame.getByText("local:overview:sample:1.0.0").waitFor();
        assert.equal(loads, 2);
      } else {
        await input.evaluate(() => window.acknowledge());
        await retry.waitFor({ state: "detached" });
        assert.equal(await input.inputValue(), "unsaved");
        assert.equal(loads, 1);
      }
    }));
    assert.deepEqual(errors, []);
  });

test("history restore retires cached views and verifies the session before mounting again",
  { skip: !process.env.ORQELLA_OFFICIAL_PACKAGE, timeout: 45000 }, async t => {
    const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
    const hub = await machine(t);
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    t.after(() => browser.close());
    await installProducts(hub, await browser.newPage());
    for (const atlas of [false, true]) {
      const page = await browser.newPage();
      page.setDefaultTimeout(7500);
      await hub.unlock(page, "/__orqella/recovery?module=sample");
      await page.locator("article", { hasText: atlas ? "io.orqella.examples.atlas" : "io.orqella.shell" })
        .getByText("Use on this client").click();
      const frame = page.frameLocator(atlas ? "article.expanded iframe" : "#moduleFrame");
      const document = frame.getByText("local:page:sample:1.0.0");
      await document.waitFor();
      const id = await document.evaluate(() => location.hash);
      // Chromium automation can disable BFCache. Exercise the persisted
      // event pair deterministically as well as a real navigation below.
      await page.evaluate(() => window.dispatchEvent(new PageTransitionEvent("pagehide", { persisted: true })));
      await document.waitFor({ state: "detached" });
      const check = page.waitForResponse(res => new URL(res.url()).pathname === "/__orqella/session");
      await page.evaluate(() => window.dispatchEvent(new PageTransitionEvent("pageshow", { persisted: true })));
      await check;
      await document.waitFor();
      assert.notEqual(await document.evaluate(() => location.hash), id);
      await page.goto(hub.origin + "/__orqella/recovery");
      await page.locator("#products article").first().waitFor();
      await page.context().clearCookies();
      await page.goBack();
      await page.getByText(/Unlock Orqella|Session locked|Run orqella open/i).first().waitFor();
      assert.equal(await document.count(), 0);
      await page.close();
    }
  });

test("hub verification: retain edits, reject work while paused, verify fresh grants and lock on a new login",
  { skip: !process.env.ORQELLA_OFFICIAL_PACKAGE, timeout: 45000 }, async t => {
    const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
    const hub = await machine(t, { permissions: ["storage"] });
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    t.after(() => browser.close());
    const admin = await browser.newPage();
    await installProducts(hub, admin);
    const session = hub.origin + "/__orqella/session";
    const api = hub.origin + "/api/v1/nodes/local/modules";
    assert.equal((await (await fetch(session)).json()).session_revision, null);
    const pages = [];
    for (const atlas of [false, true]) {
      const profile = await browser.newContext();
      const page = await profile.newPage();
      page.setDefaultTimeout(8000);
      await hub.unlock(page, `/__orqella/recovery?moduleOrigins=${Number(atlas)}`);
      await page.locator("article", { hasText: atlas ? "io.orqella.examples.atlas" : "io.orqella.shell" })
        .getByText("Use on this client").click();
      if (!atlas) await page.click("[data-module=sample]");
      const frame = page.frameLocator(atlas ? "article iframe" : "#moduleFrame");
      const body = frame.getByText(`local:${atlas ? "overview" : "page"}:sample:1.0.0`);
      await body.waitFor();
      const revision = (await (await page.request.get(session)).json()).session_revision;
      assert.match(revision, /^[a-f0-9]{64}$/);
      await body.evaluate(el => {
        const field = document.createElement("input");
        field.value = "draft";
        el.after(field);
        orqella.onContext(ctx => {
          el.dataset.paused = String(!!ctx.paused);
          el.dataset.grant = String(ctx.module.granted_permissions.includes("storage"));
        });
      });
      const held = Promise.withResolvers();
      let writes = 0, offline = false;
      await page.route("**/sample/rpc", route => {
        if (route.request().postDataJSON().method !== "storage.set") return route.continue();
        writes++;
        held.resolve(route);
      });
      await page.route(session, route => offline ? route.abort() : route.continue());
      await body.evaluate(() => {
        window.outcome = orqella.call("storage.set", { value: "do not replay" }).then(() => "saved", e => e.message);
      });
      const route = await held.promise;
      const notice = page.getByText(/Module access paused/);
      const interrupt = async () => {
        offline = true;
        await page.evaluate(() => window.dispatchEvent(new Event("focus")));
        await notice.waitFor();
        await frame.locator('p[data-paused="true"]').waitFor();
      };
      await interrupt();
      assert.match(await body.evaluate(() => window.outcome), /paused/i);
      await route.abort().catch(() => {});
      assert.match(await body.evaluate(() => orqella.call("module.info").then(() => "unexpected", e => e.message)), /paused/i);
      if (atlas) assert.equal(await body.evaluate(async () => (await fetch("/m/sample/child.js")).status), 503);
      pages.push({ atlas, profile, page, revision, body, frame, notice, interrupt, resume() { offline = false; }, writes: () => writes });
    }
    const [{ permission_revision }] = await (await admin.request.get(api)).json();
    assert.equal((await admin.request.post(`${api}/sample/permissions/reviewed`, {
      headers: { "X-Orqella": "1" }, data: { permissions: [], permission_revision },
    })).status(), 200);
    for (const item of pages) item.resume();
    for (const { frame, body, notice, writes } of pages) {
      await notice.waitFor({ state: "hidden" });
      await frame.locator('p[data-paused="false"][data-grant="false"]').waitFor();
      assert.equal(await frame.locator("input").inputValue(), "draft");
      assert.equal(await body.evaluate(async () => (await orqella.call("module.info")).id), "sample");
      assert.match(await body.evaluate(() => orqella.call("storage.get").then(() => "unexpected", e => e.message)), /storage/i);
      assert.equal(writes(), 1);
    }
    for (const { atlas, profile, page, revision, frame, interrupt, resume } of pages) {
      await interrupt();
      await profile.clearCookies();
      const other = await profile.newPage();
      await hub.unlock(other, "/__orqella/recovery");
      await other.locator("#products article").first().waitFor();
      const headers = { "X-Orqella-Session-Revision": revision };
      assert.equal((await page.request.get(api, { headers })).status(), 401);
      assert.equal((await page.request.get(api)).status(), 200);
      resume();
      await page.evaluate(() => window.dispatchEvent(new Event("focus")));
      await page.getByText(atlas ? /Session locked/ : "Session changed", { exact: !atlas }).waitFor();
      assert.equal(await frame.locator("input").count(), 0);
      assert.equal((await other.request.get(api)).status(), 200);
    }
  });

test("peer withdrawal: pause on outage, close on removal or denial, never auto-launch a returning machine",
  { skip: !process.env.ORQELLA_OFFICIAL_PACKAGE, timeout: 50000 }, async t => {
    const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
    const peer = await machine(t, { version: "2.0.0" });
    const hub = await machine(t, { peer });
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    t.after(() => browser.close());
    await installProducts(hub, await browser.newPage());
    const errors = [];
    await Promise.all([false, true].map(async atlas => {
      const page = await browser.newPage();
      page.on("pageerror", () => errors.push("Dashboard script error"));
      page.setDefaultTimeout(12500);
      await hub.unlock(page, "/__orqella/recovery");
      // Navigation can finish before the chooser exchanges the bootstrap proof.
      const choice = page.locator("article", { hasText: atlas ? "io.orqella.examples.atlas" : "io.orqella.shell" })
        .getByText("Use on this client");
      await choice.waitFor();
      const response = await page.request.get(hub.origin + "/api/v1/nodes");
      assert.equal(response.status(), 200);
      const nodes = await response.json();
      const inventory = status => nodes.filter(n => n.local || status !== "removed").map(n =>
        n.local ? n : { ...n, online: !status, access_denied: status === "denied" });
      let status = "";
      let after = false, unexpected = 0;
      await page.route("**/api/v1/nodes", route => route.fulfill({ json: inventory(status) }));
      await page.route("**/api/v1/nodes/peer/module-access?*", route =>
        status ? route.fulfill({ status: 502 }) : route.continue());
      await page.route("**/api/v1/nodes/peer/modules", route =>
        status ? route.fulfill({ status: 502 }) : route.continue());
      page.on("request", req => {
        if (after && /\/m\/sample\/|\/nodes\/peer\/module-access/.test(req.url())) unexpected++;
      });
      await choice.click();
      if (atlas) await page.getByLabel("Machine").selectOption("peer");
      else {
        await page.click("#nodeButton");
        await page.click("[data-node-id=peer]");
        await page.locator("#railNode", { hasText: "Peer" }).waitFor();
        await page.click("[data-module=sample]");
      }
      const frame = page.frameLocator(atlas ? "article iframe" : "#moduleFrame");
      const body = frame.getByText(`local:${atlas ? "overview" : "page"}:sample:2.0.0`);
      await body.waitFor();
      await body.evaluate(el => { el.dataset.draft = "retained"; });
      status = "offline";
      const paused = page.getByText(/Module access paused/);
      await paused.waitFor();
      assert.equal(await body.getAttribute("data-draft"), "retained");
      assert.equal(await body.evaluate(() => orqella.call("module.info").then(() => false, () => true)), true);
      status = "";
      await paused.waitFor({ state: "hidden" });
      assert.equal(await body.getAttribute("data-draft"), "retained");
      assert.equal(await body.evaluate(async () => (await orqella.call("module.info")).version), "2.0.0");
      status = atlas ? "denied" : "removed";
      await page.getByText("Machine access ended", { exact: true }).waitFor();
      await body.waitFor({ state: "detached" });
      await page.getByText(atlas ? /denied access/ : /removed from this hub/).first().waitFor();
      after = true;
      status = "";
      const open = page.getByRole("button", { name: "Open this hub", exact: true });
      if (atlas) {
        await open.click();
        await frame.getByText("local:overview:sample:1.0.0").waitFor();
        assert.equal(await page.getByLabel("Machine").inputValue(), "local");
      } else {
        await page.waitForResponse(r => new URL(r.url()).pathname === "/api/v1/nodes");
        assert.equal(unexpected, 0);
        await open.click();
        await page.locator("#ecosystem").waitFor();
      }
      assert.equal(await body.count(), 0);
      await page.close();
    }));
    assert.deepEqual(errors, []);
  });

test("open peer documents: live grants across shells, same-version replacement, checked reopen and disable",
  { skip: !process.env.ORQELLA_OFFICIAL_PACKAGE, timeout: 45000 }, async t => {
    const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
    const peer = await machine(t, { permissions: ["storage"], providers: ["https://peer.example"] });
    const hub = await machine(t, { peer, permissions: ["storage"] });
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    t.after(() => browser.close());
    const settings = await browser.newPage(), atlas = await browser.newPage(), page = await browser.newPage();
    const errors = [];
    for (const client of [settings, atlas, page]) {
      client.setDefaultTimeout(7500);
      client.on("pageerror", () => errors.push("Dashboard script error"));
    }
    const choose = (client, id) => client.locator("article", { hasText: id }).getByText("Use on this client").click();
    await installProducts(hub, settings);
    await hub.unlock(atlas, "/__orqella/recovery");
    await hub.unlock(page, "/__orqella/recovery");
    for (const official of [settings, page]) {
      await choose(official, "io.orqella.shell");
      await official.click("#nodeButton");
      await official.click("[data-node-id=peer]");
      await official.locator("#railNode", { hasText: "Peer" }).waitFor();
    }
    await settings.click("[data-view=settings]");
    await settings.click("[data-settings-tab=modules]");
    await page.click("[data-module=sample]");
    await choose(atlas, "io.orqella.examples.atlas");
    await atlas.getByLabel("Machine").selectOption("peer");
    const card = atlas.frameLocator("iframe");
    const view = page.frameLocator("#moduleFrame");
    const editor = settings.frameLocator("[data-settings-frame=sample]");
    const surfaces = [view, editor, card];
    const origins = new Set();
    for (const [index, frame] of surfaces.entries()) {
      await frame.getByText(`local:${["page", "settings", "overview"][index]}:sample:1.0.0`).waitFor();
      const origin = await frame.locator("p").evaluate(() => location.origin);
      assert.match(origin, /\.modules\.orqella\.localhost:/);
      origins.add(origin);
      await frame.locator("p").evaluate(el => {
        if (orqella.context.module.remote_node !== "peer") throw new Error("Wrong machine");
        const input = document.createElement("input");
        input.value = "unsaved";
        el.after(input);
        orqella.onContext(context => {
          if (["grant_ids", "instance_id", "resume_id"].some(key => key in context.module)) throw new Error("Private context leaked");
          el.dataset.allowed = String(context.module.granted_permissions.includes("storage"));
          el.dataset.caption = context.config.caption;
        });
      });
    }
    assert.equal(origins.size, 3);
    for (const allow of [false, true]) {
      await settings.click("[data-review=sample]");
      await settings.locator("[data-permission=storage]").setChecked(allow);
      await settings.click("#grantPermissions");
      for (const frame of surfaces) {
        await frame.locator(`p[data-allowed="${allow}"]`).waitFor();
        assert.equal(await frame.locator("input").inputValue(), "unsaved");
        const ok = await frame.locator("p").evaluate(() => orqella.call("storage.get").then(() => true, () => false));
        assert.equal(ok, allow);
      }
    }
    const post = async (endpoint, data) => {
      const result = await settings.request.post(`${hub.origin}/api/v1/nodes/peer/modules/${endpoint}`,
        { headers: { "X-Orqella": "1" }, data });
      assert.equal(result.status(), 200);
      return result.json();
    };
    const inventory = async () => (await (await settings.request.get(`${hub.origin}/api/v1/nodes/peer/modules`)).json())[0];
    const before = await inventory();
    await peer.restart();
    const { config_revision, instance_id, resume_id } = await inventory();
    assert.notEqual(instance_id, before.instance_id);
    assert.match(resume_id, /^[a-f0-9]{64}$/);
    assert.equal(resume_id, before.resume_id);
    const staleRequest = await settings.request.post(`${hub.origin}/api/v1/nodes/peer/modules/sample/rpc`, {
      headers: { "X-Orqella": "1" },
      data: { method: "storage.set", params: { key: "test", value: "old" }, instance_id: before.instance_id,
        grant_ids: before.grant_ids },
    });
    assert.equal(staleRequest.status(), 403);
    await post("sample/config/checked", { config_revision, changes: { caption: "Updated" } });
    for (const frame of surfaces) {
      await frame.locator('p[data-caption="Updated"]').waitFor();
      assert.equal(await frame.locator("input").inputValue(), "unsaved");
      assert.ok(origins.has(await frame.locator("p").evaluate(() => location.origin)));
      assert.equal(await frame.locator("p").evaluate(async () => {
        await orqella.call("storage.get");
        return (await fetch("/m/sample/child.js")).status;
      }), 200);
    }
    const path = join(peer.home, "sample");
    await writeFile(join(path, "index.html"), '<p>Starting</p><script>orqella.ready(() => document.querySelector("p").textContent = "Replacement")</script>');
    const request = { action: "install", path };
    const { plan } = await post("lifecycle", { ...request, preview: true });
    await post("lifecycle", { ...request, confirmation: plan.confirmation });
    const stale = await settings.request.post(`${hub.origin}/api/v1/nodes/peer/modules/sample/rpc`, {
      headers: { "X-Orqella": "1" }, data: { method: "module.info", instance_id },
    });
    assert.equal(stale.status(), 403);
    for (const [client, frame] of [[page, view], [settings, editor], [atlas, card]]) {
      const reopen = client.getByRole("button", { name: "Reopen", exact: true });
      await reopen.waitFor();
      assert.equal(await frame.locator("input").inputValue(), "unsaved");
        assert.match(await frame.locator("p").evaluate(() =>
          orqella.call("storage.get").then(() => "unexpected", e => e.message)), /disconnected/i);
        assert.match(await frame.locator("p").evaluate(() =>
          window.__orqellaModuleBroker.theme().then(() => "unexpected", e => e.message)), /disconnected/i);
      client.once("dialog", async dialog => {
        assert.match(dialog.message(), /unsaved work/i);
        await dialog.dismiss();
      });
      await reopen.click();
      assert.equal(await frame.locator("input").inputValue(), "unsaved");
      client.once("dialog", dialog => dialog.accept());
      await reopen.click();
      await frame.getByText("Replacement").waitFor();
      assert.ok(!origins.has(await frame.locator("p").evaluate(() => location.origin)));
    }
    await post("sample/disable", {});
    for (const client of [page, settings, atlas]) await client.getByText(/disabled or removed/i).waitFor();
    for (const frame of surfaces) assert.equal(await frame.getByText("Replacement").count(), 0);
    assert.deepEqual(errors, []);
  });

test("agent job ownership survives restart and same-source update but never transfers to another installation",
  { timeout: 30000 }, async t => {
    const peer = await machine(t, { permissions: ["agent"], apps: true,
      buildAgent: `console.log(JSON.stringify({session_id: "private-session"}));` });
    const { page, hub } = await consumer(t, peer);
    const install = async (name, folder = name) => {
      const path = join(peer.home, folder);
      await mkdir(path, { recursive: true });
      await writeFile(join(path, "module.toml"), `schema=1
id="${name}"
name="Fixture"
entry="index.html"
version="2.0.0"
permissions=["agent"]
`);
      await writeFile(join(path, "index.html"), "<p>Agent fixture</p>");
      await page.evaluate(async path => (await remote.preview({ action: "install", path })).apply(), path);
    };
    const approve = name => page.evaluate(async id => reviewAccess(await find(remote, id)).save(["agent"]), name);
    const call = (name, method, params) => page.request.post(
      `${hub.origin}/api/v1/nodes/peer/modules/${name}/rpc`, { headers: { "X-Orqella": "1" }, data: { method, params } });
    const hook = (name, params) => call(name, "hooks.run", { name: "conversation.open", params });
    await approve("sample");
    const hooks = (await (await call("sample", "hooks.list", {})).json()).result;
    assert.deepEqual(hooks.map(item => [item.name, item.permission]), [["agent.prompt", "agent"], ["conversation.open", "agent"]]);
    const first = (await (await call("sample", "agent.start", { prompt: "private prompt", root: peer.folders })).json()).result;
    const { id } = first;
    assert.ok(id && !("agent_owner" in first));
    const status = name => call(name, "agent.status", { id });
    const check = async () => {
      const job = (await (await status("sample")).json()).result;
      assert.equal(job.prompt, "private prompt");
      assert.ok(!("agent_owner" in job));
      const result = (await (await hook("sample", { job: id })).json()).result;
      assert.equal(result.open.node, "peer");
      assert.equal(result.open.path, "/?session=private-session");
    };
    for (let attempt = 0; attempt < 100; attempt++) {
      if ((await (await status("sample")).json()).result.finished_at) break;
      await delay(35);
    }
    await check();
    await peer.restart();
    await check();
    await install("sample");
    await check();
    assert.equal((await hook("sample", { job: id, session: "different" })).status(), 403);
    async function denied(name) {
      for (const response of [await status(name), await hook(name, { job: id }),
        await hook(name, { job: id, session: "private-session" })]) {
        assert.equal(response.status(), 403);
        assert.deepEqual(await response.json(), { ok: false, error: "agent job not found" });
      }
      assert.equal((await hook(name, { session: "explicit-link" })).status(), 200);
    }
    await install("another");
    await approve("another");
    await denied("another");
    await check();
    await install("sample", "different-source");
    await approve("sample");
    await denied("sample");
    const second = (await (await call("sample", "hooks.run", { name: "agent.prompt",
      params: { prompt: "second", root: peer.folders, open: true } })).json()).result;
    assert.equal(second.open.node, "peer");
    await page.evaluate(async () => remote.remove(await find(remote, "sample")));
    await install("sample", "different-source");
    await approve("sample");
    assert.equal((await call("sample", "agent.status", { id: second.id })).status(), 403);
    const events = JSON.stringify(await audit(peer, "sample"));
    for (const value of ["private-session", "private prompt", peer.folders, "agent_owner"]) assert.ok(!events.includes(value));
  });

test("peer viewer outcomes distinguish a configured app from a missing viewer without submitting twice",
  { timeout: 30000 }, async t => {
    const peer = await machine(t, { permissions: ["agent"], apps: true,
      buildAgent: `console.log(JSON.stringify({session_id: "fixture-session"}));` });
    const { page, hub } = await consumer(t, peer);
    await page.evaluate(async () => reviewAccess(await find(remote, "sample")).save(["agent"]));
    const config = join(peer.home, "config/config.toml");
    const initial = await readFile(config, "utf8");
    const viewer = async value => {
      await peer.stop();
      const updated = initial.replace(/^\[agent\.viewer\]\r?\n[^[]*/m, `[agent.viewer]\n${value}\n\n`);
      assert.ok(updated !== initial, "Fixture must replace the configured viewer");
      await writeFile(config, updated);
      await peer.restart();
    };
    const run = async (name, params) => {
      const response = await page.request.post(`${hub.origin}/api/v1/nodes/peer/modules/sample/rpc`,
        { headers: { "X-Orqella": "1" }, data: { method: "hooks.run", params: { name, params } } });
      return response.json();
    };
    await viewer('kind = "none"');
    const { result } = await run("agent.prompt", { prompt: "one", root: peer.folders, open: true });
    assert.ok(result.id && !result.open && !result.viewer);
    assert.match(result.open_error, /no conversation viewer/);
    assert.match((await run("conversation.open", { job: result.id })).error, /no conversation viewer/);
    await viewer('kind = "app"\nmount = "demo"\npath = "/view/{session}"');
    const { open } = (await run("conversation.open", { job: result.id })).result;
    assert.equal(open.app.node, "peer");
    assert.equal(open.app.mount, "demo");
    assert.equal(open.app.path, "/view/fixture-session");
    assert.equal(open.app.host, "demo.peer.orqella.localhost");
    assert.equal((await audit(peer, "sample")).filter(e => e.detail.hook === "agent.prompt").length, 1);
  });

test("revoking agent access withholds the result but lets the accepted peer job finish once",
  { timeout: 30000 }, async t => {
    const peer = await machine(t, { permissions: ["agent", "storage"], buildAgent: `
      const fs = require("node:fs");
      fs.appendFileSync("started", "1");
      const timer = setInterval(() => {
        if (!fs.existsSync("release")) return;
        clearInterval(timer);
        fs.appendFileSync("completed", "1");
        console.log(JSON.stringify({session_id:"private-session"}));
      }, 30);
      setTimeout(() => process.exit(1), 15000).unref();
    ` });
    const { page, hub } = await consumer(t, peer);
    const save = agent => page.evaluate(async allowed =>
      reviewAccess(await find(remote, "sample")).save(allowed ? ["agent", "storage"] : ["storage"]), agent);
    const file = name => join(peer.folders, name);
    async function marker(name) {
      for (let i = 0; i < 150; i++) {
        const value = await readFile(file(name), "utf8").catch(() => "");
        if (value) return value;
        await delay(40);
      }
      throw new Error(`Missing fixture marker: ${name}`);
    }
    const initial = (await save(true)).module.grant_ids;
    const rpc = (method, params, grant_ids = initial) => page.request.post(
      `${hub.origin}/api/v1/nodes/peer/modules/sample/rpc`,
      { headers: { "X-Orqella": "1" }, data: { method, params, grant_ids } });
    const pending = rpc("hooks.run", { name: "agent.prompt",
      params: { prompt: "Complete fixture", root: peer.folders, wait_ms: 15000 } });
    assert.equal(await marker("started"), "1");
    await save(false);
    const denied = await pending;
    assert.equal(denied.status(), 403);
    const result = await denied.json();
    assert.match(result.error, /revoked/);
    assert.deepEqual(result, { ok: false, code: "access_revoked", error: result.error });
    assert.ok(!result.error.includes("private-session") && !result.error.includes(peer.folders));
    const events = (await audit(peer, "sample")).filter(e => e.action === "hooks.run");
    assert.equal(events.length, 1);
    const id = events[0].detail.job;
    assert.equal((await rpc("agent.status", { id })).status(), 403);
    await writeFile(file("release"), "go");
    assert.equal(await marker("completed"), "1");
    const fresh = (await save(true)).module.grant_ids;
    assert.notEqual(initial.agent, fresh.agent);
    assert.equal(initial.storage, fresh.storage);
    assert.equal((await rpc("storage.get", {})).status(), 200);
    assert.equal((await rpc("agent.status", { id })).status(), 403);
    let job;
    for (let attempt = 0; attempt < 60; attempt++) {
      job = (await (await rpc("agent.status", { id }, fresh)).json()).result;
      if (job.finished_at) break;
      await delay(40);
    }
    assert.equal(job.id, id);
    assert.equal(job.status, "succeeded");
    assert.equal(await marker("started"), "1");
  });

const streamingSidecar = String.raw`
  let echoes = 0;
  const server = require("node:http").createServer((req, res) => {
    if (req.headers["x-orqella-module-token"] !== process.env.ORQELLA_MODULE_TOKEN)
      return res.writeHead(403).end();
    if (req.url === "/count") return res.end(String(echoes));
    if (req.url === "/complete")
      return res.writeHead(200, { "Content-Type": "text/plain", "Content-Length": "4" }).end("abcd");
    if (req.url === "/file") {
      if (req.headers.range === "bytes=1-2")
        return res.writeHead(206, { "Content-Range": "bytes 1-2/4", "Refresh": "1",
          "X-Fixture-Private": "secret", "Cache-Control": "public" }).end("bc");
      if (req.method === "HEAD") return res.writeHead(200, { "Content-Length": "4" }).end();
      res.writeHead(200, { "Content-Type": "application/octet-stream" });
      return res.write("ab");
    }
    res.end("ok");
  });
  server.on("upgrade", (req, socket) => {
    const key = require("node:crypto").createHash("sha1")
      .update(req.headers["sec-websocket-key"] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest("base64");
    socket.on("error", () => {});
    const offered = req.headers["sec-websocket-protocol"];
    if (offered && offered !== "other, fixture.v1") return socket.end("HTTP/1.1 400 Bad Request\r\n\r\n");
    socket.write("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: " + key +
      (offered ? "\r\nSec-WebSocket-Protocol: fixture.v1" : "") + "\r\n\r\n");
    if (offered) {
      echoes++;
      socket.on("close", () => echoes--);
      socket.on("end", () => socket.end());
      // Only the small, masked, single-frame test payloads below.
      let pending = Buffer.alloc(0);
      socket.on("data", chunk => {
        pending = Buffer.concat([pending, chunk]);
        while (pending.length >= 6) {
          const opcode = pending[0], length = pending[1] & 127;
          if (length > 125 || !(pending[1] & 128)) return socket.destroy();
          if (pending.length < 6 + length) return;
          const payload = pending.subarray(6, 6 + length);
          for (let i = 0; i < length; i++) payload[i] ^= pending[2 + i % 4];
          const frame = Buffer.concat([Buffer.from([opcode, length]), payload]);
          pending = pending.subarray(length + 6);
          if (opcode === 136) return socket.end(frame);
          socket.write(frame);
        }
      });
      return;
    }
    socket.write(Buffer.from([129, 2, 111, 107]));
  });
  server.listen(Number(process.env.ORQELLA_MODULE_PORT), "127.0.0.1");
`;

// Count the actual upstream connections. An iframe disappearing or receiving
// a synthetic close event is not proof that the proxy released the socket.
async function loadCards(t, page, echo, media, rounds) {
  const cdp = await page.context().newCDPSession(page);
  const count = async () => {
    const response = await page.request.get(new URL("count", new URL(media, page.url())).href);
    assert.equal(response.status(), 200);
    return Number(await response.text());
  };
  await page.evaluate(() => {
    const timers = new Set();
    for (const kind of ["Timeout", "Interval"]) {
      const schedule = window["set" + kind].bind(window);
      const cancel = window["clear" + kind].bind(window);
      window["set" + kind] = (fn, ms, ...args) => {
        const id = schedule(() => {
          if (kind === "Timeout") timers.delete(id);
          fn(...args);
        }, ms);
        timers.add(id);
        return id;
      };
      window["clear" + kind] = id => { timers.delete(id); cancel(id); };
    }
    window.activeTimers = () => timers.size;
  });
  const samples = [];
  for (let i = 0; i < rounds; i++) {
    await page.evaluate(async () => {
      document.querySelectorAll("section").forEach(el => el.remove());
      await mountPair("peer", await find(remote, "streamer"), 24, "overview");
    });
    await page.waitForFunction(() => document.querySelectorAll("section[data-phase=ready]").length === 24,
      null, { timeout: 12000 });
    const cards = Array.from({ length: 24 }, (_, i) => page.locator("section").nth(i).frameLocator("iframe"));
    await Promise.all(cards.map(echo));
    assert.ok((await Promise.all(cards.map(card => card.locator("p").evaluate(() => echo.readyState)))).every(s => s === 1));
    assert.equal(await count(), 24);
    await page.evaluate(() => {
      for (const view of views.splice(0)) view.dispose();
      if (document.querySelector("section iframe")) throw new Error("Card still mounted");
      document.querySelectorAll("section").forEach(el => el.remove());
    });
    const deadline = Date.now() + 5000;
    while (await count() && Date.now() < deadline) await delay(50);
    assert.equal(await count(), 0);
    await cdp.send("HeapProfiler.collectGarbage");
    const { usedSize } = await cdp.send("Runtime.getHeapUsage");
    const { jsEventListeners, documents, nodes } = await cdp.send("Memory.getDOMCounters");
    const timers = await page.evaluate(() => activeTimers());
    samples.push({ heap: usedSize, jsEventListeners, documents, nodes, timers });
  }
  if (rounds > 1) {
    t.diagnostic(`24 peer cards and sockets per round, after disposal: ${JSON.stringify(samples)}`);
    assert.ok(samples.at(-1).heap - samples[0].heap < 16 * 1024 * 1024);
    assert.equal(samples.at(-1).timers, 0);
  }
}

for (const node of ["local", "peer"]) {
  test(`live ${node} permissions interrupt affected streams and invalidate old tickets and sockets`,
    { timeout: process.env.ORQELLA_CARD_SOAK ? 180000 : 30000 }, async t => {
      const peer = await machine(t);
      const { page, hub } = await consumer(t, peer);
      const source = join((node === "local" ? hub : peer).home, "streamer");
      await mkdir(source);
      await writeFile(join(source, "index.html"), "<p>Stream</p>");
      await writeFile(join(source, "server.cjs"), streamingSidecar);
      await writeFile(join(source, "module.toml"), `schema=1
id="streamer"
name="Stream"
version="1.0.0"
entry="index.html"
overview="index.html"
permissions=["backend","downloads"]
[backend]
kind="sidecar"
command=${JSON.stringify([process.execPath, "server.cjs"])}
sandbox=false
ready_timeout_ms=4000
`);
      await page.evaluate(async ({ node, source }) => {
        window.admin = node === "local" ? local : remote;
        await (await admin.preview({ action: "install", path: source })).apply();
      }, { node, source });
      const base = `${hub.origin}/api/v1/nodes/${node}/modules/streamer`;
      const post = (action, data) => page.request.post(`${base}/${action}`,
        { headers: { "X-Orqella": "1" }, data });
      const inventory = () => page.evaluate(() => find(admin, "streamer"));
      const diagnostics = [];
      page.on("pageerror", () => diagnostics.push("page error"));
      page.on("console", msg => { if (msg.type() === "error") diagnostics.push("console error"); });
      page.on("response", res => {
        const url = new URL(res.url());
        if (url.hostname.includes(".modules.") || url.pathname.includes("/m/streamer/")) diagnostics.push(["module", res.status()]);
      });
      await page.evaluate(async id => mountPair(id, await find(admin, "streamer")), node);
      await page.waitForFunction(() => document.querySelectorAll("section[data-phase=ready]").length === 2)
        .catch(async error => {
          t.diagnostic(JSON.stringify(diagnostics));
          t.diagnostic(JSON.stringify(await page.locator("section").evaluateAll(items => items.map(item => ({
            phase: item.dataset.phase, origin: new URL(item.firstChild.src).origin,
          })))));
          throw error;
        });
      const documents = [0, 1].map(index => page.locator("section").nth(index).frameLocator("iframe"));
      for (const [index, frame] of documents.entries()) {
        assert.equal(await frame.locator("p").evaluate(element => {
          element.dataset.edit = "unfinished";
          orqella.onContext(ctx => {
            element.dataset.allowed = String(ctx.module.granted_permissions.includes("backend"));
          });
          return !!window.__ORQELLA_MODULE_ORIGIN;
        }), !!index);
      }
      const connectDocuments = async () => {
        for (const frame of documents) {
          const body = frame.locator('p[data-edit=unfinished][data-allowed=true]');
          assert.equal(await body.evaluate(() => new Promise(resolve => {
            const { module, ws_token } = orqella.context;
            if (window.__ORQELLA_MODULE_ORIGIN && ws_token) return resolve("leaked");
            const root = module.remote_node ? "/n/" + module.remote_node : "";
            const client = window.socket = new WebSocket("ws://" + location.host + root + "/m/streamer/ws/live");
            client.onmessage = event => resolve(event.data);
            client.onclose = () => resolve("closed");
          })), "ok");
        }
      };
      let { permission_revision } = await inventory();
      async function save(...permissions) {
        const saved = await post("permissions/reviewed", { permissions, permission_revision, sandbox_acknowledged: true });
        assert.equal(saved.status(), 200);
        const result = await saved.json();
        assert.ok(!result.sidecar_error);
        permission_revision = result.module.permission_revision;
      }
      const tokens = async () => {
        const { ws_token } = await inventory();
        const ticket = await (await post("rpc", { method: "download.prepare", params: { path: "/file" } })).json();
        assert.ok(ticket.result?.url, "download.prepare did not issue a ticket");
        const media = await (await post("rpc", { method: "media.capability" })).json();
        assert.ok(media.result?.prefix, "media.capability did not issue a prefix");
        const root = node === "local" ? "" : `/n/${node}`;
        return { download: ticket.result.url, media: media.result.prefix + "file",
          socket: `${hub.origin.replace("http:", "ws:")}${root}/m/streamer/ws/live?__orqella_ws=${ws_token}` };
      };
      await save("backend", "downloads");
      await connectDocuments();
      const echo = async (frame, index) => {
        const echoed = await frame.locator("p").evaluate((_, index) => new Promise(resolve => {
          const { remote_node } = orqella.context.module;
          const prefix = remote_node ? "/n/" + remote_node : "";
          const socket = window.echo = new WebSocket("ws://" + location.host + prefix + "/m/streamer/ws/echo",
            ["other", "fixture.v1"]);
          socket.binaryType = "arraybuffer";
          const values = [];
          socket.onopen = () => {
            const bytes = new Uint8Array([9, index, 255, 8]);
            socket.send(new Blob([new Uint8Array([index, 0])]));
            socket.send("café " + index);
            socket.send(bytes.subarray(1, 3));
            bytes.fill(0);
          };
          socket.onmessage = event => {
            values.push(typeof event.data === "string" ? event.data : [...new Uint8Array(event.data)]);
            if (values.length === 3) resolve([socket.protocol, ...values]);
          };
          socket.onclose = () => resolve("closed");
        }), index);
        assert.deepEqual(echoed, ["fixture.v1", [index, 0], "café " + index, [index, 255]]);
      };
      await Promise.all(documents.map(echo));
      for (const frame of documents) {
        assert.deepEqual(await frame.locator("p").evaluate(() => new Promise(resolve => {
          echo.onclose = event => resolve([event.code, event.reason]);
          echo.close(4001, "finished");
        })), [4001, "finished"]);
      }
      for (const frame of documents) {
        const [download, metadata] = await Promise.all([
          page.waitForEvent("download"),
          frame.locator("p").evaluate(() => orqella.call("download.prepare", { path: "/complete", filename: "café.txt" })),
        ]);
        assert.deepEqual(metadata, { filename: "café.txt", size: 4, content_type: "text/plain" });
        assert.equal(download.suggestedFilename(), "café.txt");
        assert.equal(await readFile(await download.path(), "utf8"), "abcd");
        await download.delete();
      }
      const old = await tokens();
      const range = path => page.evaluate(async url => {
        const r = await fetch(url, { headers: { Range: "bytes=1-2" } });
        if (r.ok && (r.headers.has("refresh") || r.headers.has("x-fixture-private") ||
            r.headers.get("cache-control") !== "private, no-store")) throw new Error("Unexpected transfer headers");
        return [r.status, r.headers.get("Content-Range"), r.ok ? await r.text() : ""];
      }, path);
      const segment = [206, "bytes 1-2/4", "bc"];
      assert.deepEqual(await range(old.download), segment);
      assert.deepEqual(await range(old.media), segment);
      const handshake = socket => page.evaluate(url => new Promise(resolve => {
        const client = window.socket = new WebSocket(url);
        client.onmessage = e => resolve(e.data);
        client.onclose = () => resolve("closed");
      }), socket);
      assert.equal(await handshake(old.socket), "ok");
      await page.evaluate(async paths => {
        window.ended = {};
        await Promise.all(["download", "media"].map(async key => {
          const reader = (await fetch(paths[key])).body.getReader();
          if ((await reader.read()).value?.length !== 2) throw new Error("No first chunk");
          reader.read().then(() => ended[key] = "unexpected", () => ended[key] = "aborted");
        }));
      }, old);
      await save("backend");
      await page.waitForFunction(() => ended.download);
      assert.deepEqual(await page.evaluate(() => [ended, socket.readyState]), [{ download: "aborted" }, 1]);
      await save("backend", "downloads");
      assert.equal((await range(old.download))[0], 404);
      assert.deepEqual(await range(old.media), segment);
      await save("downloads");
      await page.waitForFunction(() => ended.media && socket.readyState === WebSocket.CLOSED);
      for (const frame of documents) {
        const body = frame.locator("p[data-edit=unfinished][data-allowed=false]");
        assert.equal(await body.evaluate(() => socket.readyState === WebSocket.CLOSED ||
          new Promise(resolve => socket.addEventListener("close", () => resolve(true)))), true);
      }
      assert.equal(await page.evaluate(() => ended.media), "aborted");
      await save("backend", "downloads");
      await connectDocuments();
      assert.equal((await range(old.media))[0], 403);
      assert.equal(await handshake(old.socket), "closed");
      const fresh = await tokens();
      assert.deepEqual(await range(fresh.download), segment);
      assert.deepEqual(await range(fresh.media), segment);
      assert.equal(await handshake(fresh.socket), "ok");
      await page.evaluate(() => admin.setEnabled("streamer", false));
      await page.waitForFunction(() => socket.readyState === WebSocket.CLOSED);
      await page.waitForFunction(() => document.querySelectorAll("section[data-phase=unavailable]").length === 2);
      assert.equal(await page.locator("section iframe").count(), 0);
      await page.evaluate(() => admin.setEnabled("streamer", true));
      if (node === "peer") {
        const beforeRestart = await tokens();
        await peer.stop();
        for (const path of [beforeRestart.media, beforeRestart.download]) {
          const response = await page.request.get(hub.origin + path);
          assert.equal(response.status(), 502);
          assert.ok(!(await response.text()).includes(path.split("/").at(-2)));
        }
        await peer.restart();
        assert.equal((await range(beforeRestart.media))[0], 403);
        assert.equal((await range(beforeRestart.download))[0], 404);
        // The peer can serve inventory before the restarted sidecar listens.
        // Probe only the read-only counter, never retry a capability request.
        const deadline = Date.now() + 4000;
        for (;;) {
          const probe = await (await post("rpc", {
            method: "backend.request", params: { method: "GET", path: "/count" },
          })).json();
          if (probe.result === 0) break;
          assert.ok(Date.now() < deadline, "restarted streamer did not serve its counter");
          await delay(50);
        }
      }
      const reconnected = await tokens();
      assert.deepEqual(await range(reconnected.media), segment);
      assert.deepEqual(await range(reconnected.download), segment);
      if (node === "peer") {
        await loadCards(t, page, echo, reconnected.media, process.env.ORQELLA_CARD_SOAK ? 10 : 1);
      }
    });
}

test("packaged lifecycle: Atlas peer and official catalog, mixed Fleet results, customized code and source review",
  { skip: !process.env.ORQELLA_OFFICIAL_PACKAGE, timeout: 60000 }, async t => {
    const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
    const { peer, publish, source, indexUrl } = await catalogFixture(t, { backend: true });
    await publish("1.0.0", running);
    const hub = await machine(t, { peer, indexUrl });
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    t.after(() => browser.close());
    const page = await browser.newPage(), atlas = await browser.newPage();
    const errors = [];
    for (const client of [page, atlas]) {
      client.setDefaultTimeout(8000);
      client.on("pageerror", () => errors.push("Dashboard script error"));
    }
    const button = name => atlas.getByRole("button", { name, exact: true });
    const manage = atlas.locator("article", { hasText: "Widget" }).getByText("Manage");
    const inventory = async node => (await (await page.request.get(`${hub.origin}/api/v1/nodes/${node}/modules`)).json())
      .find(item => item.id === "widget");
    async function review(selector, approve = true) {
      await page.locator(selector).waitFor();
      if (selector === install && await page.locator("#runningSummary").count()) {
        await page.click(selector);
        const sheet = page.locator("dialog.change-review");
        await sheet.locator("summary").click();
        const text = await sheet.innerText();
        await sheet.locator(approve ? "[value=apply]" : "[value=cancel]").click();
        return text;
      }
      const pending = page.waitForEvent("dialog");
      const click = page.click(selector);
      const dialog = await pending;
      const text = dialog.message();
      await (approve ? dialog.accept() : dialog.dismiss());
      await click;
      return text;
    }
    await installProducts(hub, page);
    await page.locator("article", { hasText: "io.orqella.shell" }).getByText("Use on this client").click();
    await page.click("[data-view=settings]");
    const install = "[data-install-index=widget]";
    const local = await review(install);
    assert.ok(local.includes(indexUrl) && local.includes("(local)") && local.includes("backend"));
    await page.locator("[data-review=widget]").waitFor();
    assert.ok(await page.isDisabled("[data-sidecar-restart=widget]"));
    await hub.unlock(atlas, "/__orqella/recovery");
    await atlas.locator("article", { hasText: "io.orqella.examples.atlas" }).getByText("Use on this client").click();
    await atlas.getByLabel("Machine").selectOption("peer");
    await button("Software").click();
    await button("Catalog").click();
    await button("Review widget").click();
    await atlas.locator("article pre", { hasText: indexUrl }).waitFor();
    await button("Apply change").click();
    await manage.click();
    assert.ok(await button("Restart sidecar").isDisabled());
    await atlas.locator('input[value="backend"]').check();
    atlas.once("dialog", dialog => dialog.accept());
    await button("Save permissions").click();
    await manage.click();
    await button("Show log").click();
    await atlas.getByText(/fixture ready/).waitFor();
    atlas.once("dialog", dialog => dialog.accept());
    await button("Restart sidecar").click();
    await atlas.getByText("Backend: running").waitFor();
    await button("Show log").waitFor();
    await publish("2.0.0", 'console.log("fixture failed"); process.exit(1);');
    await page.click("[data-settings-tab=fleet]");
    const row = ".fleet-table [data-fleet-row-update=widget]";
    await page.locator("#fleetStatus", { hasText: /2 updates/ }).waitFor();
    const both = await review(row);
    assert.match(both, /Apply 2 update/);
    assert.ok(both.includes("(local)") && both.includes("(peer)"));
    await page.locator("#fleetResults", { hasText: /\(peer\).*Installed v2\.0\.0 · backend failed/ }).waitFor();
    assert.match(await page.innerText("#fleetResults"), /\(local\).*Installed v2\.0\.0/);
    assert.deepEqual((await inventory("local")).granted_permissions, ["storage"]);
    assert.deepEqual((await inventory("peer")).granted_permissions, ["storage", "backend"]);
    await page.locator("#fleetStatus", { hasText: /^2 modules · 0 updates/ }).waitFor();
    await publish("3.0.0", running);
    await page.click("#fleetRefresh");
    await page.locator("#fleetStatus", { hasText: /2 updates/ }).waitFor();
    // Local edits after discovery must be excluded at preview time.
    const localFile = join(hub.home, "data/modules/widget/index.html");
    await writeFile(localFile, "custom");
    const only = await review(row);
    assert.match(only, /Apply 1 update/);
    assert.ok(only.includes("(peer)") && !only.includes("(local)"));
    await page.locator("#fleetResults", { hasText: /Installed v3\.0\.0/ }).waitFor();
    assert.match(await page.innerText("#fleetResults"), /Skipped — review individually/);
    assert.equal(await readFile(localFile, "utf8"), "custom");
    await page.click("[data-settings-tab=general]");
    assert.match(await review(install, false), /customized code will be replaced/);
    assert.equal(await readFile(localFile, "utf8"), "custom");
    await review(install);
    await page.locator("[data-review=widget]").waitFor();
    assert.equal((await inventory("local")).version, "3.0.0");
    await button("Software").click();
    await atlas.getByLabel("Git URL or folder on this machine").fill(source);
    await button("Review install").click();
    await atlas.getByText(/Settings and grants reset/).waitFor();
    await button("Apply change").click();
    await manage.waitFor();
    assert.deepEqual((await inventory("peer")).granted_permissions, []);
    assert.equal((await inventory("local")).source, `index:widget@${indexUrl}`);
    const updates = (await audit(peer, "widget")).filter(e => e.action === "module.update");
    assert.equal(updates.length, 2);
    assert.ok(updates[0].detail.sidecar_error && !updates[1].detail.sidecar_error);
    assert.deepEqual(errors, []);
  });

test("packaged operations: enable, logs, checkpoint, export, uninstall and signed ZIP import on the hub only",
  { skip: !process.env.ORQELLA_OFFICIAL_PACKAGE, timeout: 45000 }, async t => {
    const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
    const { peer, publish, indexUrl } = await catalogFixture(t, { backend: true });
    await publish("1.0.0", running);
    const buildAgent = `require("node:fs").writeFileSync("server.cjs", 'console.log("fixture startup error"); process.exit(1)');`;
    const hub = await machine(t, { peer, indexUrl, buildAgent });
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    t.after(() => browser.close());
    const page = await browser.newPage();
    page.setDefaultTimeout(7000);
    const errors = [];
    page.on("pageerror", () => errors.push("Dashboard script error"));
    const inventory = async () => (await (await page.request.get(`${hub.origin}/api/v1/nodes/local/modules`)).json())
      .find(item => item.id === "widget");
    const confirm = () => page.once("dialog", dialog => dialog.accept());
    await installProducts(hub, page);
    await page.locator("article", { hasText: "io.orqella.shell" }).getByText("Use on this client").click();
    await page.click("[data-view=settings]");
    await page.locator("[data-install-index=widget]").waitFor();
    const sheet = await page.locator("#runningSummary").count();
    if (!sheet) confirm();
    await page.click("[data-install-index=widget]");
    if (sheet) await page.click("dialog.change-review [value=apply]");
    await page.click("[data-review=widget]");
    await page.check("[data-permission=backend]");
    await page.click("#grantPermissions");
    await page.locator("[data-sidecar-restart=widget]:enabled").waitFor();
    await page.click("[data-toggle=widget][data-enabled=true]");
    await page.locator("[data-toggle=widget][data-enabled=false]").waitFor();
    assert.ok(await page.isDisabled("[data-sidecar-restart=widget]"));
    await page.click("[data-toggle=widget][data-enabled=false]");
    await page.click("[data-sidecar-restart=widget]:enabled");
    await page.getByText("Sidecar restarted", { exact: true }).waitFor();
    await page.click("[data-sidecar-log=widget]");
    await page.locator("[data-sidecar-log-panel=widget]", { hasText: "fixture ready" }).waitFor();
    const before = await inventory();
    const root = join(hub.home, "data/modules/widget");
    await writeFile(join(root, "index.html"), "<p>customized</p>");
    await writeFile(join(root, "data/private"), "do not export");
    page.once("dialog", dialog => dialog.accept("Local revision"));
    await page.click("[data-git-checkpoint=widget]");
    await page.getByText("Module checkpointed", { exact: true }).waitFor();
    const after = await inventory();
    assert.notEqual(after.git.commit, before.git.commit);
    assert.equal(after.git.dirty, false);
    // Use the disposable agent to cause a real post-commit startup failure.
    // Build must offer the installed module's log and settings, not a reapply.
    await page.click("[data-build-edit]");
    await page.fill("#buildPrompt", "Exercise startup failure");
    await page.check("#buildReview");
    await page.click("#startBuild");
    const action = name => page.getByRole("button", { name, exact: true });
    await action("Review changes").click();
    confirm();
    await action("Apply edit").click();
    await page.locator("#buildResult", { hasText: "Installed, but backend" }).waitFor();
    await action("Show backend log").click();
    await page.locator("#buildExtra pre", { hasText: "fixture startup error" }).waitFor();
    assert.equal(await action("Recover result").count(), 0);
    await action("Module settings").click();
    await page.locator("[data-sidecar-log=widget]").waitFor();
    const downloaded = page.waitForEvent("download");
    await page.click("[data-export][href]");
    const zip = await downloaded;
    const file = join(hub.home, "widget.zip");
    await zip.saveAs(file);
    confirm();
    await page.click("[data-remove=widget]");
    await page.locator("[data-remove=sample]").waitFor();
    assert.equal(await inventory(), undefined);
    await page.click("[data-settings-tab=general]");
    await page.click(".module-import summary");
    await page.setInputFiles("#moduleZip", file);
    page.once("dialog", dialog => dialog.dismiss());
    await page.click("#importModule");
    assert.equal(await inventory(), undefined);
    confirm();
    await page.click("#importModule");
    await page.locator("[data-review=widget]").waitFor();
    const imported = await inventory();
    assert.match(imported.source, /^package:/);
    assert.deepEqual(imported.granted_permissions, []);
    assert.equal(await readFile(join(root, "index.html"), "utf8"), "<p>customized</p>");
    await assert.rejects(readFile(join(root, "data/private")), { code: "ENOENT" });
    await page.click("#nodeButton");
    await page.click("[data-node-id=peer]");
    await page.locator("#railNode", { hasText: "Peer" }).waitFor();
    await page.click("[data-view=settings]");
    await page.click("[data-settings-tab=general]");
    await page.locator("#installButton").waitFor({ state: "attached" });
    assert.equal(await page.locator("#moduleZip").count(), 0);
    assert.equal((await audit(hub, "widget")).filter(e => e.action === "module.import").length, 1);
    assert.deepEqual(errors, []);
  });

test("signed ZIP: local round trip, no grants or runtime data, foreign key and replacement refused",
  { timeout: 30000 }, async t => {
    const peer = await machine(t);
    const { page, hub } = await consumer(t, peer);
    const data = join(hub.home, "data/modules/sample/data");
    await mkdir(data, { recursive: true });
    await writeFile(join(data, "state"), "private");
    await page.evaluate(async () => {
      window.ours = await readArchive(local);
      window.theirs = await readArchive(remote);
    });
    await assert.rejects(page.evaluate(() => remote.importZip(ours)), /hub-only/);
    await assert.rejects(page.evaluate(() => local.importZip(ours)), /already exists/);
    await page.evaluate(async () => local.remove(await find(local, "sample")));
    await assert.rejects(page.evaluate(() => local.importZip(theirs)), /trust|publisher/i);
    assert.equal(await page.evaluate(() => find(local, "sample")), undefined);
    const imported = await page.evaluate(() => local.importZip(ours));
    assert.match(imported.module.source, /^package:[a-f0-9]{64}$/);
    assert.deepEqual(imported.module.granted_permissions, []);
    assert.deepEqual(imported.module.pending_permissions, ["storage"]);
    await assert.rejects(readFile(join(data, "state")), { code: "ENOENT" });
    assert.equal((await audit(hub, "sample")).filter(e => e.action === "module.import").length, 1);
  });

test("operations: peer platform restrictions, grant outcome, real sidecar restart, log and checkpoint",
  { timeout: 45000 }, async t => {
    const otherOS = process.platform === "win32" ? "linux" : "windows";
    const peer = await machine(t);
    const { page, hub } = await consumer(t, peer);
    const source = join(peer.home, "service");
    await mkdir(source);
    const manifest = `schema=1
id="service"
name="Service"
version="1.0.0"
entry="index.html"
permissions=["storage","backend","mcp"]
[backend]
kind="sidecar"
command=${JSON.stringify([process.execPath, "server.cjs"])}
sandbox=false
ready_timeout_ms=3000
`;
    await writeFile(join(source, "index.html"), "<p>Service</p>");
    await writeFile(join(source, "server.cjs"), 'console.log("fixture failed");process.exit(1);');
    await writeFile(join(source, "module.toml"), `${manifest}platforms=["${otherOS}"]\n`);
    const install = () => page.evaluate(async path => (await remote.preview({ action: "install", path })).apply(), source);
    const inventory = () => page.evaluate(() => find(remote, "service"));
    await install();
    const unsupported = await inventory();
    assert.equal(unsupported.backend_supported, false);
    assert.deepEqual(unsupported.backend_platforms, [otherOS]);
    const denied = await page.evaluate(async () => {
      const review = reviewAccess(await find(remote, "service"));
      const blocked = review.rows.filter(row => row.unavailable).map(row => row.name);
      const errors = await Promise.all(blocked.map(name => review.save([name]).catch(e => e.code)));
      await review.save(["storage"]);
      return { blocked, errors, notice: review.backendNotice };
    });
    assert.deepEqual(denied.blocked, ["backend", "mcp"]);
    assert.deepEqual(denied.errors, ["unsupported", "unsupported"]);
    assert.ok(denied.notice.includes(unsupported.backend_platform));
    await assert.rejects(page.evaluate(() => remote.restart("service")), /not supported/);
    for (const permission of ["backend", "mcp"]) {
      const rejected = await page.request.post(`${hub.origin}/api/v1/nodes/peer/modules/service/permissions/reviewed`, {
        headers: { "X-Orqella": "1" },
        data: { permissions: [permission], permission_revision: (await inventory()).permission_revision, sandbox_acknowledged: true },
      });
      assert.equal(rejected.status(), 400);
    }
    await writeFile(join(source, "module.toml"), manifest);
    await install();
    const supported = await inventory();
    assert.equal(supported.backend_supported, true);
    assert.deepEqual(supported.granted_permissions, ["storage"]);
    const saved = await page.evaluate(async () =>
      reviewAccess(await find(remote, "service")).save(["storage", "backend"], { acknowledgeUnsandboxed: true }));
    assert.ok(saved.ok && saved.sidecar_error);
    assert.deepEqual((await inventory()).granted_permissions, ["storage", "backend"]);
    assert.match(await page.evaluate(() => remote.log("service")), /fixture failed/);
    await page.evaluate(() => remote.setEnabled("service", false));
    assert.equal((await inventory()).enabled, false);
    await assert.rejects(page.evaluate(() => remote.restart("service")), /disabled/);
    const enabled = await page.evaluate(() => remote.setEnabled("service", true));
    assert.ok(enabled.ok && enabled.sidecar_error);
    await page.evaluate(() => remote.setEnabled("service", false));
    await writeFile(join(peer.home, "data/modules/service/server.cjs"), running);
    const checkpoint = await page.evaluate(() => remote.checkpoint("service", "Repair fixture"));
    assert.equal(checkpoint.module.git.dirty, false);
    assert.notEqual(checkpoint.module.git.commit, supported.git.commit);
    assert.equal((await page.evaluate(() => remote.setEnabled("service", true))).sidecar_error, null);
    const log = await page.evaluate(() => remote.log("service"));
    assert.match(log, /fixture ready/);
    const restart = await page.evaluate(() => remote.restart("service"));
    assert.equal(restart.sidecar.state, "running");
    assert.notEqual(await page.evaluate(() => remote.log("service")), log);
    await page.evaluate(() => remote.setEnabled("service", false));
    assert.equal(await page.evaluate(() => find(local, "service")), undefined);
    const events = await audit(peer, "service");
    assert.equal(events.filter(e => e.action === "module.sidecar.restart").length, 1);
    assert.equal(events.filter(e => e.action === "module.checkpoint").length, 1);
  });
