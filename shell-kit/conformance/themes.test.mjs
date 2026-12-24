import assert from "node:assert/strict";
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { themeAdmin, themeCatalog } from "../admin.js";
import { installProducts, machine } from "./fleet.mjs";

test("themes: no implicit write on old hubs, cancellation, stale or uncertain results", async () => {
  const info = { themes: [{ id: "nocturne", name: "Nocturne", color_scheme: "dark" }],
    config: { theme: "missing" }, theme_revision: "one" };
  const writes = [];
  const admin = themeAdmin({ async request(path, options) {
    writes.push([path, options.body]);
    throw Object.assign(new Error("timeout"), { code: "timeout" });
  } });
  const old = themeCatalog(info);
  assert.equal(old.selected, "nocturne");
  await assert.rejects(admin.generate(old, "Moonlight"), { code: "unsupported" });
  await assert.rejects(admin.select(old, "nocturne"), { code: "unsupported" });
  info.platform = { features: ["config.theme.checked"] };
  const catalog = themeCatalog(info);
  await assert.rejects(admin.select(catalog, "missing"), { code: "field" });
  await assert.rejects(admin.generate(catalog, "☀".repeat(3000)), { code: "field" });
  await assert.rejects(admin.generate(catalog, "New", AbortSignal.abort()), { name: "AbortError" });
  await assert.rejects(admin.generate(catalog, "New"), { code: "unconfirmed" });
  assert.deepEqual(writes, [["/api/v1/config/theme/agent", { prompt: "New", theme_revision: "one" }]]);
  const wrong = themeAdmin({ request: async () => ({ id: "other", kind: "theme", theme: { id: "a" }, status: "running" }) });
  await assert.rejects(wrong.status("original"), { code: "invalid_response" });
});

// Only the test can release a job. This makes the order of selection, tab
// closure and publication deterministic without running a real coding agent.
const agent = `
const fs = require("node:fs");
const base = fs.readFileSync("base.css", "utf8");
if (base.includes("--private-override") || !base.includes("--bg:")) process.exit(1);
const timer = setInterval(() => {
  if (!fs.existsSync("finish")) return;
  clearInterval(timer);
  fs.writeFileSync("theme.css", base + "\\n:root { --fixture-theme: sunset; }");
  fs.writeFileSync("theme.json", JSON.stringify({ name: "Sunset", description: "Warm light", color_scheme: "light" }));
}, 30);
setTimeout(() => process.exit(2), 25000).unref();
`;

test("a draft completed after tab close leaves the hub theme unchanged", async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const hub = await machine(t, { buildAgent: agent });
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const profile = await browser.newContext();
  const tab = await profile.newPage();
  await hub.unlock(tab, "/__orqella/recovery");
  await tab.locator("#install").waitFor({ timeout: 5000 });
  const root = hub.origin + "/api/v1/config/theme";
  const read = async suffix => (await profile.request.get(root + suffix)).json();
  const before = await read("");
  const request = { data: { prompt: "sunset", theme_revision: before.theme_revision }, headers: { "X-Orqella": "1" } };
  const { job } = await (await profile.request.post(root + "/draft", request)).json();
  assert.match(job.id, /^[a-f0-9]{32}$/);
  await tab.close();
  await writeFile(join(hub.home, "data/workshop/jobs", job.id, "finish"), "");
  let saved;
  for (let i = 0; i < 100; i++) {
    saved = await read(`/agent/${job.id}`);
    if (!["queued", "running"].includes(saved.status)) break;
    await delay(50);
  }
  assert.equal(saved.theme.selection, "saved");
  assert.deepEqual(await read(""), before);
  const preview = await read(`/preview/${saved.theme.id}`);
  assert.match(preview.css, /--fixture-theme/);
  assert.doesNotMatch(preview.css, /--private-override/);
  assert.equal((await profile.request.get(root + "/preview/unknown")).status(), 404);
  assert.deepEqual(await read(""), before);
});

