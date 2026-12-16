// Real HTTP, CLI, packaged UI and distributed client. Only the Tailscale
// process is simulated; the fixture has no real identity or network peers.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { readFile, unlink, writeFile } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";
import { pathToFileURL } from "node:url";

const kit = pathToFileURL(join(process.env.ORQELLA_SHELL_KIT, "conformance/fleet.mjs"));
const { daemon, installProducts, machine } = await import(kit);
const { directStatus } = await import(new URL("../admin.js", kit));
const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");

async function fixture(t, automatic) {
  const hub = await machine(t, { serve: true });
  await hub.stop();
  const path = name => join(hub.home, name);
  const config = path("config/config.toml");
  if (automatic) {
    const text = await readFile(config, "utf8");
    assert.match(text, /auto_serve = false/);
    await writeFile(config, text.replace("auto_serve = false", "auto_serve = true"));
  }
  const route = { TCP: { 9443: { HTTPS: true } },
    Web: { "127.0.0.1:9443": { Handlers: { "/": { Proxy: hub.origin } } } } };
  const fake = path("test-tailnet");
  await writeFile(fake, `#!/bin/sh
set -eu
cd "$ORQELLA_HOME"
case "$*" in
  "status --json") echo '{"BackendState":"Running","Self":{"DNSName":"127.0.0.1."},"CertDomains":["127.0.0.1"]}' ;;
  "serve status --json") cat route ;;
  "serve --bg --yes --https=9443 ${hub.origin}") echo enable >> changes; cat dedicated > route ;;
  "serve --yes --https=9443 off") echo disable >> changes; if [ ! -e refuse ]; then echo '{}' > route; fi ;;
  *) echo unexpected >> changes; exit 1 ;;
esac
`);
  const set = data => writeFile(path("route"), JSON.stringify(data));
  await writeFile(path("dedicated"), JSON.stringify(route));
  await writeFile(path("changes"), "");
  await set(automatic ? {} : route);
  await hub.restart();
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage();
  page.setDefaultTimeout(8000);
  await installProducts(hub, page);
  const request = async (endpoint, { method, body }) => {
    const res = await page.request.fetch(hub.origin + endpoint, {
      method, data: body, headers: { "X-Orqella": "1" },
    });
    if (!res.ok()) throw new Error(`HTTP ${res.status()}`);
    return res.json();
  };
  function check(ready) {
    const result = spawnSync(daemon, ["tailnet", "check", "--json", "--require"], {
      timeout: 10000, encoding: "utf8", cwd: hub.home,
      env: { PATH: process.env.PATH, ORQELLA_HOME: hub.home, HOME: path("user"), ORQELLA_TAILSCALE_BIN: fake },
    });
    assert.equal(result.status, ready ? 0 : 1);
    assert.equal(JSON.parse(result.stdout).serve_configured, ready);
  }
  return { page, route, path, set, check, status: action => directStatus({ request }, action),
    changes: () => readFile(path("changes"), "utf8") };
}

test("manual Serve stays in place after disabling Direct from the installed dashboard", async t => {
  const { page, status, changes, check, path, route } = await fixture(t, false);
  assert.equal((await status()).serving, true);
  check(true);
  await page.locator("#products article", { hasText: "io.orqella.shell" }).getByText("Use on this client").click();
  await page.click("[data-view=settings]");
  await page.locator("#tailnetStatusLine", { hasText: "Serving this dashboard" }).waitFor();
  page.once("dialog", dialog => dialog.accept());
  await page.click("#tailnetToggle");
  await page.locator("#tailnetStatusLine", { hasText: "Off" }).waitFor();
  assert.match(await page.innerText("#tailnetHint"), /Remove forwarding in Tailscale/);
  assert.equal((await status()).enabled, false);
  assert.deepEqual(JSON.parse(await readFile(path("route"))), route);
  assert.equal((await status("enable")).serving, true);
  assert.equal(await changes(), "");
});

test("Direct rechecks ownership, preserves shared routes and verifies removal", async t => {
  const { status, changes, check, route, set, path } = await fixture(t, true);
  assert.equal((await status()).serving, true);
  assert.equal(await changes(), "enable\n");
  const other = structuredClone(route);
  other.Web["127.0.0.1:9443"].Handlers["/"].Proxy += "/other";
  const shared = structuredClone(route);
  shared.Web["127.0.0.1:9443"].Handlers["/docs"] = { Text: "another site" };
  for (const conflict of [other, shared]) {
    await set(conflict);
    const state = await status();
    assert.equal(state.running, true);
    assert.equal(state.serve_configured, false);
    assert.equal(state.serving, false);
    assert.match(state.error, /dedicated serve_port/);
    check(false);
    assert.equal((await status("disable")).enabled, false);
    assert.equal((await status("enable")).serving, false);
    assert.equal(await changes(), "enable\n");
    assert.deepEqual(JSON.parse(await readFile(path("route"))), conflict);
  }
  await set([]);
  assert.match((await status("enable")).error, /invalid Tailscale Serve status/);
  assert.equal(await changes(), "enable\n");
  await set(route);
  await writeFile(path("refuse"), "");
  await assert.rejects(status("disable"), /HTTP 500/);
  assert.equal((await status()).serving, true);
  await unlink(path("refuse"));
  assert.equal((await status("disable")).enabled, false);
  assert.deepEqual(JSON.parse(await readFile(path("route"))), {});
  assert.equal(await changes(), "enable\ndisable\ndisable\n");
});
