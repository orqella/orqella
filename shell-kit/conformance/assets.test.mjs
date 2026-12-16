import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { machine } from "./fleet.mjs";

test("late imports stay pinned through a live update and expire without serving new bytes", { timeout: 30000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const hub = await machine(t, { web: "preview/web" });
  hub.shell("init", "config/preview", "--id", "org.example.chunks", "--name", "Chunks");
  const web = join(hub.home, "config/preview/web");
  await writeFile(join(web, "index.html"), '<input aria-label="Draft"><script type="module" src="/assets/start.js"></script>');
  await writeFile(join(web, "start.js"), `
    window.readChunk = async () => (await import("./lazy.js")).value;
    window.dispatchEvent(new Event("orqella:shell-ready"));`);
  const change = n => writeFile(join(web, "lazy.js"), `export const value = ${n};`);
  await change(0);
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const profile = await browser.newContext();
  profile.setDefaultTimeout(5000);
  const old = await profile.newPage();
  await hub.unlock(old);
  await old.getByLabel("Draft").fill("unsaved");
  const chunk = page => page.locator('script[src$="/start.js"]').evaluate(s => new URL("./lazy.js", s.src).href);
  const original = await chunk(old);
  const current = await profile.newPage();
  for (let i = 1; i <= 8; i++) {
    await change(i);
    await current.goto(hub.origin);
    assert.notEqual(await chunk(current), original);
    await current.waitForFunction(() => !!window.readChunk);
    assert.equal(await current.evaluate(() => window.readChunk()), i);
    if (i === 1) assert.equal(await old.evaluate(() => window.readChunk()), 0);
  }
  // A cached import can still run in its original document. A cache miss
  // must ask for a reload rather than silently mixing generations.
  assert.equal(await old.evaluate(() => window.readChunk()), 0);
  assert.equal(await old.getByLabel("Draft").inputValue(), "unsaved");
  const expired = await profile.request.get(original);
  assert.equal(expired.status(), 404);
  assert.equal(expired.headers()["cache-control"], "no-store");
  assert.match(await expired.text(), /Reload the dashboard/);
  await old.reload();
  await old.waitForFunction(() => !!window.readChunk);
  assert.equal(await old.evaluate(() => window.readChunk()), 8);
  assert.equal(await chunk(old), await chunk(current));
});

