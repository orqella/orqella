// Integration rehearsal with the release daemon and published-kit fixtures.
// All modifications, including deliberate corruption, stay in machine()'s home.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFile, readdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { pathToFileURL } from "node:url";

const kit = pathToFileURL(join(process.env.ORQELLA_SHELL_KIT, "conformance/fleet.mjs"));
const { buildAgent, daemon, installProducts, machine } = await import(kit);
const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
const rounds = 12;

test("two running dashboards: live upgrades, reconnect, protected restore and last-resort recovery",
  { timeout: 180000 }, async t => {
    // Hold the fixture agent until the switch and reconnect finish. Never
    // run a real agent or accept output from outside this disposable home.
    const hub = await machine(t, { permissions: ["media.record", "storage"], buildAgent: buildAgent + `
      const gate = require("node:path").join(__dirname, "finish");
      const timeout = setTimeout(() => process.exit(1), 30000);
      const timer = setInterval(() => {
        if (!fs.existsSync(gate)) return;
        fs.unlinkSync(gate);
        clearInterval(timer);
        clearTimeout(timeout);
      }, 20);
    ` });
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH,
      args: ["--use-fake-device-for-media-stream", "--use-fake-ui-for-media-stream"] });
    t.after(() => browser.close());
    const official = await browser.newPage(), atlas = await browser.newPage();
    const errors = [];
    for (const page of [official, atlas]) {
      page.setDefaultTimeout(8000);
      page.on("pageerror", error => errors.push(error.name));
    }
    await installProducts(hub, official);
    const list = () => JSON.parse(hub.shell("list"));
    const product = id => list().products.find(p => p.releases[0].product.id === id);
    const key = product("io.orqella.examples.atlas").key;
    const stock = product("io.orqella.shell").key;
    const generation = product("io.orqella.examples.atlas").releases[0].generation;
    const change = action => hub.shell("change", list().revision, JSON.stringify(action));
    change({ action: "confirm", key, generation });
    change({ action: "select", key });
    const backup = (...args) => execFileSync(daemon, ["backup", ...args], {
      cwd: hub.home, stdio: "pipe", timeout: 15000,
      env: { PATH: process.env.PATH, HOME: join(hub.home, "user"), ORQELLA_HOME: hub.home },
    });
    const api = hub.origin + "/api/v1/nodes/local";
    const get = async path => {
      const response = await official.request.get(api + path);
      assert.equal(response.status(), 200);
      return response.json();
    };
    const [{ permission_revision }] = await get("/modules");
    const grant = await official.request.post(api + "/modules/sample/permissions/reviewed", {
      headers: { "X-Orqella": "1" }, data: { permission_revision, permissions: ["media.record", "storage"] },
    });
    assert.equal(grant.status(), 200);
    const permissions = async () => (await get("/modules"))[0].granted_permissions.toSorted();
    assert.deepEqual(await permissions(), ["media.record", "storage"]);
    const headers = { "X-Orqella": "1" };
    async function expectJob(id, status) {
      for (let i = 0; i < 100; i++) {
        const jobs = await get("/build");
        assert.deepEqual(jobs.map(job => job.id), [id]);
        if (jobs[0].status === status) return;
        assert.ok(["queued", "running"].includes(jobs[0].status), jobs[0].status);
        await delay(50);
      }
      assert.fail(`Fixture job did not reach ${status}`);
    }

    // Keep the same two browser profiles and an unsaved edit through upgrades.
    await official.reload();
    await official.locator(`article[data-key="${stock}"]`).getByText("Use on this client").click();
    await official.click("[data-module=sample]");
    const field = official.frameLocator("#moduleFrame").locator("input");
    await official.frameLocator("#moduleFrame").getByText("local:page:sample:1.0.0")
      .evaluate(el => el.after(document.createElement("input")));
    await field.fill("draft");
    await atlas.addInitScript(() => {
      if (window !== top || !navigator.mediaDevices) return;
      const capture = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices);
      window.tracks = [];
      navigator.mediaDevices.getUserMedia = async options => {
        const stream = await capture(options);
        window.tracks.push(...stream.getTracks());
        return stream;
      };
    });
    const card = atlas.frameLocator("article iframe").getByText("local:overview:sample:1.0.0");
    const button = name => atlas.getByRole("button", { name, exact: true });
    const spec = join(hub.home, "atlas/shell.json");
    const original = JSON.parse(await readFile(spec));
    const [major, minor, patch] = original.version.split(".").map(Number);
    const generations = join(hub.home, "data/shell/generations");
    const snapshots = [];
    const cdp = await official.context().newCDPSession(official);
    const samples = [];
    let offline = false;
    await official.route(hub.origin + "/__orqella/session", route => offline ? route.abort() : route.continue());
    const pause = official.getByText(/Module access paused/);
    const focus = () => official.evaluate(() => window.dispatchEvent(new Event("focus")));
    for (let i = 1; i <= rounds; i++) {
      if (i === 1) await hub.unlock(atlas);
      else await atlas.goto(hub.origin);
      await card.waitFor();
      assert.equal(await atlas.evaluate(() => OrqellaShell.generation),
        product("io.orqella.examples.atlas").releases[0].generation);
      snapshots.push(await atlas.locator('script[src$="/atlas.js"]').evaluate(el => el.src));
      assert.deepEqual(await card.evaluate(() => orqella.call("media.record.start")), { ok: true });
      assert.deepEqual(await atlas.evaluate(() => tracks.map(t => t.readyState)), ["live"]);
      const started = await official.request.post(api + "/build/workshop", {
        headers, data: { action: "start", prompt: `Cycle ${i}`, review: true },
      });
      assert.equal(started.status(), 200);
      const { job } = await started.json();
      await expectJob(job.id, "running");
      const version = `${major}.${minor}.${patch + i}`;
      await writeFile(spec, JSON.stringify({ ...original, version }));
      // Change a real asset so every version requires its own snapshot.
      await writeFile(join(hub.home, "atlas/web/version.txt"), version);
      hub.shell("pack", "atlas");
      const archive = `atlas/dist/orqella-shell-${version}.tar.gz`;
      change({ action: "select", key: stock });
      const { digest } = JSON.parse(hub.shell("install", archive));
      hub.shell("install", archive, "--approve", digest);
      change({ action: "select", key });
      await button("Modules").click();
      await atlas.waitForFunction(() => tracks.length === 1 && tracks[0].readyState === "ended");
      offline = true;
      await focus();
      await pause.waitFor();
      offline = false;
      await focus();
      await pause.waitFor({ state: "hidden" });
      assert.equal(await field.inputValue(), "draft");
      assert.equal(await field.evaluate(async () => (await orqella.call("module.info")).id), "sample");
      await expectJob(job.id, "running");
      await writeFile(join(hub.home, "finish"), "");
      await expectJob(job.id, "review");
      assert.equal((await official.request.delete(`${api}/build/${job.id}`, { headers })).status(), 200);
      assert.deepEqual(await get("/build"), []);
      backup("create", `cycle-${i}.zip`);
      const retained = await readdir(generations);
      assert.equal(retained.length, Math.min(i + 1, 4) + 1);
      assert.ok(retained.includes(generation));
      await cdp.send("HeapProfiler.collectGarbage");
      const { usedSize } = await cdp.send("Runtime.getHeapUsage");
      samples.push({ heap: usedSize, ...await cdp.send("Memory.getDOMCounters") });
    }
    assert.equal(new Set(snapshots).size, rounds);
    const codes = await Promise.all(snapshots.map(async url => (await atlas.request.get(url)).status()));
    assert.deepEqual(codes, snapshots.map((_, i) => i < rounds - 8 ? 404 : 200));
    t.diagnostic(`After reconnect, official renderer: ${JSON.stringify(samples)}`);
    assert.ok(samples.at(-1).heap - samples[0].heap < 16 * 1024 * 1024);

    const head = product("io.orqella.examples.atlas").releases[0];
    await atlas.goto("about:blank");
    await official.goto("about:blank");
    for (let i = 1; i <= rounds; i++) {
      await hub.stop();
      backup("restore", `cycle-${i}.zip`, "--yes", "--no-safety-backup");
      await hub.restart();
      await hub.unlock(official);
      await official.locator("[data-view=settings]").first().waitFor({ state: "attached" });
      assert.equal(await official.evaluate(() => OrqellaShell.installation), stock);
      await hub.unlock(atlas);
      await card.waitFor();
      assert.equal(await atlas.evaluate(() => OrqellaShell.generation), head.generation);
      assert.equal(list().default, key);
      assert.equal(product("io.orqella.examples.atlas").known_good, generation);
      assert.deepEqual(await permissions(), ["media.record", "storage"]);
      assert.deepEqual(await get("/build"), []);
      await atlas.goto("about:blank");
      await official.goto("about:blank");
    }
    assert.deepEqual(errors, []);
    // Even cached installed copies (including known-good) must be reverified.
    await hub.stop();
    const revision = list().revision;
    for (const dir of await readdir(generations)) {
      await writeFile(join(generations, dir, "web/index.html"), "<title>Damaged</title>");
    }
    await hub.restart();
    await hub.unlock(atlas);
    await atlas.getByText(/Could not verify the installed files/).waitFor();
    await button("Open known-good once").click();
    await atlas.getByText(/known-good copy could not be verified/).waitFor();
    await hub.unlock(official);
    await official.getByText(/Could not verify the installed files/).waitFor();
    for (const page of [atlas, official]) {
      await page.getByRole("link", { name: "Open official UI once" }).click();
      await page.locator("[data-view=settings]").first().waitFor({ state: "attached" });
      assert.equal(await page.evaluate(() => OrqellaShell.generation), null);
    }
    assert.equal(list().revision, revision);
    assert.deepEqual(await permissions(), ["media.record", "storage"]);
    assert.deepEqual(errors, []);
  });
