import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { test } from "node:test";
import { join } from "node:path";
import { readFile, writeFile } from "node:fs/promises";
import { daemon, machine } from "./fleet.mjs";

test("retained repair preserves active selection; partial backup and protected restore require review", {
  timeout: 45000,
}, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const hub = await machine(t);
  const list = () => JSON.parse(hub.shell("list"));
  const change = change => hub.shell("change", list().revision, JSON.stringify(change));
  const backup = (...args) => spawnSync(daemon, ["backup", ...args], {
    env: { PATH: process.env.PATH, HOME: join(hub.home, "user"), ORQELLA_HOME: hub.home },
    cwd: hub.home, encoding: "utf8", timeout: 10000,
  });
  hub.shell("init", "sample-ui", "--id", "org.example.partial", "--name", "Partial");
  const spec = join(hub.home, "sample-ui/shell.json");
  const descriptor = JSON.parse(await readFile(spec));
  const install = async version => {
    await writeFile(spec, JSON.stringify({ ...descriptor, version }));
    hub.shell("pack", "sample-ui");
    const path = join(hub.home, `sample-ui/dist/orqella-shell-${version}.tar.gz`);
    const { digest } = JSON.parse(hub.shell("install", path, "--activate"));
    hub.shell("install", path, "--activate", "--approve", digest);
    return path;
  };
  const original = await install("1.0.0");
  const { default: key, products: [first] } = list();
  const good = first.releases[0].generation;
  const damage = generation => writeFile(join(hub.home, "data/shell/generations", generation, "web/start.js"), "damaged");
  change({ action: "confirm", key, generation: good });
  const latest = await install("2.0.0");
  const head = list().products[0].releases[0].generation;
  await damage(good);
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage();
  page.setDefaultTimeout(5000);
  await hub.unlock(page, "/__orqella/recovery");
  const repair = page.locator("details", { hasText: "Repair retained 1.0.0" });
  await repair.locator("summary").click();
  const picker = repair.locator("input");
  await picker.setInputFiles(latest);
  await page.locator('[role="alert"]', { hasText: "does not match" }).waitFor();
  await picker.setInputFiles(original);
  page.once("dialog", dialog => dialog.accept());
  await repair.getByRole("button", { name: "Approve and repair" }).click();
  await page.locator("#status", { hasText: "repaired" }).waitFor();
  const repaired = list().products[0];
  assert.equal(repaired.releases[0].generation, head);
  assert.equal(repaired.releases[1].generation, repaired.known_good);
  assert.notEqual(repaired.known_good, good);
  await page.close();
  await hub.stop();
  assert.equal(backup("create", "healthy.zip").status, 0);
  change({ action: "pin", key, enabled: true });
  await damage(head);
  assert.notEqual(backup("create", "strict.zip").status, 0);
  const partial = backup("create", "partial.zip", "--omit-damaged-shells");
  assert.equal(partial.status, 0);
  assert.ok(partial.stderr.includes("omitted org.example.partial 2.0.0"));
  const restore = (...args) => backup("restore", "partial.zip", "--yes", ...args);
  const refused = restore("--no-safety-backup");
  assert.notEqual(refused.status, 0);
  const id = refused.stderr.match(/--confirm-protected-shells ([a-f0-9]{64})/)?.[1];
  assert.ok(id);
  const flag = "--quarantine-damaged-shells";
  assert.notEqual(restore(flag).status, 0);
  assert.equal(list().default, key);
  const result = restore(flag, "--confirm-protected-shells", id);
  assert.equal(result.status, 0);
  assert.ok(result.stderr.includes("partial safety backup"));
  assert.ok(result.stdout.includes("shell-quarantine/"));
  assert.equal(list().default, "embedded");
  assert.ok(list().products[0].revoked);
  assert.equal(list().products[0].known_good, repaired.known_good);
  assert.notEqual(restore(flag, "--confirm-protected-shells", id).status, 0);
});