test("one entry: pinned imports, styles, font, worker and inert secondary documents", { timeout: 60000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const hub = await machine(t);
  const root = "demo 雪";
  hub.shell("init", root, "--id", "org.example.assets", "--name", "Asset demo");
  const web = join(hub.home, root, "web");
  const put = (name, bytes) => writeFile(join(web, name), bytes);
  await mkdir(join(web, "ui/nested"), { recursive: true });
  // Use a local font in the disposable fixture; never redistribute it.
  const font = [process.env.ORQELLA_TEST_FONT, "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/TTF/DejaVuSans.ttf", "/usr/share/fonts/ttf-ia-writer/iAWriterMonoS-Regular.ttf",
    "/System/Library/Fonts/Supplemental/Arial.ttf", "C:/Windows/Fonts/arial.ttf"].find(f => f && existsSync(f));
  if (font) await put("ui/face one.ttf", await readFile(font));
  await put("index.html", `<!doctype html><meta charset=utf-8>
    <LINK rel=stylesheet href='assets/ui/first style.css'>
    <SCRIPT defer type=module src = './assets/ui/start%20+%E9%9B%AA.mjs?v=1#demo'></SCRIPT>
    <img src="/assets/ui/icon.svg"><output>starting</output>`);
  await put("ui/start +雪.mjs", `
    const { label } = await import("./nested/label.js");
    const worker = new Worker(new URL("./worker.js", import.meta.url), {type:"module"});
    worker.onmessage = ({ data }) => {
      document.querySelector("output").textContent = label + data;
      worker.terminate();
      window.dispatchEvent(new Event("orqella:shell-ready"));
    };`);
  await put("ui/nested/label.js", `export { label } from "../strings.js";`);
  await put("ui/strings.js", `export const label = "nested ";`);
  await put("ui/worker.js", `import { word } from "./nested/word.js"; postMessage(word);`);
  await put("ui/nested/word.js", `export const word = (await (await fetch("./locale.json")).json()).word;`);
  await put("ui/locale.json", `{"word":"worker"}`);
  await put("ui/first style.css", `@import "./nested/theme.css";`);
  await put("ui/nested/theme.css", `
    ${font ? `@font-face { font-family: Probe; src: url("../face%20one.ttf"); }` : ""}
    output { font: 16px Probe; color: rgb(15, 40, 63); background: url(../icon.svg); }`);
  const script = `<script>document.documentElement.setAttribute('data-ran','yes')</script>`;
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="23" height="17">${script}<rect width="23" height="17"/></svg>`;
  const secondary = {
    "nested/index.html": `<!doctype html>${script}`,
    "nested/extra.xhtml": `<html xmlns="http://www.w3.org/1999/xhtml">${script}</html>`,
    "icon.svg": svg, "nested/icon.xml": svg,
  };
  for (const [name, contents] of Object.entries(secondary)) await put(`ui/${name}`, contents);
  hub.shell("pack", root);
  const archive = join(root, "dist/orqella-shell-0.1.0.tar.gz");
  const preview = JSON.parse(hub.shell("install", archive, "--activate"));
  hub.shell("install", archive, "--activate", "--approve", preview.digest);
  const browser = await chromium.launch({ headless: true, executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage();
  page.setDefaultTimeout(10000);
  const urls = [];
  page.on("request", request => urls.push(new URL(request.url()).pathname));
  await hub.unlock(page);
  await page.getByText("nested worker").waitFor();
  const result = await page.evaluate(async () => {
    await document.fonts.ready;
    await document.images[0].decode();
    return {
      script: document.querySelector("script[type=module]").src,
      color: getComputedStyle(document.querySelector("output")).color,
      width: document.images[0].naturalWidth,
      font: [...document.fonts][0]?.status,
    };
  });
  assert.match(result.script, /\/assets\/_shell\/[a-f0-9]{64}\/ui\/start%20\+%E9%9B%AA.mjs\?v=1#demo$/);
  assert.equal(result.color, "rgb(15, 40, 63)");
  assert.equal(result.width, 23);
  if (font) assert.equal(result.font, "loaded");
  const base = new URL("./", result.script);
  const conditional = { headers: { "If-None-Match": '"unrelated"', "If-Modified-Since": "Thu, 01 Jan 2099 00:00:00 GMT" } };
  for (const [url, cache] of [
    [new URL("locale.json", base), "private, max-age=31536000, immutable"],
    [new URL("/assets/themes/current.css", base), "no-store"],
    [new URL("/assets/module.css", base), "no-cache"],
    [new URL("/__orqella/session", base), "no-store"],
  ]) {
    const response = await fetch(url, conditional);
    assert.equal(response.status, 200);
    assert.equal(response.headers.get("cache-control"), cache);
    assert.ok((await response.arrayBuffer()).byteLength);
  }
  for (const path of urls.filter(p => p.startsWith("/assets/"))) assert.ok(path.startsWith(base.pathname), path);
  for (const [name, contents] of Object.entries(secondary)) {
    const url = new URL(name, base).href;
    assert.equal(await page.evaluate(async url => (await fetch(url)).text(), url), contents);
  }
  for (const name of Object.keys(secondary)) {
    await page.goto(new URL(name, base).href);
    assert.equal(await page.evaluate(() => document.documentElement.hasAttribute("data-ran")), false);
  }
  assert.equal((await page.request.get(new URL("../index.html", base).href)).status(), 404);

  // Import an independent legacy copy, then alternate requests for both
  // snapshots. The local conversion must not edit the input or auto-select.
  await put("ui/locale.json", `{"word":"import"}`);
  const { tree_sha256 } = JSON.parse(hub.shell("inspect", root));
  const legacy = JSON.stringify({ schema: 1, api_min: "1", api_max: "1.1", version: "0.1.0", tree_sha256 });
  const metadata = join(hub.home, root, "manifest.json");
  await writeFile(metadata, legacy);
  const args = ["import", root, "--id", "org.example.import", "--name", "Legacy"];
  const review = JSON.parse(hub.shell(...args));
  assert.equal(review.installed, false);
  hub.shell(...args, "--approve", review.digest);
  assert.equal(await readFile(metadata, "utf8"), legacy);
  const list = JSON.parse(hub.shell("list"));
  const key = list.products.find(p => p.releases[0].product.id === "org.example.import").key;
  assert.notEqual(list.default, key);
  hub.shell("change", list.revision, JSON.stringify({ action: "select", key }));
  await page.goto(hub.origin);
  await page.getByText("nested import").waitFor();
  const next = new URL("./", await page.locator("script[type=module]").evaluate(s => s.src));
  assert.notEqual(next.href, base.href);
  await Promise.all(Array.from({ length: 24 }, async (_, i) => {
    const response = await fetch(new URL("locale.json", i % 2 ? base : next));
    assert.equal((await response.json()).word, i % 2 ? "worker" : "import");
  }));
  await hub.restart();
  for (const snapshot of [base, next]) {
    const response = await fetch(new URL("locale.json", snapshot));
    assert.equal(response.status, 404);
    assert.equal(response.headers.get("cache-control"), "no-store");
  }
  await hub.unlock(page);
  await page.getByText("nested import").waitFor();
  assert.equal((await fetch(new URL("locale.json", base))).status, 404);
  assert.equal((await fetch(new URL("locale.json", next))).status, 200);
});