test("themes: preserve newer choices, respect draft mode after close, both shells load the approved theme",
  { skip: !process.env.ORQELLA_OFFICIAL_PACKAGE, timeout: 55000 }, async t => {
    const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
    const hub = await machine(t, { buildAgent: agent, indexUrl: "http://127.0.0.1:1/index.json" });
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    t.after(() => browser.close());
    const page = await browser.newPage(), other = await browser.newPage();
    const errors = [];
    for (const client of [page, other]) {
      client.setDefaultTimeout(8000);
      client.on("pageerror", () => errors.push("Dashboard script error"));
    }
    const admin = themeAdmin({ async request(path, { method = "GET", body } = {}) {
      const response = await other.request.fetch(hub.origin + path, { method, data: body, headers: { "X-Orqella": "1" } });
      if (!response.ok()) throw Object.assign(new Error(await response.text()), { status: response.status() });
      return response.json();
    } });
    const finish = async id => {
      assert.match(id, /^[a-f0-9]{32}$/);
      await writeFile(join(hub.home, "data/workshop/jobs", id, "finish"), "");
      const deadline = Date.now() + 8000;
      let result = await admin.status(id);
      while (["queued", "running"].includes(result.status) && Date.now() < deadline) {
        await delay(50);
        result = await admin.status(id);
      }
      assert.equal(result.status, "succeeded", result.error || result.status);
      return result;
    };
    async function generate() {
      await page.fill("#themePrompt", "A sunset palette");
      const start = page.waitForResponse(r => r.url().endsWith(drafts ? "/config/theme/draft" : "/config/theme/agent"));
      await page.click("#generateTheme");
      const result = await (await start).json();
      assert.equal(result.ok, true);
      return result.job.id;
    }
    const anonymous = await page.request.get(hub.origin + "/assets/theme.css");
    assert.equal(anonymous.headers()["cache-control"], "no-store");
    assert.match(anonymous.headers()["content-type"], /^text\/css/);
    assert.doesNotMatch(await anonymous.text(), /--private-override/);
    await installProducts(hub, page);
    await hub.unlock(other, "/__orqella/recovery");
    const atlas = other.locator("article", { hasText: "io.orqella.examples.atlas" }).getByText("Use on this client");
    await atlas.waitFor();
    await page.locator("article", { hasText: "io.orqella.shell" }).getByText("Use on this client").click();
    await page.click("[data-view=settings]");
    assert.equal(await page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue("--private-override").trim()), "present");
    const entry = await page.locator('script[src*="/_shell/"]').first().getAttribute("src");
    const snapshot = new URL(entry, hub.origin).pathname.match(/^\/assets\/_shell\/[0-9a-f]{64}\//)[0];
    for (const name of ["theme.css", "themes/daybreak.css", "module.css"]) {
      assert.equal((await page.request.get(hub.origin + snapshot + name)).status(), 404);
    }
    for (const [name, mime] of [["logo.png", "image/png"], ["module.css", "text/css"], ["themes/catppuccin-latte.css", "text/css"]]) {
      const response = await page.request.get(`${hub.origin}/assets/${name}`);
      assert.equal(response.headers()["cache-control"], "no-cache");
      assert.equal(response.headers()["content-type"].split(";")[0], mime);
      assert.ok((await response.body()).length);
    }
    const first = await admin.catalog();
    const drafts = await page.locator("#previewTheme:enabled").count() > 0;
    assert.equal(first.themes.filter(t => !t.custom).length, 7);
    const pending = await generate();
    const changed = await admin.select(first, "daybreak");
    const restored = await admin.select(changed, first.selected);
    await assert.rejects(admin.generate(first, "stale"), { status: 409 });
    const skipped = await finish(pending);
    assert.equal(skipped.selection, drafts ? "saved" : "superseded");
    await page.locator("#themeAgentStatus", { hasText: drafts ? "Saved to the picker" : "newer selection was kept" }).waitFor();
    await page.locator("#themeSelect:enabled").waitFor();
    assert.equal(await page.inputValue("#themeSelect"), drafts ? skipped.themeId : first.selected);
    assert.equal((await admin.catalog()).revision, restored.revision);
    const second = await generate();
    await page.close();
    const applied = await finish(second);
    assert.equal(applied.selection, drafts ? "saved" : "applied");
    if (drafts) {
      const unchanged = await admin.catalog();
      assert.equal(unchanged.selected, first.selected);
      assert.equal(unchanged.revision, restored.revision);
      await admin.select(unchanged, applied.themeId);
    }
    const catalog = await admin.catalog();
    assert.equal(catalog.selected, applied.themeId);
    assert.equal(catalog.themes.filter(t => t.custom).length, 2);
    assert.ok(catalog.themes.some(t => t.id === skipped.themeId && t.name === "Sunset" && t.color_scheme === "light"));
    assert.ok((await readFile(join(hub.home, "config/config.toml"), "utf8")).includes(applied.themeId));
    await atlas.click();
    await other.getByRole("button", { name: "Software" }).waitFor();
    const token = () => getComputedStyle(document.documentElement).getPropertyValue("--fixture-theme").trim();
    assert.equal(await other.evaluate(token), "sunset");
    const card = other.frameLocator("iframe").locator("p", { hasText: "local:overview:sample" });
    await card.evaluate(el => el.dataset.original = "yes");
    async function checkAtlas(id, marker) {
      await other.evaluate(() => window.dispatchEvent(new Event("focus")));
      const actual = await card.evaluate(async (el, { id, marker }) => {
        const css = getComputedStyle(el);
        const deadline = Date.now() + 4000;
        while (Date.now() < deadline && (window.orqella.context.theme_id !== id ||
            css.getPropertyValue("--fixture-theme").trim() !== marker)) {
          await new Promise(resolve => setTimeout(resolve, 30));
        }
        return [el.dataset.original, window.orqella.context.theme_id, css.getPropertyValue("--fixture-theme").trim(),
          css.getPropertyValue("--private-override")];
      }, { id, marker });
      assert.deepEqual(actual, ["yes", id, marker, ""]);
      assert.equal(await other.evaluate(token), marker);
    }
    const reopened = await browser.newPage();
    reopened.setDefaultTimeout(8000);
    await hub.unlock(reopened, "/__orqella/recovery");
    await reopened.locator("article", { hasText: "io.orqella.shell" }).getByText("Use on this client").click();
    await reopened.click("[data-view=settings]");
    assert.equal(await reopened.inputValue("#themeSelect"), applied.themeId);
    assert.equal(await reopened.evaluate(token), "sunset");
    const css = join(hub.home, "config/themes", applied.themeId + ".css");
    await writeFile(css, (await readFile(css, "utf8")).replace("sunset", "evening"));
    await reopened.fill("#themePrompt", "keep my draft");
    await reopened.click("#reloadTheme");
    await reopened.waitForFunction(() => getComputedStyle(document.documentElement).getPropertyValue("--fixture-theme").trim() === "evening");
    assert.equal(await reopened.inputValue("#themePrompt"), "keep my draft");
    await checkAtlas(applied.themeId, "evening");
    // Create from the edited public base after switching products. A broken
    // selected file must fall back consistently without losing the saved ID.
    const third = await admin.generate(await admin.catalog(), "Another sunset");
    const generated = await finish(third.id);
    assert.equal(generated.selection, "applied");
    const installed = join(hub.home, "config/themes", third.themeId + ".css");
    const generatedCSS = await readFile(installed, "utf8");
    assert.match(generatedCSS, /--fixture-theme: evening/);
    assert.doesNotMatch(generatedCSS, /--private-override/);
    await checkAtlas(third.themeId, "sunset");
    await writeFile(installed, "not a theme");
    await checkAtlas("nocturne", "");
    assert.equal((await admin.catalog()).selected, "nocturne");
    await writeFile(installed, generatedCSS);
    await checkAtlas(third.themeId, "sunset");
    await reopened.click("#reloadTheme");
    await reopened.waitForFunction(id => document.querySelector("#themeSelect:enabled")?.value === id, third.themeId);
    for (const theme of first.themes) {
      await reopened.selectOption("#themeSelect", theme.id);
      if (drafts) {
        await reopened.click("#previewTheme");
        await reopened.click(".theme-preview [value=apply]");
        await reopened.locator(".theme-preview").waitFor({state:"detached"});
      }
      await reopened.locator("#themeSelect:enabled").waitFor();
      const tokens = await reopened.evaluate(() => {
        const style = getComputedStyle(document.documentElement);
        return ["--bg", "--ink", "--panel", "--mint", "--font-sans", "--radius", "--private-override"]
          .map(key => style.getPropertyValue(key).trim());
      });
      assert.ok(tokens.every(Boolean), theme.id);
      assert.equal(tokens.at(-1), "present");
      assert.equal(await reopened.evaluate(() => document.documentElement.style.colorScheme), theme.color_scheme);
      assert.equal((await admin.catalog()).selected, theme.id);
      await checkAtlas(theme.id, "");
    }
    assert.equal(await reopened.inputValue("#themePrompt"), "keep my draft");
    assert.deepEqual(errors, []);
  });