test("offline reset: lost history needs one hub acknowledgement, then separate publisher review", {
  timeout: 30000,
}, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const hub = await machine(t, { machineId: "history-hub" });
  await hub.stop();
  await writeFile(join(hub.home, "data/shell/registry-v2.json"), "{");
  const pending = JSON.parse(hub.shell("reset"));
  assert.equal(pending.history_state, "pending");
  await hub.restart();
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage({ viewport: { width: 320, height: 640 } });
  page.setDefaultTimeout(5000);
  await hub.unlock(page, "/__orqella/recovery");
  const button = page.getByRole("button", { name: "Acknowledge history loss" });
  await button.waitFor();
  assert.ok(await page.locator("#publisher").isHidden());
  assert.ok(await page.locator("#install").isVisible());
  const endpoint = hub.origin + "/api/v1/shell/publisher";
  const refused = await page.request.post(endpoint, {
    headers: { "X-Orqella": "1" },
    data: { product: "org.example.demo", repository: "publisher/demo", key: "unused" },
  });
  assert.equal(refused.status(), 409);
  assert.equal(refused.headers()["x-orqella-error"], "review_required");
  let warning;
  page.once("dialog", dialog => { warning = dialog.message(); return dialog.dismiss(); });
  await button.press("Enter");
  assert.match(warning, /downgrade.*reusing.*version/);
  assert.match(warning, /history-hub/);
  assert.equal(JSON.parse(hub.shell("list")).revision, pending.revision);
  await page.getByRole("link", { name: "Open official UI once" }).click();
  await page.waitForFunction(() => window.OrqellaShell?.installation === "official" && OrqellaShell.generation === null);
  await page.goto(hub.origin + "/__orqella/recovery");
  page.once("dialog", dialog => dialog.accept());
  await button.press("Space");
  await page.locator("#publisher").waitFor();
  const reviewed = JSON.parse(hub.shell("list"));
  assert.equal(reviewed.history_state, "acknowledged");
  assert.deepEqual(reviewed.products, []);
  assert.equal(reviewed.default, "embedded");
  await page.reload();
  await page.locator("#publisher").waitFor();
  assert.equal(await button.count(), 0);
  if (reviewed.official_key) {
    await page.route(endpoint, route => route.fulfill({ status: 503, body: "Offline" }));
    const preview = page.waitForRequest(endpoint);
    await page.getByRole("button", { name: "Review official publisher" }).click();
    const request = await preview;
    assert.deepEqual(request.postDataJSON(), reviewed.review_official);
    assert.equal(request.headers()["x-orqella-approve"], undefined);
    await page.locator('[role="alert"]', { hasText: "Offline" }).waitFor();
    assert.equal(JSON.parse(hub.shell("list")).revision, reviewed.revision);
  }
});

test("recovery: compact touch and keyboard choices preserve scope, focus and the embedded escape", {
  timeout: 30000,
}, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const hub = await machine(t, { machineId: "compact-hub" });
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage({ viewport: { width: 320, height: 640 }, hasTouch: true, reducedMotion: "reduce" });
  page.setDefaultTimeout(6000);
  const recovery = "/__orqella/recovery";
  const name = "Long" + "X".repeat(120);
  hub.shell("init", "compact", "--id", "org.example.compact", "--name", name);
  await writeFile(join(hub.home, "compact/web/start.js"), "throw new Error('failed to start')");
  hub.shell("pack", "compact");
  const archive = join(hub.home, "compact/dist/orqella-shell-0.1.0.tar.gz");
  await hub.unlock(page, recovery);
  const noOverflow = async () => assert.equal(await page.evaluate(() =>
    document.documentElement.scrollWidth <= document.documentElement.clientWidth), true);
  const picker = page.getByLabel("Shell archive (.tar.gz)");
  await page.getByText("Install a local shell").tap();
  await picker.setInputFiles(archive);
  await page.locator("#review h2").waitFor();
  await noOverflow();
  await page.getByRole("button", { name: "Cancel review" }).press("Enter");
  assert.ok(await picker.evaluate(input => input === document.activeElement));
  await picker.setInputFiles(archive);
  page.once("dialog", dialog => dialog.accept());
  await page.getByRole("button", { name: "Approve and install" }).tap();
  const card = page.getByRole("article", { name: `${name} 0.1.0` });
  await card.getByText(/Local · unsigned/).waitFor();
  assert.equal(await card.locator("h2:focus").count(), 1, "Continue from the installed product");
  await noOverflow();
  const state = () => JSON.parse(hub.shell("list"));
  const before = state();
  const select = card.getByRole("button", { name: "Make hub default" });
  let scope;
  page.once("dialog", dialog => { scope = dialog.message(); return dialog.dismiss(); });
  await select.press("Enter");
  await card.locator("button:focus").waitFor();
  assert.ok(scope.includes("compact-hub") && scope.includes("whole hub") &&
    scope.includes(before.products[0].releases[0].digest));
  assert.equal(state().revision, before.revision);
  await page.setViewportSize({ width: 640, height: 320 });
  await noOverflow();
  page.once("dialog", dialog => dialog.accept());
  await select.press("Space");
  await card.locator("h2:focus").waitFor();
  const selected = state();
  assert.equal(selected.default, before.products[0].key);
  await page.setViewportSize({ width: 320, height: 640 });
  await card.getByRole("button", { name: "Use once" }).tap();
  const dialog = page.getByRole("dialog", { name: "Dashboard recovery" });
  await dialog.getByText("A dashboard script failed to start.").waitFor();
  await dialog.getByRole("link", { name: "Open official once" }).tap();
  await page.waitForFunction(() => window.OrqellaShell?.installation === "official" && OrqellaShell.generation === null);
  await page.goto(hub.origin + recovery);
  await card.getByText("Hub default").waitFor();
  assert.equal(await card.getByText("Client preference").count(), 0);
  assert.equal(state().revision, selected.revision);
});

