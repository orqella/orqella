import assert from "node:assert/strict";
import { test } from "node:test";
import { join } from "node:path";
import { copyFile, mkdir, readFile, writeFile } from "node:fs/promises";
import { buildWorkshop } from "../admin.js";
import { buildAgent, installProducts, machine } from "./fleet.mjs";

test("Build: uncertain writes, cancelled comparisons and unsupported review never start an automatic job", async () => {
  const job = { id: "one", kind: "module", module_id: "demo", status: "review", progress: { review: true } };
  const requests = [];
  const client = buildWorkshop({
    async request(path, { method = "GET", body }) {
      if (method !== "GET") {
        requests.push({ path, body });
        throw Object.assign(new Error("lost"), { code: "timeout" });
      }
      if (path.endsWith("/workshop")) throw Object.assign(new Error("old"), { status: 405 });
      if (path.endsWith("/changes")) return { comparison: {}, digest: "d".repeat(64), manifest: { id: "demo" } };
      return [job];
    },
  }, "peer");
  assert.equal(await client.options(), null);
  const [listed] = await client.list();
  assert.throws(() => { listed.progress.review = false; }, TypeError);
  await assert.rejects(client.start({ prompt: "test", review: true, automaticOnly: true }), { code: "unsupported" });
  await assert.rejects(client.start({ prompt: "test", review: false, repair: listed }), { code: "field" });
  await assert.rejects(client.discard({ ...listed }), { code: "target" });
  const controller = new AbortController();
  const closed = await client.compare(listed, controller.signal);
  controller.abort();
  await assert.rejects(closed.apply(), { name: "AbortError" });
  assert.equal(requests.length, 0);
  const review = await client.compare(listed);
  await assert.rejects(review.apply(), { code: "unconfirmed" });
  await assert.rejects(review.apply(), { code: "stale" });
  assert.deepEqual(requests, [{ path: "/api/v1/nodes/peer/build/workshop",
    body: { action: "apply", id: "one", digest: "d".repeat(64) } }]);
});

test("Build: official peer creation, Atlas review, official edit, repair and protected cleanup",
  { skip: !process.env.ORQELLA_OFFICIAL_PACKAGE, timeout: 60000 }, async t => {
    const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
    const peer = await machine(t, { apps: true, buildAgent });
    const hub = await machine(t, { peer });
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    t.after(() => browser.close());
    const page = await browser.newPage(), atlas = await browser.newPage();
    const errors = [];
    for (const client of [page, atlas]) {
      client.setDefaultTimeout(8500);
      client.on("pageerror", () => errors.push("Dashboard script error"));
    }
    const button = (client, name) => client.getByRole("button", { name, exact: true });
    const jobs = async (node = "peer") =>
      (await page.request.get(`${hub.origin}/api/v1/nodes/${node}/build`)).json();
    await installProducts(hub, page);
    await page.locator("article", { hasText: "io.orqella.shell" }).getByText("Use on this client").click();
    await page.click("#nodeButton");
    await page.click("[data-node-id=peer]");
    await page.locator("#railNode", { hasText: "Peer" }).waitFor();
    await page.click("[data-view=build]");
    const ready = page.locator("#buildResult [role=status]", { hasText: "Ready for review" });
    async function propose(prompt) {
      await page.fill("#buildPrompt", prompt);
      if (!await page.isChecked("#buildReview")) await page.check("#buildReview");
      await page.click("#startBuild");
      await page.locator("#buildResult .build-request", { hasText: prompt }).waitFor({ state: "attached" });
      await ready.waitFor();
    }
    await propose("Create the fixture");
    await button(page, "Open conversation").click();
    await page.frameLocator("#moduleFrame").getByText("local:page:sample:1.0.0").waitFor();
    await page.getByRole("button", { name: /Back to build/ }).click();
    await ready.waitFor();
    await hub.unlock(atlas, "/__orqella/recovery");
    await atlas.locator("article", { hasText: "io.orqella.examples.atlas" }).getByText("Use on this client").click();
    await atlas.getByLabel("Machine").selectOption("peer");
    await button(atlas, "Build review").click();
    await button(atlas, "Review changes").click();
    await atlas.getByText(/Some content was omitted/).waitFor();
    atlas.once("dialog", dialog => dialog.dismiss());
    await button(atlas, "Apply reviewed build").click();
    assert.equal((await jobs())[0].status, "review");
    atlas.once("dialog", dialog => dialog.accept());
    await button(atlas, "Apply reviewed build").click();
    await atlas.locator("article", { hasText: "succeeded" }).waitFor();
    await page.click("#refreshJobs");
    await button(page, "Review permissions").waitFor();
    await button(page, "Edit module").click();
    await propose("Edit the fixture");
    await button(page, "Revise with agent").click();
    assert.ok(await page.isChecked("#buildReview"));
    assert.ok(await page.isDisabled("#buildReview"));
    await propose("Revision on a copy");
    await button(page, "Review changes").click();
    await page.locator("#buildExtra", { hasText: "binary or exceed preview limits" }).waitFor();
    page.once("dialog", dialog => dialog.accept());
    await button(page, "Apply edit").click();
    await button(page, "Edit module").waitFor();
    assert.equal(await readFile(join(peer.home, "data/modules/fixture/index.html"), "utf8"), "<p>new line</p>".repeat(3));
    page.once("dialog", dialog => dialog.accept());
    await button(page, "Clear finished (2)").click();
    await ready.waitFor();
    assert.deepEqual((await jobs()).map(j => [j.status, j.prompt]), [["review", "Edit the fixture"]]);
    assert.deepEqual(await jobs("local"), []);
    assert.deepEqual(errors, []);
  });

