// Engine smoke checks are separate from the Chromium-only scope of matrix.mjs.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import { machine } from "../shell-kit/conformance/fleet.mjs";
import { discoveryPrivacy, openProbe, pairingRecovery } from "./dashboard-pairing.mjs";

const engine = process.env.ORQELLA_TEST_BROWSER;
assert.ok(["chromium", "firefox", "webkit"].includes(engine), "Set ORQELLA_TEST_BROWSER");
const browserType = (await import(process.env.PLAYWRIGHT_MODULE || "playwright"))[engine];

test(`${engine}: Desktop offline action and same-name hubs at high zoom`, async t => {
  const browser = await browserType.launch({ executablePath: engine === "chromium" ? process.env.CHROMIUM_PATH : undefined });
  t.after(() => browser.close());
  // CSS viewport of the minimum 880x600 Desktop window at 200% zoom.
  const page = await browser.newPage({ viewport: { width: 440, height: 300 } });
  page.setDefaultTimeout(5000);
  const client = path => readFile(new URL(`../client/${path}`, import.meta.url), "utf8");
  const adapter = await client("crates/orqella-desktop-gateway/src/adapter.js");
  // Global dashboard styles must not hide the only visible native escape.
  const origin = "http://desktop.test";
  await page.route(origin + "/", route => route.fulfill({
    contentType: "text/html", status: 503,
    body: `<!doctype html><style>body > div:empty, aside, button { display:none !important }</style>
      <script data-offline>${adapter.replace("__LOCAL_SERVICE__", "yes")}</script><body>Disconnected</body>`,
  }));
  await page.goto(origin + "/");
  const open = page.getByRole("button", { name: "Open Desktop Settings" });
  await open.waitFor();
  assert.ok(await open.evaluate(el => el.getBoundingClientRect().height >= 44));

  // Render the shipped Settings page with only the native commands stubbed.
  await page.addInitScript(() => {
    window.__TAURI__ = { core: { async invoke(command, args) {
      (window.invocations ??= []).push(command);
      if (command === "desktop_status") return {
        mode: "local", shell_url: location.search === "?connected" ? "http://desktop.test" : null,
        has_dashboard: Boolean(location.search),
      };
      if (command === "updater_configured") return true;
      if (command === "check_updates") return { version: "1.0.0" };
      if (command === "connect_local") throw new Error("Unavailable: " + "W".repeat(512));
      if (command === "saved_hubs") return ["first", "second"].map(id => ({
        id, name: "W".repeat(128), tailnet_url: `https://${id}.test:9443`,
        tailnet_node_id: id, has_tailnet_token: true,
      }));
      if (command === "connect_tailnet_machine") window.selected = args.targetId;
    } } };
  });
  const settings = await client("desktop/ui/settings.html");
  await page.route(origin + "/settings*", route => route.fulfill({ contentType: "text/html", body: settings }));
  await page.goto(origin + "/settings");
  const retry = page.getByRole("button", { name: "Reconnect local service" });
  await retry.press("Enter");
  await page.getByRole("alert").filter({ hasText: "Unavailable:" }).waitFor();
  assert.ok(await retry.evaluate(el => document.activeElement === el &&
    document.getElementById(el.getAttribute("aria-describedby"))?.textContent.startsWith("Unavailable:")));
  for (const colorScheme of ["light", "dark"]) {
    await page.emulateMedia({ colorScheme });
    const ratios = await page.evaluate(() => {
      function light(rgb) {
        const [r, g, b] = rgb.match(/\d+/g).map(n => Number(n) / 255)
          .map(c => c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
        return 0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05;
      }
      const panel = getComputedStyle(document.querySelector("#localSection"));
      return ["#local", "#localDetail", "#localError"].map(selector => {
        const style = getComputedStyle(document.querySelector(selector));
        const ratio = light(style.color) / light(selector === "#local" ? style.backgroundColor : panel.backgroundColor);
        return Math.max(ratio, 1 / ratio);
      });
    });
    assert.ok(ratios.every(value => value >= 4.5), `${colorScheme}: ${ratios}`);
  }
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  await page.getByRole("button", { name: /Connect.*second\.test/ }).press("Enter");
  assert.equal(await page.evaluate(() => window.selected), "second");
  await page.goto(origin + "/settings?connected");
  await page.getByRole("heading", { name:"Desktop settings" }).waitFor();
  const remote = page.getByRole("button", { name: /Connect.*second\.test/ });
  await remote.click();
  assert.match(await page.locator("#leave").innerText(), /second\.test.*Unsaved drafts/s);
  await page.keyboard.press("Escape");
  assert.equal(await page.evaluate(() => window.selected), undefined);
  await remote.click();
  await page.getByRole("button", {name:"Leave dashboard"}).click();
  await page.waitForFunction(() => window.selected === "second");

  // A paused page can have unsent work even without a usable shell URL.
  await page.goto(origin + "/settings?paused");
  await page.getByRole("heading", { name: "Desktop settings" }).waitFor();
  await page.locator("#updates").click();
  for (const control of [retry, page.locator("#disconnect"), page.locator("#installUpdate")]) {
    await control.press("Enter");
    const stay = page.getByRole("button", { name: "Stay", exact: true });
    await stay.waitFor();
    assert.ok(await stay.evaluate(el => document.activeElement === el));
    await stay.press("Enter");
    await stay.waitFor({ state: "hidden" });
    assert.ok(await control.evaluate(el => document.activeElement === el));
  }
  await page.keyboard.press("Escape");
  await page.waitForFunction(() => window.invocations.includes("close_settings"));
  assert.deepEqual(await page.evaluate(() => window.invocations.filter(command =>
    ["connect_local", "disconnect_session", "install_update", "close_settings"].includes(command))),
    ["close_settings"]);
});

test(`${engine}: both packaged dashboards, module focus and embedded recovery`, { timeout: 120000 }, async t => {
  const hub = await machine(t);
  const products = [["io.orqella.shell", process.env.ORQELLA_OFFICIAL_PACKAGE],
    ["io.orqella.examples.atlas", process.env.ORQELLA_ATLAS_PACKAGE]];
  for (const [id, archive] of products) {
    assert.ok(archive, `Missing test package for ${id}`);
    const { manifest, digest } = JSON.parse(hub.shell("install", archive));
    assert.equal(manifest.product.id, id);
    const proof = manifest.connect_report ? ["--reviewed-connect", manifest.connect_report.tree_sha256] : [];
    assert.ok(JSON.parse(hub.shell("install", archive, "--approve", digest, ...proof)).installed);
  }
  const revision = JSON.parse(hub.shell("list")).revision;
  const browser = await browserType.launch({ executablePath: engine === "chromium" ? process.env.CHROMIUM_PATH : undefined });
  t.after(() => browser.close());
  t.diagnostic(`${engine} ${browser.version()}`);
  await t.test("module discovery: private routes, outage, restart and denied access",
    t => discoveryPrivacy(t, browser, products));
  await t.test("manual pairing: blocked access, storage warnings and confirmed retry",
    t => pairingRecovery(t, browser, process.env.ORQELLA_OFFICIAL_PACKAGE));
  // The larger official archive can still be uploading when the hub rejects
  // the stale approval. Require the actual 401 for both package sizes.
  for (const [id, archive] of products) await t.test(`recovery: retire ${id} review after sign-in changes`, async t => {
    const fresh = await machine(t);
    const profile = await browser.newContext();
    t.after(() => profile.close());
    profile.setDefaultTimeout(8000);
    const page = await profile.newPage();
    const path = "/__orqella/recovery?module=sample";
    const status = fresh.origin + "/__orqella/session";
    const revision = async () => (await (await profile.request.get(status)).json()).session_revision;
    await fresh.unlock(page, path);
    await page.locator("#install summary").first().click();
    const original = await revision();
    const before = JSON.parse(fresh.shell("list")).revision;
    const picker = page.locator("#install input");
    const approve = page.getByRole("button", { name: "Approve and install" });
    const uploads = [];
    page.on("request", request => {
      if (request.url().endsWith("/shell/package")) uploads.push(request.headers());
    });
    page.on("requestfailed", request => {
      if (request.url().endsWith("/shell/package")) t.diagnostic(`Upload failed: ${request.failure()?.errorText}`);
    });
    await picker.setInputFiles(archive);
    await approve.waitFor();
    const trust = page.getByRole("checkbox", { name: /reviewed this unsigned report/ });
    if (await trust.count()) await trust.check();
    await page.locator("#publisher summary").first().click();
    await page.locator("[name=product]").fill("org.example.pending");
    const focus = () => page.evaluate(() => window.dispatchEvent(new Event("focus")));
    const offline = route => route.abort();
    await page.route(status, offline);
    await focus();
    await page.getByText(/Recovery paused/).waitFor();
    assert.ok(await approve.isHidden());
    await page.unroute(status, offline);
    await focus();
    await approve.waitFor();
    assert.equal(await page.locator("[name=product]").inputValue(), "org.example.pending");
    assert.equal(uploads.length, 1);
    assert.equal(uploads[0]["x-orqella-session-revision"], original);

    // Confirm in the foreground and hold the actual upload. Opening a second
    // tab first can suppress the dialog or lock the review before any POST.
    // The replacement cookie must not authorize this already queued write.
    const endpoint = fresh.origin + "/api/v1/shell/package";
    const release = Promise.withResolvers();
    await page.route(endpoint, async route => {
      await release.promise;
      await route.continue();
    }, { times: 1 });
    page.once("dialog", dialog => dialog.accept());
    await Promise.all([page.waitForRequest(endpoint), approve.press("Enter")]);
    const other = await profile.newPage();
    await fresh.restart();
    await fresh.unlock(other, path);
    await other.locator("#install").waitFor();
    assert.notEqual(await revision(), original);
    const rejected = page.waitForResponse(endpoint);
    release.resolve();
    const response = await rejected;
    assert.equal(response.status(), 401);
    assert.equal(response.headers()["x-orqella-error"], "session_changed");
    assert.equal(uploads.length, 2);
    assert.equal(uploads[1]["x-orqella-session-revision"], original);
    assert.ok(uploads[1]["x-orqella-approve"]);
    await page.locator("#status:focus", { hasText: /sign-in changed/ }).waitFor();
    assert.equal(await page.locator("article, input, button, #review, #signed").count(), 0);
    assert.equal(JSON.parse(fresh.shell("list")).revision, before);
    await page.getByRole("link", { name: "Reopen recovery" }).click();
    await page.locator("#install").waitFor();
    assert.equal(page.url(), fresh.origin + path);
    assert.equal(await picker.inputValue(), "");
    assert.equal(await page.locator("[name=product]").inputValue(), "");
    assert.equal(await approve.count(), 0);
    assert.equal(uploads.length, 2);
    assert.ok(await other.locator("#publisher").isVisible());
  });
  await t.test("recovery: a sign-in change during confirmation cannot change the hub default", async t => {
    const profile = await browser.newContext();
    t.after(() => profile.close());
    profile.setDefaultTimeout(8000);
    const page = await profile.newPage();
    const other = await profile.newPage();
    const path = "/__orqella/recovery";
    await hub.unlock(page, path);
    const atlas = page.getByRole("article", { name: /Atlas/ });
    const select = atlas.getByRole("button", { name: "Make hub default" });
    await select.waitFor();
    // Hold the confirmed write before it reaches the server. Even if
    // the shared cookie changes while queued, the original revision must
    // be checked by the daemon, independently of the registry revision.
    const endpoint = hub.origin + "/api/v1/shell/products";
    const held = Promise.withResolvers();
    await page.route(endpoint, route => held.resolve(route), { times: 1 });
    page.once("dialog", dialog => dialog.accept());
    await select.press("Enter");
    const route = await held.promise;
    assert.equal(route.request().postDataJSON().change.action, "select");
    await hub.restart();
    await hub.unlock(other, path);
    await other.locator("#install").waitFor();
    const rejected = page.waitForResponse(endpoint);
    await route.continue();
    assert.equal((await rejected).status(), 401);
    await page.getByRole("link", { name: "Reopen recovery" }).waitFor();
    assert.equal(JSON.parse(hub.shell("list")).revision, revision);
    await profile.clearCookies();
    await other.evaluate(() => window.dispatchEvent(new Event("focus")));
    await other.locator("#status", { hasText: /expired/ }).waitFor();
    assert.equal(await other.locator("article, input, button").count(), 0);
  });
  await t.test("recovery: long product names stay operable across rotation and cancelled confirmation", async t => {
    const fresh = await machine(t);
    const name = "W".repeat(128);
    fresh.shell("init", "wide", "--id", "org.example.wide", "--name", name);
    fresh.shell("pack", "wide");
    const archive = "wide/dist/orqella-shell-0.1.0.tar.gz";
    const { digest } = JSON.parse(fresh.shell("install", archive));
    fresh.shell("install", archive, "--approve", digest);
    const registry = () => JSON.parse(fresh.shell("list"));
    const before = registry();
    const page = await browser.newPage({ viewport: { width: 320, height: 640 }, reducedMotion: "reduce" });
    t.after(() => page.close());
    page.setDefaultTimeout(8000);
    await fresh.unlock(page, "/__orqella/recovery");
    const card = page.getByRole("article", { name: `${name} 0.1.0`, exact: true });
    const pin = card.getByRole("button", { name: "Pin version" });
    await pin.waitFor();
    await page.addStyleTag({ content: ":root { font-size: 200% }" });
    for (const [width, height] of [[320, 640], [640, 320]]) {
      await page.setViewportSize({ width, height });
      assert.ok(await card.evaluate(el => document.documentElement.scrollWidth <= innerWidth &&
        [...el.querySelectorAll("button, h2")].every(item => item.scrollWidth <= item.clientWidth + 1 &&
          item.getBoundingClientRect().height >= 44)), "Heading and actions must fit without clipping");
    }
    page.once("dialog", dialog => dialog.dismiss());
    await pin.press("Enter");
    await card.locator("button:focus").waitFor();
    assert.ok(await pin.evaluate(el => document.activeElement === el));
    assert.equal(registry().revision, before.revision);
    page.once("dialog", dialog => dialog.accept());
    await page.keyboard.press("Enter");
    await card.getByRole("button", { name: "Unpin" }).waitFor();
    await card.locator("h2:focus").waitFor();
    assert.ok(registry().products[0].pinned);
    assert.equal(registry().default, before.default);
  });
  await t.test("recovery: keyboard access after a delayed error and installation at double text size", async t => {
    const fresh = await machine(t);
    const page = await browser.newPage({ viewport: { width: 320, height: 640 }, reducedMotion: "reduce" });
    t.after(() => page.close());
    page.setDefaultTimeout(8000);
    await fresh.unlock(page, "/__orqella/recovery");
    await page.getByRole("status").filter({ hasText: "Hub:" }).waitFor();
    await page.addStyleTag({ content: ":root { font-size: 200% }" });
    const fits = () => page.evaluate(() => document.documentElement.scrollWidth <= innerWidth);
    await page.getByText("Install a local shell", { exact: true }).press("Enter");
    const picker = page.getByLabel("Shell archive (.tar.gz)");
    const review = Promise.withResolvers();
    await page.route("**/api/v1/shell/package", route => review.resolve(route), { times: 1 });
    await picker.setInputFiles(products[1][1]);
    const request = await review.promise;
    assert.equal(await page.getByRole("button", { name: "Approve and install" }).count(), 0);
    const error = "Archive unavailable: " + "a".repeat(512);
    await request.fulfill({ status: 503, body: error });
    const alert = page.getByRole("alert").filter({ hasText: error });
    await alert.waitFor();
    assert.ok(await alert.evaluate(el => el === document.activeElement));
    assert.ok(await fits(), "Long error must reflow");
    await page.keyboard.press("Shift+Tab");
    assert.ok(await page.getByRole("link", { name: "Return to dashboard" }).evaluate(el => el === document.activeElement));
    await picker.setInputFiles([]);
    await picker.setInputFiles(products[1][1]);
    const trust = page.getByRole("checkbox", { name: /reviewed this unsigned report/ });
    // The hosted fixture also exercises an archive with no Connect report.
    const install = page.getByRole("button", { name: "Approve and install" });
    await install.waitFor();
    if (await trust.count()) await trust.press("Space");
    page.once("dialog", dialog => dialog.accept());
    await install.press("Enter");
    const card = page.getByRole("article", { name: /Atlas/ });
    await card.locator("h2:focus").waitFor();
    assert.ok(await fits(), "Installed dashboard must reflow");
    assert.equal(JSON.parse(fresh.shell("list")).default, "embedded");
  });
  await t.test("incompatible bridge stops before routing or product startup; restoring it preserves the selection", async t => {
    const page = await browser.newPage();
    t.after(() => page.close());
    page.setDefaultTimeout(7000);
    await page.addInitScript(() => {
      if (window !== top) return;
      Object.defineProperty(window, "OrqellaClient", { value: Object.freeze({
        version: sessionStorage.incompatible ? 2 : 1, client: "desktop",
        documentUrl(path) {
          if (this.version !== 1) {
            sessionStorage.misrouted = "yes";
            throw new Error("Unknown transport");
          }
          return path;
        },
      }) });
      window.addEventListener("orqella:shell-ready", () => { window.started = true; });
    });
    await hub.unlock(page, "/__orqella/recovery");
    const atlas = page.locator("article", { hasText: "io.orqella.examples.atlas" });
    await atlas.getByRole("button", { name: "Use on this client" }).click();
    await page.waitForFunction(() => window.started && window.OrqellaShell?.descriptor.product.id === "io.orqella.examples.atlas");
    const item = JSON.parse(hub.shell("list")).products.find(p => p.releases[0].product.id === "io.orqella.examples.atlas");
    await page.evaluate(() => { sessionStorage.incompatible = "yes"; });
    for (const path of ["/", `/__orqella/ui/${item.key}~${revision}`, "/__orqella/ui/embedded", "/__orqella/recovery"]) {
      t.diagnostic(`Unsupported adapter on ${path.startsWith("/__orqella/ui/") && !path.endsWith("embedded") ? "installed" : path}`);
      await page.goto(hub.origin + path + "?bridge=probe#orqella_native=fixture", { waitUntil: "commit" });
      await page.getByRole("alert").filter({ hasText: "Update or restore the client" }).waitFor();
      assert.ok(await page.evaluate(() => !window.started && !window.OrqellaShell && !sessionStorage.misrouted && !location.hash));
    }
    await page.evaluate(() => { delete sessionStorage.incompatible; });
    await page.goto(hub.origin + "/", { waitUntil: "commit" });
    await page.waitForFunction(() => window.started && window.OrqellaShell?.descriptor.product.id === "io.orqella.examples.atlas");
    assert.equal(JSON.parse(hub.shell("list")).revision, revision);
  });
  for (const [id] of products) {
    for (const canonical of [false, true]) {
      await t.test(`${id}: ${canonical ? "canonical" : "IP, blocked storage and no worker"}`, async t => {
        const page = await browser.newPage({ reducedMotion: "reduce", viewport: { width: 1024, height: 720 } });
        t.after(() => page.close());
        page.setDefaultTimeout(7000);
        if (!canonical) await page.addInitScript(() => {
          delete Navigator.prototype.serviceWorker;
          for (const key of ["localStorage", "sessionStorage"]) {
            Object.defineProperty(window, key, { get() { throw new DOMException("Blocked", "SecurityError"); } });
          }
        });
        const { frame, body } = await openProbe(hub, page, id, canonical);
        await body.evaluate(el => el.after(document.createElement("input")));
        const field = frame.locator("input");
        await field.focus();
        await page.keyboard.type("keep");
        assert.equal(await field.inputValue(), "keep");
        const dialog = page.getByRole("dialog", { name: "Open dashboard recovery?" });
        // A product's global modal reset or muted text must not obscure a
        // daemon prompt. Include dark OS colours and a narrow viewport.
        await page.addStyleTag({ content: `
          dialog, body > div:empty { display: none !important }
          p { color: transparent !important }
        ` });
        await page.emulateMedia({ colorScheme: canonical ? "dark" : "light" });
        await page.keyboard.press("Control+Shift+Period");
        await dialog.waitFor();
        assert.ok(await dialog.evaluate(el => {
          const message = getComputedStyle(el.querySelector("p"));
          const panel = getComputedStyle(el);
          const luminance = color => {
            const [r, g, b] = color.match(/[\d.]+/g).slice(0, 3).map(n => Number(n) / 255)
              .map(c => c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
            return 0.2126 * r + 0.7152 * g + 0.0722 * b;
          };
          const text = luminance(message.color), background = luminance(panel.backgroundColor);
          const contrast = (Math.max(text, background) + 0.05) / (Math.min(text, background) + 0.05);
          return message.color === panel.color && contrast >= 4.5 &&
            el.querySelector("p").id === el.getAttribute("aria-describedby") &&
            el.querySelector("button").getBoundingClientRect().height >= 44;
        }));
        await dialog.getByRole("button", { name: "Cancel" }).press("Enter");
        assert.equal(await frame.locator("input:focus").inputValue(), "keep");
        await page.keyboard.type(" editing");
        assert.equal(await field.inputValue(), "keep editing");
        await page.keyboard.press("Control+Shift+Period");
        await dialog.waitFor();
        await page.setViewportSize({ width: 320, height: 640 });
        assert.ok(await dialog.evaluate(el => el.scrollWidth <= el.clientWidth && el.getBoundingClientRect().width <= innerWidth));
        await dialog.getByRole("button", { name: "Open recovery" }).press("Enter");
        const escape = page.getByRole("link", { name: "Open official UI once" });
        await escape.waitFor();
        assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth));
        await escape.press("Enter");
        await page.waitForFunction(() => window.OrqellaShell?.installation === "official" &&
          OrqellaShell.generation === null && !location.hash.includes("orqella_bootstrap"));
        await page.locator("[data-view=settings]").first().waitFor({ state: "attached" });
        assert.equal(JSON.parse(hub.shell("list")).revision, revision);
      });
    }
  }
});
