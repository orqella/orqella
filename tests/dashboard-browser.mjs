// Engine smoke checks are separate from the Chromium-only scope of matrix.mjs.
import assert from "node:assert/strict";
import test from "node:test";
import { machine } from "../shell-kit/conformance/fleet.mjs";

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
          return message.color === panel.color && panel.color !== panel.backgroundColor &&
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