test("Build: real peer workshop, omitted file race, recovery, repair, stale edit and scoped cleanup",
  { timeout: 45000 }, async t => {
    const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
    const peer = await machine(t, { apps: true, buildAgent });
    const web = join(peer.home, "consumer");
    await mkdir(web);
    for (const file of ["admin.js", "kit.js"]) await copyFile(new URL(`../${file}`, import.meta.url), join(web, file));
    await writeFile(join(web, "index.html"), '<!doctype html><script type="module" src="/assets/start.js"></script>');
    await writeFile(join(web, "start.js"), `
      import { createSession } from "./kit.js";
      import { buildWorkshop } from "./admin.js";
      const hub = createSession();
      await hub.connect();
      window.local = buildWorkshop(hub, "local");
      window.remote = buildWorkshop(hub, "peer");
    `);
    const hub = await machine(t, { peer, fresh: true, web });
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    t.after(() => browser.close());
    const page = await browser.newPage();
    page.setDefaultTimeout(6000);
    await hub.unlock(page);
    await page.waitForFunction(() => !!window.remote);
    assert.equal(await page.evaluate(async () => (await local.options()).configured), false);
    const options = await page.evaluate(() => remote.options());
    assert.ok(options.available && options.viewer && options.clear_finished);
    const wait = async id => {
      const job = await page.evaluate(async id => {
        for (let attempt = 0; attempt < 60; attempt++) {
          const item = (await remote.list()).find(entry => entry.id === id);
          if (item && !["running", "queued"].includes(item.status)) return window.current = item;
          await new Promise(resolve => setTimeout(resolve, 100));
        }
        throw new Error("Fixture agent did not complete");
      }, id);
      assert.equal(job.status, "review", job.error);
      return job;
    };
    const job = await wait(await page.evaluate(async () => (await remote.start({ prompt: "fixture", review: true })).id));
    assert.equal(job.module_id, "fixture");
    const viewer = await page.evaluate(() => remote.conversation(current));
    assert.equal(viewer.node, "peer");
    assert.equal(viewer.path, "/?session=fixture-session");
    assert.equal(await page.evaluate(async () => local.discard(current).catch(e => e.code)), "target");
    const files = await page.evaluate(async () => {
      window.preview = await remote.compare(current);
      return preview.data.comparison.files;
    });
    assert.ok(files.some(file => file.path === "data.bin" && file.omitted && file.after == null));
    await writeFile(join(job.workspace, "data.bin"), "different");
    assert.equal(await page.evaluate(() => preview.apply().catch(e => e.code)), "conflict");
    assert.equal(await page.evaluate(async () => {
      const [failed] = await remote.list();
      return (await remote.recover(failed)).status;
    }), "review");
    const repaired = await wait(await page.evaluate(async () => {
      const [original] = await remote.list();
      return (await remote.start({ prompt: "revise", review: true, repair: original })).id;
    }));
    assert.notEqual(job.workspace, repaired.workspace);
    assert.equal(await readFile(join(job.workspace, "data.bin"), "utf8"), "different");
    assert.equal(await page.evaluate(async () => (await (await remote.compare(current)).apply()).installed), true);
    const edit = await wait(await page.evaluate(async () =>
      (await remote.start({ moduleId: "fixture", prompt: "edit", review: true })).id));
    assert.ok(edit.base_digest);
    await page.evaluate(async () => { window.preview = await remote.compare(current); });
    const installed = join(peer.home, "data/modules/fixture/index.html");
    await writeFile(installed, "independent edit");
    assert.equal(await page.evaluate(() => preview.apply().catch(e => e.code)), "conflict");
    assert.equal(await readFile(installed, "utf8"), "independent edit");
    assert.equal(await page.evaluate(async () => remote.clearFinished(await remote.list())), 2);
    assert.deepEqual(await page.evaluate(async () => (await remote.list()).map(j => j.id)), [job.id]);
    await page.evaluate(async () => remote.discard((await remote.list())[0]));
    assert.deepEqual(await page.evaluate(() => remote.list()), []);
    assert.deepEqual(await page.evaluate(() => local.list()), []);
  });
