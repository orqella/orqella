import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { daemon, machine } from "./fleet.mjs";
import { checkTraffic } from "./traffic.mjs";

test("atlas 01: packaged independent UI, target isolation, shared data and recovery", { timeout: 60000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const studio = await machine(t, { version: "3.0.0", machineId: "studio", instances: true });
  const peer = await machine(t, { version: "2.0.0", routes: [studio.routeAs("their-route")] });
  const hub = await machine(t, { peer, permissions: ["fs.pick"], routes: [studio.routeAs("our-route")], instances: true });
  let kit = fileURLToPath(new URL("../", import.meta.url));
  if (!existsSync(join(kit, "examples/atlas"))) {
    const out = join(hub.home, "artifacts");
    execFileSync("sh", [join(kit, "archive.sh"), out]);
    const { version } = await import("../kit.js");
    kit = join(hub.home, "extracted");
    await mkdir(kit);
    execFileSync("tar", ["-xzf", join(out, `orqella-shell-kit-${version}.tar.gz`), "-C", kit]);
  }
  const build = join(hub.home, "atlas");
  execFileSync("sh", ["build.sh", kit, build], {
    cwd: join(kit, "examples/atlas"),
    env: { PATH: process.env.PATH, ORQELLA_HOME: hub.home, ORQELLA: daemon },
  });
  const descriptor = join(build, "shell.json");
  const spec = JSON.parse(await readFile(descriptor));
  const archive = join(build, `dist/orqella-shell-${spec.version}.tar.gz`);
  const manifest = JSON.parse(hub.shell("verify", archive));
  assert.equal(manifest.product.id, "io.orqella.examples.atlas");
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH, headless: true });
  t.after(() => browser.close());
  const page = await browser.newPage();
  await checkTraffic(t, page, hub.origin);
  page.setDefaultTimeout(5000);
  const button = name => page.getByRole("button", { name, exact: true });
  const confirm = value => page.once("dialog", dialog => dialog.accept(value));
  await hub.unlock(page, "/__orqella/recovery");
  await page.locator("#install summary").first().click();
  await page.locator('#install input[type="file"]').setInputFiles(archive);
  confirm();
  await button("Approve and install").click();
  const card = page.locator("article", { hasText: "Atlas" });
  const paths = new Set();
  page.on("request", request => paths.add(new URL(request.url()).pathname));
  await card.getByText("Use on this client", { exact: true }).click();
  const ready = async (surface, version) => {
    const text = page.frameLocator("iframe").locator("p", { hasText: `local:${surface}:sample:${version}` });
    await text.waitFor();
    const scope = await text.evaluate(() => {
      const { node, nodes, module } = window.orqella.context;
      return { node, nodes, remote: module.remote_node, nestedToken: "ws_token" in module };
    });
    assert.deepEqual(scope.nodes, [scope.node]);
    assert.equal(scope.remote, ({ "2.0.0": "peer", "3.0.0": "studio" })[version]);
    assert.equal(scope.nestedToken, false);
  };
  const select = page.getByRole("combobox", { name: "Machine" });
  await ready("overview", "1.0.0");
  // A fast click on Modules must not cancel the pending selection and
  // silently operate on the previous machine. Delay the probe deterministically.
  let release;
  const blocked = new Promise(resolve => { release = resolve; });
  await page.route("**/nodes/peer/probe", async route => {
    await blocked;
    await route.continue();
  }, { times: 1 });
  const probing = page.waitForRequest(request => request.url().endsWith("/nodes/peer/probe"));
  await select.selectOption("peer");
  await probing;
  try {
    const modules = page.locator("nav button", { hasText: "Modules" });
    const bounds = await modules.boundingBox();
    await page.mouse.click(bounds.x + bounds.width / 2, bounds.y + bounds.height / 2);
    assert.equal(await page.locator("main iframe").count(), 1);
    await button("Cancel switch").waitFor();
  } finally { release(); }
  await ready("overview", "2.0.0");
  await select.selectOption("local");
  await ready("overview", "1.0.0");
  await button("Dashboards").click();
  const draft = page.getByLabel("Dashboard name");
  await draft.fill("Keep this draft");
  await page.route("**/nodes/peer/probe", () => {}, { times: 1 });
  const secondProbe = page.waitForRequest(request => request.url().endsWith("/nodes/peer/probe"));
  await select.selectOption("peer");
  await secondProbe;
  await button("Cancel switch").click();
  assert.equal(await draft.inputValue(), "Keep this draft");
  assert.equal(await select.inputValue(), "local");
  await button("Cards").click();
  await ready("overview", "1.0.0");
  let attempts = 0;
  await page.route("**/nodes/studio/probe", async route => {
    const inventory = await (await route.fetch()).json();
    await route.fulfill({ json: inventory.map(machine => machine.id === "studio"
      ? { ...machine, online: false, wake: true } : machine) });
  });
  await page.route("**/nodes/studio/wake", route => {
    attempts++;
    if (attempts === 1) return;
    return route.fulfill({ json: { ok: true, online: true, node: "studio" } });
  });
  const firstWake = page.waitForRequest(request => request.url().endsWith("/nodes/studio/wake"));
  await select.selectOption("studio");
  await firstWake;
  await button("Cancel wake").click();
  await page.getByText("Wake cancelled.", { exact: true }).waitFor();
  assert.equal(await select.inputValue(), "local");
  await select.selectOption("studio");
  await ready("overview", "3.0.0");
  assert.equal(attempts, 2);
  await page.unroute("**/nodes/studio/probe");
  await page.unroute("**/nodes/studio/wake");
  await select.selectOption("local");
  for (const [target, version] of [["local", "1.0.0"], ["peer", "2.0.0"]]) {
    if (target === "peer") await select.selectOption(target);
    await ready("overview", version);
    for (const surface of ["page", "settings"]) {
      await button("Modules").click();
      await button(surface).click();
      await ready(surface, version);
    }
    await button("Build review").click();
    await page.locator("[role=status]", { hasText: "No build review" }).waitFor();
    assert.equal(await page.locator("iframe").count(), 0);
  }
  await button("Modules").click();
  await button("Manage").click();
  await page.getByLabel("Caption").fill("Peer only");
  await page.getByLabel("Unit").selectOption("other");
  await page.getByLabel("Scale").fill("2.5");
  await page.getByLabel("Compact").uncheck();
  await button("Save settings").click();
  await button("settings").click();
  await ready("settings", "2.0.0");
  assert.deepEqual(await page.frameLocator("iframe").locator("p").evaluate(() => window.orqella.context.config),
    { caption: "Peer only", unit: "other", scale: 2.5, compact: false });
  await page.frameLocator("iframe").locator("p").evaluate(() => {
    void window.orqella.call("modules.open", { module: "sample", node: "their-route", path: "/?from=peer" });
  });
  await ready("page", "3.0.0");
  assert.equal(await select.inputValue(), "studio");
  const pageQuery = () => page.frameLocator("iframe").locator("p").evaluate(() => location.search);
  assert.equal(new URLSearchParams(await pageQuery()).get("from"), "peer");
  assert.equal(await page.evaluate(() =>
    JSON.stringify([history.state, localStorage, sessionStorage]).includes("from=peer")), false);
  await page.reload();
  await button("Reopen module").waitFor();
  assert.equal(await page.locator("iframe").count(), 0);
  assert.equal(await select.inputValue(), "studio");
  await button("Reopen module").click();
  await ready("page", "3.0.0");
  assert.equal(new URLSearchParams(await pageQuery()).has("from"), false);
  await page.frameLocator("iframe").locator("p").evaluate(() => {
    void window.orqella.call("module.open", { path: "/?from=studio" });
  });
  await page.waitForFunction(() => document.querySelector("iframe")?.src.includes("from=studio"));
  await ready("page", "3.0.0");
  await select.selectOption("peer");
  await ready("page", "2.0.0");
  assert.equal(new URLSearchParams(await pageQuery()).has("from"), false);
  await select.selectOption("studio");
  await ready("page", "3.0.0");
  await page.frameLocator("iframe").getByText("Switch machine").click();
  const picker = page.getByRole("dialog", { name: "Choose machine" });
  await picker.getByRole("button").first().click();
  await ready("page", "1.0.0");
  assert.equal(await select.inputValue(), "local");
  await page.route("**/nodes/peer/modules", async route => {
    const response = await route.fetch();
    const [module] = await response.json();
    await route.fulfill({ json: [{ ...module, id: "different", has_overview: false }] });
  }, { times: 1 });
  await select.selectOption("peer");
  await page.locator("[role=status]", { hasText: "No cards" }).waitFor();
  assert.equal(await page.locator("iframe").count(), 0, "never substitute by display name");
  await peer.stop();
  await button("Cards").click();
  await button("Retry").waitFor();
  assert.equal(await page.locator("iframe").count(), 0);
  await select.selectOption("local");
  await ready("overview", "1.0.0");
  await button("Modules").click();
  await button("Manage").click();
  const pick = page.getByRole("checkbox", { name: "fs.pick" });
  assert.equal(await page.getByLabel("Caption").inputValue(), "Probe");
  const original = await pick.isChecked();
  await pick.click();
  confirm();
  await button("Save permissions").click();
  await button("Manage").click();
  assert.equal(await pick.isChecked(), !original);
  await button("Dashboards").click();
  confirm("Shared edits");
  await button("Rename").click();
  await page.getByRole("heading", { name: "Shared edits" }).waitFor();
  const source = join(hub.home, "extra");
  await mkdir(source);
  await writeFile(join(source, "module.toml"), `schema=1
id="extra"
name="Extra"
version="1.0.0"
api_version="1"
entry="index.html"
`);
  await writeFile(join(source, "index.html"), "<p>Extra</p>");
  await button("Software").click();
  await page.getByLabel("Git URL or folder on this machine").fill(source);
  await button("Review install").click();
  await page.getByRole("heading", { name: "Review extra · install" }).waitFor();
  await button("Apply change").click();
  const extra = page.locator("article", { hasText: "Extra" });
  await extra.getByText("Manage").click();
  const data = join(hub.home, "data/modules/extra/data");
  await mkdir(data, { recursive: true });
  await writeFile(join(data, "state"), "saved");
  confirm();
  await button("Uninstall").click();
  await button("Manage").waitFor();
  await button("Software").click();
  await button("History").click();
  await page.getByText("Review rollback · extra").click();
  await button("Apply change").click();
  await extra.getByText("Manage").waitFor();
  assert.equal(existsSync(join(data, "state")), false);
  await button("Software").click();
  await button("History").click();
  confirm();
  await button("Restore data").click();
  await extra.getByText("Manage").waitFor();
  assert.ok(existsSync(join(data, "state")));
  const assets = [...paths].filter(path => path.startsWith("/assets/"));
  const entry = assets.find(path => path.endsWith("/atlas.js"));
  assert.match(entry, /^\/assets\/_shell\/[0-9a-f]{64}\/atlas\.js$/);
  const prefix = entry.slice(0, -"atlas.js".length);
  const allowed = new Set(["/assets/theme.css", "/assets/module.css",
    ...manifest.assets.map(asset => prefix + asset.path)]);
  assert.ok(assets.every(path => allowed.has(path)));
  for (const file of ["runtime/kit.js", "runtime/surfaces.js"]) assert.ok(paths.has(prefix + file));
  await page.getByRole("link", { name: "Official UI" }).click();
  await page.waitForFunction(() => document.title !== "Atlas");
  const get = async path => (await page.request.get(`${hub.origin}/api/v1/${path}`)).json();
  assert.equal((await get("dashboards")).dashboards[0].name, "Shared edits");
  assert.equal((await get("modules/sample")).granted_permissions.includes("fs.pick"), !original);
  assert.equal((await get("shell/products")).default, "embedded");
  await page.goto(`${hub.origin}/?module=sample`);
  await ready("page", "1.0.0");
  assert.equal(new URL(page.url()).searchParams.has("module"), false);
  await page.getByRole("link", { name: "Shells and recovery" }).click();
  await card.waitFor();

  // Exercise a second independent build without access to a stock checkout.
  // Keep the saved client choice and verify real workspace and grant state.
  const before = await get("dashboards");
  const grants = (await get("modules/sample")).granted_permissions;
  await writeFile(descriptor, JSON.stringify({ ...spec, version: "0.2.0" }));
  await writeFile(join(build, "web", "revision.txt"), "second build");
  hub.shell("pack", build);
  const update = join(build, "dist/orqella-shell-0.2.0.tar.gz");
  const preview = JSON.parse(hub.shell("install", update));
  assert.equal(preview.installed, false);
  assert.notEqual(preview.manifest.tree_sha256, manifest.tree_sha256);
  hub.shell("install", update, "--approve", preview.digest);
  await page.goto(hub.origin);
  await page.waitForFunction(() => window.OrqellaShell?.version === "0.2.0");
  await ready("page", "1.0.0");
  await page.getByRole("link", { name: "Shells and recovery" }).click();
  confirm();
  await card.getByRole("button", { name: `Restore ${spec.version}` }).click();
  await card.getByRole("button", { name: "Restore 0.2.0" }).waitFor();
  await page.goto(hub.origin);
  await page.waitForFunction(version => window.OrqellaShell?.version === version, spec.version);
  await ready("page", "1.0.0");
  assert.deepEqual(await get("dashboards"), before);
  assert.deepEqual((await get("modules/sample")).granted_permissions, grants);
  assert.equal((await get("shell/products")).default, "embedded");
});
