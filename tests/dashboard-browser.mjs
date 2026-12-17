// Engine smoke checks are separate from the Chromium-only scope of matrix.mjs.
import assert from "node:assert/strict";
import test from "node:test";
import { machine } from "../shell-kit/conformance/fleet.mjs";
import { pairingRecovery } from "./dashboard-pairing.mjs";

const engine = process.env.ORQELLA_TEST_BROWSER;
assert.ok(["chromium", "firefox", "webkit"].includes(engine), "Set ORQELLA_TEST_BROWSER");
const browserType = (await import(process.env.PLAYWRIGHT_MODULE || "playwright"))[engine];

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
  await t.test("manual pairing: blocked access, storage warnings and confirmed retry",
    t => pairingRecovery(t, browser, process.env.ORQELLA_OFFICIAL_PACKAGE));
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
        await hub.unlock(page, `/__orqella/recovery?moduleOrigins=${Number(canonical)}`, canonical);
        const card = page.locator("article", { hasText: id });
        await card.getByRole("button", { name: "Use once", exact: true }).press("Enter");
        await page.waitForFunction(id => window.OrqellaShell?.descriptor.product.id === id, id);
        if (id === "io.orqella.shell") await page.locator('[data-module="sample"]').first().click();
        else {
          await page.getByRole("button", { name: "Modules", exact: true }).click();
          await page.getByRole("button", { name: "page", exact: true }).click();
        }
        const frame = page.frameLocator(id === "io.orqella.shell" ? "#moduleFrame" : "article.expanded iframe");
        const body = frame.getByText("local:page:sample:1.0.0");
        await body.waitFor();
        const isolated = await body.evaluate(() => !!window.__ORQELLA_MODULE_ORIGIN);
        assert.equal(isolated, canonical);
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