test("incompatible browser: a copied launch URL and live preview cannot start mobile-only scripts", {
  timeout: 20000,
}, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const hub = await machine(t, { web: "preview/web" });
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage();
  page.setDefaultTimeout(5000);
  const recovery = "/__orqella/recovery";
  const prepare = async dir => {
    hub.shell("init", dir, "--id", "org.example.mobile", "--name", "Mobile only");
    const path = join(hub.home, dir, "shell.json");
    const manifest = JSON.parse(await readFile(path));
    manifest.product.clients = ["android", "ios"];
    await writeFile(path, JSON.stringify(manifest));
    await writeFile(join(hub.home, dir, "web/index.html"), "<!doctype html><SCRIPT src='./assets/start.js'></SCRIPT>");
    await writeFile(join(hub.home, dir, "web/start.js"), "localStorage.invalidLaunch = 'started';");
  };
  await prepare("mobile");
  hub.shell("pack", "mobile");
  const path = "mobile/dist/orqella-shell-0.1.0.tar.gz";
  const review = JSON.parse(hub.shell("install", path, "--activate"));
  hub.shell("install", path, "--activate", "--approve", review.digest);
  const { default: key, revision } = JSON.parse(hub.shell("list"));
  const reason = page.getByText("This release does not support this client (browser).");
  await hub.unlock(page, "/");
  await reason.waitFor();
  await page.goto(`${hub.origin}/__orqella/ui/${key}~${revision}?module=sample`, { waitUntil: "commit" });
  await reason.waitFor();
  assert.equal(page.url(), hub.origin + recovery + "?module=sample");
  await prepare("config/preview");
  await page.goto(hub.origin + "/", { waitUntil: "commit" });
  await page.getByText("Disable development folder").waitFor();
  assert.equal(page.url(), hub.origin + recovery);
  assert.equal(await page.evaluate(() => localStorage.invalidLaunch), undefined);
  await page.getByRole("link", { name: "Open official UI once" }).click();
  await page.waitForFunction(() => window.OrqellaShell?.installation === "official");
  assert.equal(JSON.parse(hub.shell("list")).revision, revision);
});

