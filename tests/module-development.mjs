import test from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { appendFile, cp, readFile } from "node:fs/promises";
import { join } from "node:path";
import { daemon, machine } from "../shell-kit/conformance/fleet.mjs";

const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");

test("external source, card and page links, edits and replacement protection", async t => {
  const hub = await machine(t, { web: process.env.ORQELLA_TEST_WEB, machineId: "studio" });
  const env = { PATH: process.env.PATH, HOME: join(hub.home, "user"), ORQELLA_HOME: hub.home,
    GIT_CONFIG_GLOBAL: join(hub.home, "gitconfig"), GIT_CONFIG_NOSYSTEM: "1" };
  function run(...args) {
    const result = spawnSync(daemon, ["module", ...args], { env, cwd: hub.home, timeout: 15000, encoding: "utf8" });
    if (args[0] === "dev" && result.status !== 0) {
      assert.match(result.stderr, /stopped before replacing/);
      return null;
    }
    assert.equal(result.status, 0, result.stderr);
    return result;
  }
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage({ viewport: { width: 360, height: 720 } });
  page.setDefaultTimeout(8000);
  for (const surface of ["page", "both", "card"]) {
    const id = `canary-${surface}`;
    run("new", id, "--surface", surface);
    run("check", id);
    const result = run("dev", id, "--no-open");
    assert.match(result.stderr, /studio/);
    const link = new URL(result.stdout.trim());
    const card = surface === "card";
    assert.equal(link.search, `?${card ? "card" : "module"}=${id}`);
    assert.equal(link.hash, "");
    if (card) {
      assert.match(result.stderr, /Edit → Cards/);
      assert.match(result.stderr, /Settings → Boards/);
    }
    await hub.unlock(page, "/" + link.search);
    const frame = page.frameLocator(card ? `[data-overview-frame="${id}"]` : "#moduleFrame");
    await frame.getByText("Snapshot", { exact: true }).waitFor();
    assert.match(await frame.locator("#out").innerText(), /CPU \d+% · memory \d+%/);
    await frame.locator("#live").press("Space");
    await frame.getByText("Live", { exact: true }).waitFor();
    assert.ok(await frame.locator("body").evaluate(el => el.scrollWidth <= el.clientWidth));
  }
  const file = join("canary-card", "ui", "app.js");
  const src = join(hub.home, file);
  const installed = join(hub.home, "data/modules", file);
  const preview = () => run("export", "canary-card", "--preview").stdout;
  const first = preview();
  assert.match(first, /Revision: [a-f0-9]{64}.*uncommitted.*Excluded:.*ui\/app.js/s);
  assert.ok(!first.includes(hub.home));
  await appendFile(src, "\n// changed outside the installed copy\n");
  assert.equal(preview(), first);
  assert.notEqual(await readFile(installed, "utf8"), await readFile(src, "utf8"));
  assert.match(run("dev", "canary-card", "--no-open").stderr, /~ ui\/app.js/);
  assert.notEqual(preview(), first);
  assert.equal(await readFile(installed, "utf8"), await readFile(src, "utf8"));
  await cp(join(hub.home, "canary-card"), join(hub.home, "unrelated"), { recursive: true });
  assert.equal(run("dev", "unrelated", "--no-open"), null);
  await appendFile(installed, "// preserve installed edits\n");
  assert.equal(run("dev", "canary-card", "--no-open"), null);
  assert.match(await readFile(installed, "utf8"), /preserve installed edits/);
});