test("Serve: withdrawal pauses automatic login until explicit, reverified reconnect", {
  skip: process.platform === "win32", timeout: 60000,
}, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const hub = await machine(t, { serve: true });
  const browser = await chromium.launch({ headless: true, executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const identity = { "Tailscale-User-Login": "fixture@example.test", "X-Forwarded-For": "100.64.0.9" };
  const profile = await browser.newContext({ extraHTTPHeaders: identity });
  profile.setDefaultTimeout(5000);
  const page = await profile.newPage();
  let attempts = 0;
  page.on("request", request => {
    if (new URL(request.url()).pathname === "/__orqella/tailnet-session") attempts++;
  });
  hub.shell("init", "serve", "--id", "org.example.serve", "--name", "Serve demo");
  hub.shell("pack", "serve");
  const path = "serve/dist/orqella-shell-0.1.0.tar.gz";
  const preview = JSON.parse(hub.shell("install", path, "--activate"));
  hub.shell("install", path, "--activate", "--approve", preview.digest);
  const destination = `${hub.origin}/?module=sample`;
  await page.goto(destination);
  await page.getByText(/Connected to/).waitFor();
  assert.equal(attempts, 1);
  const other = await browser.newPage({ extraHTTPHeaders: identity });
  const sessionUrl = hub.origin + "/__orqella/session";
  await other.goto(hub.origin + "/__orqella/recovery");
  await other.getByText("Serve demo", { exact: false }).first().waitFor();
  const list = JSON.parse(hub.shell("list"));
  hub.shell("change", list.revision, JSON.stringify({ action: "revoke", key: list.default }));
  assert.equal((await (await other.request.get(sessionUrl)).json()).privileged, true);
  const reconnect = page.getByRole("button", { name: "Reconnect" });
  // Strict cookies are not sent on the first cross-site navigation. The
  // chooser's same-origin status check must still show the daemon prompt.
  const external = "http://localhost/link";
  await page.route(external, route => route.fulfill({
    contentType: "text/html", body: `<a href="${destination}">Hub</a>`,
  }));
  await page.goto(external);
  await page.getByText("Hub", { exact: true }).click();
  await reconnect.waitFor();
  assert.equal(page.url(), destination);
  for (const url of ["/__orqella/recovery", "/__orqella/ui/embedded", "/__orqella/open-app", "/?module=sample"]) {
    await page.goto(hub.origin + url);
    await reconnect.waitFor();
    assert.equal(await page.locator("article, #app").count(), 0);
  }
  await page.reload();
  await reconnect.waitFor();
  await reconnect.evaluate(button => button.click());
  assert.equal(attempts, 1);
  const endpoint = hub.origin + "/__orqella/tailnet-session";
  const status = async () => (await page.request.get(sessionUrl)).json();
  assert.equal((await status()).reconnect_required, true);
  assert.equal((await page.request.post(endpoint, { headers: { ...identity, "X-Orqella": "1" } })).status(), 401);
  const stale = await profile.newPage();
  await stale.goto(hub.origin + "/__orqella/recovery");
  const staleReconnect = stale.getByRole("button", { name: "Reconnect" });
  await staleReconnect.waitFor();
  await page.setExtraHTTPHeaders({ ...identity, "X-Forwarded-For": "100.64.0.10" });
  await reconnect.click();
  await page.getByText(/Could not verify access/).waitFor();
  assert.equal((await status()).privileged, false);
  assert.equal(page.url(), destination);
  await page.setExtraHTTPHeaders(identity);
  await reconnect.click();
  await page.frameLocator("#moduleFrame").getByText("local:page:sample:1.0.0").waitFor();
  assert.equal(attempts, 3);
  assert.equal((await status()).privileged, true);
  assert.equal((await status()).reconnect_required, false);
  await staleReconnect.click();
  await stale.getByText(/request is stale/).waitFor();
  assert.equal((await status()).privileged, true);
});

test("development override, broken preview, verified single launch and offline reset", { timeout: 30000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const hub = await machine(t, { web: "preview/web" });
  const browser = await chromium.launch({ headless: true, executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage();
  page.setDefaultTimeout(5000);
  const recovery = "/__orqella/recovery";
  hub.shell("init", "installed", "--id", "org.example.packaged", "--name", "Installed UI");
  hub.shell("pack", "installed");
  const archive = "installed/dist/orqella-shell-0.1.0.tar.gz";
  const preview = JSON.parse(hub.shell("install", archive));
  assert.equal(preview.installed, false);
  assert.equal(preview.activate, false);
  assert.equal(preview.manifest.product.id, "org.example.packaged");
  assert.equal(JSON.parse(hub.shell("list")).products.length, 0);
  const result = JSON.parse(hub.shell("install", archive, "--approve", preview.digest));
  assert.equal(result.installed, true);
  assert.equal(JSON.parse(hub.shell("list")).default, "embedded");
  await hub.unlock(page, recovery);
  const confirm = () => page.once("dialog", dialog => dialog.accept());
  const installed = page.locator("article", { hasText: "Installed UI" });
  await installed.getByText("Use on this client").click();
  await page.getByText(/Connected to/).waitFor();
  const generation = await page.evaluate(() => window.OrqellaShell.generation);
  assert.ok(generation);
  assert.equal(await page.evaluate(() => window.OrqellaShell.version), "0.1.0");
  const name = "Live UI '>&amp;<script>window.invalid=true</script>";
  hub.shell("init", "config/preview", "--id", "org.example.preview", "--name", name);
  const script = join(hub.home, "config/preview/web/start.js");
  const live = await readFile(script, "utf8");
  await page.goto(hub.origin + "/?module=sample");
  await page.getByText("Development shell · Recovery").waitFor();
  assert.equal(await page.evaluate(() => window.OrqellaShell.development), true);
  assert.equal(await page.evaluate(() => window.OrqellaShell.version), "dev");
  assert.equal(await page.evaluate(() => window.OrqellaShell.descriptor.product.name), name);
  assert.equal(await page.evaluate(() => !!window.invalid), false);
  assert.equal(JSON.parse(hub.shell("status")).launch, "development");
  await writeFile(script, `import "./missing.js";`);
  assert.match(JSON.parse(hub.shell("status")).development_error, /missing shell dependency missing.js/);
  await page.goto(hub.origin + recovery);
  await page.getByText(/Development preview skipped: start.js: missing shell dependency missing.js/).waitFor();
  await writeFile(script, live);
  await page.getByText("Recheck development folder").click();
  await page.getByText("Disable development folder").waitFor();
  assert.equal(await page.getByText(/Development preview skipped/).count(), 0);
  await writeFile(script, "throw new Error('development error')");
  await page.goto(hub.origin + "/?module=sample");
  await page.getByText("Development shell · Recovery").click();
  await installed.getByText("Client preference").waitFor();
  await installed.getByText("Use once").click();
  await page.getByText(/Connected to/).waitFor();
  assert.equal(await page.evaluate(() => window.OrqellaShell.generation), generation);
  assert.equal(page.url(), hub.origin + "/?module=sample");
  await page.reload();
  await page.getByText("Development shell · Recovery").click();
  await page.getByText("Open official UI once").click();
  await page.locator("#themeStylesheet").waitFor({ state: "attached" });
  assert.equal(await page.evaluate(() => window.OrqellaShell.installation), "official");
  assert.equal(await page.evaluate(() => window.OrqellaShell.descriptor.product.id), "io.orqella.shell");
  assert.equal(await page.evaluate(() => window.OrqellaShell.version), JSON.parse(hub.shell("list")).embedded_version);
  await page.goto(hub.origin + recovery);
  confirm();
  await page.getByText("Disable development folder").click();
  await page.getByText("Allow configured development folder").waitFor();
  await writeFile(script, live);
  await page.goto(hub.origin);
  await page.getByText(/Connected to/).waitFor();
  assert.equal(await page.evaluate(() => window.OrqellaShell.generation), generation);
  await hub.stop();
  const reset = JSON.parse(hub.shell("reset"));
  assert.equal(reset.default, "embedded");
  assert.equal(reset.overrides, false);
  assert.equal(reset.suppress_development, true);
  assert.equal(reset.products[0].releases[0].generation, generation);
});

test("local review, profile choice, hub default, broken shell recovery and revocation", { timeout: 60000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const hub = await machine(t);
  const browser = await chromium.launch({ headless: true, executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const profile = await browser.newContext();
  const page = await profile.newPage();
  const other = await browser.newPage();
  for (const client of [page, other]) client.setDefaultTimeout(5000);
  const recovery = "/__orqella/recovery";
  const products = `${hub.origin}/api/v1/shell/products`;
  const list = async () => (await page.request.get(products)).json();
  assert.equal((await page.request.get(products)).status(), 401);
  await hub.unlock(page, recovery);
  await page.locator("#install").waitFor();
  assert.equal(new URL(page.url()).hash, "");
  hub.shell("init", "starter", "--id", "org.example.demo", "--name", "First UI");
  const archive = join(hub.home, "starter/dist/orqella-shell-0.1.0.tar.gz");
  hub.shell("pack", "starter");
  const first = await readFile(archive);
  hub.shell("pack", "starter");
  assert.ok(first.equals(await readFile(archive)));
  assert.equal(JSON.parse(hub.shell("verify", archive)).schema, 2);
  const button = (label, parent = page) => parent.getByRole("button", { name: label, exact: true });
  const card = page.locator("article", { hasText: "First UI" });
  const approve = () => page.once("dialog", dialog => dialog.accept());
  await page.locator("#install summary").first().click();
  const picker = page.locator('#install input[type="file"]');
  await picker.setInputFiles(archive);
  await page.locator("#review").getByText("Features: core · Clients: browser").waitFor();
  await button("Cancel review").click();
  assert.equal(await picker.inputValue(), "");
  assert.equal((await list()).products.length, 0);
  await page.locator("#install summary").first().click();
  const install = async () => {
    await page.locator("#install summary").first().click();
    await page.locator('#install input[type="file"]').setInputFiles(archive);
    await button("Approve and install").waitFor();
    approve();
    await button("Approve and install").click();
    await page.locator("#review h2").waitFor({ state: "detached" });
  };
  await install();
  await card.waitFor();
  const initial = await list();
  assert.equal(initial.default, "embedded");
  const stale = await profile.newPage();
  stale.setDefaultTimeout(5000);
  await stale.goto(hub.origin + recovery);
  await stale.locator("#install").waitFor();
  await button("Use on this client", card).click();
  await page.locator("p", { hasText: "Connected to" }).waitFor();
  await button("Use on this client", stale.locator("article", { hasText: "Official" })).click();
  await stale.locator("[role=alert]", { hasText: "another tab" }).waitFor();
  await stale.reload();
  await stale.getByText("Client preference", { exact: true }).waitFor();
  await page.goto(`${hub.origin}/?module=sample`);
  await page.locator("p", { hasText: "Connected to" }).waitFor();
  assert.equal(page.url(), `${hub.origin}/?module=sample`);
  await hub.unlock(other);
  await other.locator("#themeStylesheet").waitFor({ state: "attached" });
  await page.keyboard.press("Control+Shift+Period");
  await card.waitFor();
  approve();
  await button("Make hub default", card).click();
  await card.getByText("Hub default", { exact: true }).waitFor();
  await button("Clear client preference", stale).click();
  await stale.locator("[role=alert]", { hasText: "another tab" }).waitFor();
  await stale.close();
  const oldLaunch = `${hub.origin}/__orqella/ui/${initial.products[0].key}~${initial.revision}`;
  const rejected = await page.request.get(oldLaunch);
  assert.match(await rejected.text(), /data-mode="recovery"/);
  for (const path of ["/assets/index.html", "/assets/start.js"]) {
    assert.equal((await page.request.get(hub.origin + path)).status(), 404);
  }
  const blocked = await browser.newPage();
  blocked.setDefaultTimeout(5000);
  await blocked.addInitScript(() => {
    Object.defineProperty(window, "localStorage", { get() { throw new Error("Storage blocked"); } });
  });
  await blocked.goto(hub.origin + recovery);
  await blocked.getByText(/Locked\. Run/).waitFor();
  assert.equal(await blocked.locator("article").count(), 0);
  await hub.unlock(blocked, `${recovery}?module=sample`);
  await blocked.getByText(/Client storage is unavailable/).waitFor();
  assert.equal(await button("Use on this client", blocked).count(), 0);
  await button("Use once", blocked.locator("article", { hasText: "First UI" })).click();
  await blocked.getByText(/Connected to/).waitFor();
  assert.equal(blocked.url(), `${hub.origin}/?module=sample`);
  await blocked.reload();
  await blocked.getByText(/Connected to/).waitFor();
  await blocked.close();
  approve();
  await button("Disable client overrides").click();
  await button("Allow client overrides").waitFor();
  assert.equal(await button("Use once", card).count(), 0);
  await button("Clear client preference").click();
  await button("Clear client preference").waitFor({ state: "detached" });
  approve();
  await button("Allow client overrides").click();
  await button("Use once", card).waitFor();
  assert.equal(JSON.parse(hub.shell("check")).reason, "unsigned_local");
  assert.equal(await button("Check even when not default", card).count(), 0);
  for (const action of ["check_when_inactive", "auto_apply"]) {
    const current = await list();
    assert.equal((await page.request.post(products, {
      headers: { "X-Orqella": "1" }, data: { revision: current.revision, change: { action, key: current.default, enabled: true } },
    })).status(), 409);
  }
  const desktop = await browser.newPage();
  desktop.setDefaultTimeout(5000);
  await desktop.addInitScript(() => {
    Object.defineProperty(window, "OrqellaClient", { value: Object.freeze({ version: 1, client: "desktop" }) });
  });
  const post = async (client, path, data = {}, headers = {}) => {
    const response = await client.request.post(`${hub.origin}/api/v1/pairing/${path}`, {
      data, headers: { "X-Orqella": "1", ...headers },
    });
    assert.equal(response.status(), 200, path);
    return response.json();
  };
  const start = await post(page, "start");
  const claim = await post(desktop, "claim", { code: start.code,
    source: { machine_id: "desktop-1", name: "Test desktop", kind: "desktop", transport: "direct" } });
  const native = await post(desktop, "native/start", {}, { Authorization: `Bearer ${claim.token}` });
  let exchanges = 0, leaked = false;
  desktop.on("request", request => {
    if (new URL(request.url()).pathname === "/__orqella/native-session") exchanges++;
    if (request.url().includes(native.code) || request.headers().referer?.includes(native.code)) leaked = true;
  });
  try { await desktop.goto(`${hub.origin}/?module=sample#orqella_native=${native.code}`); }
  catch { throw new Error("Fixture native navigation failed"); }
  await desktop.locator("[role=alert]", { hasText: "unavailable on this client (desktop)" }).waitFor({ timeout: 5000 });
  assert.equal(new URL(desktop.url()).hash.length, 0);
  assert.equal(await desktop.locator("article", { hasText: "First UI" }).getByText("Use once").count(), 0);
  await desktop.getByText("Open official UI once").click();
  await desktop.locator("#themeStylesheet").waitFor({ state: "attached", timeout: 5000 });
  await desktop.frameLocator("#moduleFrame").getByText("local:page:sample:1.0.0").waitFor();
  assert.equal(await desktop.evaluate(() => location.hash === "" && !new URLSearchParams(location.search).has("module")), true);
  assert.equal(exchanges, 1);
  assert.equal(leaked, false);
  const replay = await desktop.request.post(`${hub.origin}/__orqella/native-session`, {
    headers: { "X-Orqella": "1" }, data: { code: native.code },
  });
  assert.equal(replay.status(), 401);
  assert.equal((await list()).default, initial.products[0].key);
  assert.equal((await page.request.post(products, {
    headers: { "X-Orqella": "1" }, data: { revision: initial.revision, change: { action: "select", key: "embedded" } },
  })).status(), 409);
  approve();
  await button("Mark known good", card).click();
  await card.getByText(/· known good/).waitFor();
  const brokenScript = "throw new Error('broken shell')";
  await writeFile(join(hub.home, "starter/web/start.js"), brokenScript);
  hub.shell("pack", "starter");
  await install();
  await other.goto(hub.origin);
  await other.locator("h1", { hasText: "My shell" }).waitFor();
  const prompt = other.getByRole("dialog", { name: "Dashboard recovery" });
  await prompt.getByText("A dashboard script failed to start.").waitFor();
  await prompt.getByText("Keep waiting").click();
  await prompt.waitFor({ state: "detached" });
  await prompt.getByText("taking longer", { exact: false }).waitFor({ timeout: 13000 });
  await other.evaluate(() => window.dispatchEvent(new Event("orqella:shell-ready")));
  await prompt.waitFor({ state: "detached" });
  await other.keyboard.press("Control+Shift+Period");
  await other.locator("article", { hasText: "First UI" }).waitFor();
  await other.getByText("Open official UI once").click();
  await other.locator("#themeStylesheet").waitFor({ state: "attached" });
  const installed = await list();
  assert.equal(installed.default, initial.products[0].key);
  const [head, good] = installed.products[0].releases;
  const script = release => join(hub.home, "data/shell/generations", release.generation, "web/start.js");
  await writeFile(script(head), "damaged");
  const damaged = JSON.parse(hub.shell("status"));
  assert.equal(damaged.launch, "recovery");
  assert.equal(damaged.configured_version, head.version);
  await other.goto(`${hub.origin}/?module=sample`);
  const fallback = button("Open known-good once", other);
  await fallback.waitFor();
  await other.getByText(/Could not verify the installed files/).waitFor();
  assert.equal(await other.locator('script[src*="_shell/"]').count(), 0);
  assert.equal(await other.evaluate(() => window.OrqellaShell), undefined);
  await fallback.click();
  await other.getByText(/Connected to/).waitFor();
  assert.equal(await other.evaluate(() => window.OrqellaShell.generation), good.generation);
  assert.equal(await other.evaluate(() => window.OrqellaShell.version), good.version);
  assert.equal(other.url(), `${hub.origin}/?module=sample`);
  await other.reload();
  await fallback.waitFor();
  const goodScript = await readFile(script(good));
  await writeFile(script(good), "damaged too");
  await fallback.click();
  await other.getByText(/known-good copy could not be verified/).waitFor();
  assert.equal(await fallback.count(), 0);
  assert.equal((await list()).revision, installed.revision);
  await other.getByText("Open official UI once").click();
  await other.locator("#themeStylesheet").waitFor({ state: "attached" });
  await writeFile(script(good), goodScript);
  await writeFile(script(head), brokenScript);
  approve();
  await button("Restore 0.1.0", card).click();
  await page.waitForFunction(digest => document.querySelector("article:last-child p:nth-of-type(3)")?.textContent.includes(digest),
    initial.products[0].releases[0].digest);
  const beforeRepair = await list();
  const original = beforeRepair.products[0].releases[0];
  await writeFile(join(hub.home, "data/shell/generations", original.generation, "web/start.js"), "damaged");
  await card.getByText("Repair from local archive").click();
  const repair = card.locator("details", { hasText: "Repair from local archive" }).locator('input[type="file"]');
  await repair.setInputFiles(archive);
  await page.locator('[role="alert"]', { hasText: "does not match" }).waitFor();
  assert.equal((await list()).revision, beforeRepair.revision);
  await repair.setInputFiles({ name: "original.tar.gz", mimeType: "application/gzip", buffer: first });
  approve();
  await button("Approve and repair", card).click();
  await page.locator("#status", { hasText: "repaired" }).waitFor();
  assert.equal(await card.locator("h2:focus").count(), 1, "Return to the repaired product");
  const repaired = await list();
  assert.equal(repaired.default, beforeRepair.default);
  assert.equal(repaired.products[0].releases.length, 2);
  assert.equal(repaired.products[0].releases[0].digest, original.digest);
  assert.notEqual(repaired.products[0].releases[0].generation, original.generation);
  await other.goto(hub.origin);
  await other.locator("p", { hasText: "Connected to" }).waitFor();
  const sibling = await profile.newPage();
  await sibling.goto(`${hub.origin}/__orqella/ui/embedded`);
  await sibling.locator("#themeStylesheet").waitFor({ state: "attached" });
  let warning;
  page.once("dialog", dialog => { warning = dialog.message(); return dialog.dismiss(); });
  await button("Revoke approval", card).click();
  assert.match(warning, /other tabs.*Unsaved work/);
  assert.equal((await list()).revision, repaired.revision);
  approve();
  await button("Revoke approval", card).click();
  await page.getByText(/Approval revoked.*signed out/).waitFor();
  assert.equal(await page.locator("#status:focus").count(), 1, "Read the sign-out notice");
  assert.equal(await page.locator("article").count(), 0);
  for (const client of [page, sibling, other]) {
    assert.equal((await client.request.get(products)).status(), 401);
  }
  const revoked = await (await desktop.request.get(products)).json();
  assert.equal(revoked.default, "embedded");
  assert.equal(revoked.products[0].releases.length, 2);
  const expired = `${hub.origin}/__orqella/ui/${installed.default}~${installed.revision}~${good.generation}`;
  assert.match(await (await desktop.request.get(expired)).text(), /data-mode="recovery"/);
  await sibling.close();
  await desktop.close();
  await hub.unlock(page, recovery);
  await card.getByText("Disabled · approval revoked").waitFor();
  await page.evaluate(({ hub, key, approval }) => {
    localStorage.setItem(`orqella.shell.choice.v1:browser:${hub}`, JSON.stringify({ key, approval }));
  }, { hub: installed.hub, key: installed.default, approval: installed.products[0].approval });
  await page.reload();
  await page.getByText(/no longer approved or installed/).waitFor();
  approve();
  await button("Approve full access", card).click();
  await button("Use once", card).waitFor();
  assert.equal((await other.request.get(products)).status(), 401);
  assert.equal(await card.getByText("Client preference", { exact: true }).count(), 0);
  await page.getByText(/no longer approved or installed/).waitFor();
  await button("Clear client preference").click();
  await button("Clear client preference").waitFor({ state: "detached" });
  await page.goto(hub.origin);
  await page.locator("#themeStylesheet").waitFor({ state: "attached" });
  await hub.stop();
  await writeFile(join(hub.home, "data/shell/registry-v2.json"), "{");
  assert.equal(JSON.parse(hub.shell("reset")).default, "embedded");
});
