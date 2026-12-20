import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { chromium } from "playwright";

assert.equal(process.env.RUNNER_OS, "Windows");
assert.equal(process.env.GITHUB_REF, "refs/heads/verify/focus-windows-pair");
const home = join(process.env.RUNNER_TEMP, "focus-pair");
const env = { ...process.env, ORQELLA_HOME: home };
const cli = "target/release/orqella.exe";
const run = (...args) => execFileSync(cli, args, { env, encoding: "utf8" });
assert.match(run("--version"), /0\.27\.3/);
mkdirSync(join(home, "config"), { recursive: true });
writeFileSync(join(home, "config/config.toml"), `config_version = 3
machine_id = "desktop-test"
[tailnet]
enabled = false
auto_serve = false
fleet = false
[shell]
auto_check = false
auto_apply = false
[onboarding]
completed = true
`);
for (const [id, version] of [["io.orqella.shell", "0.8.5"], ["io.orqella.focus", "0.1.0"], ["io.orqella.examples.atlas", "0.1.7"]]) {
  const args = ["shell", "install", `orqella-shell-${version}.tar.gz`, "--activate"];
  const { digest, manifest } = JSON.parse(run(...args));
  assert.equal(manifest.product.id, id);
  assert.equal(JSON.parse(run(...args, "--approve", digest, "--reviewed-connect", manifest.connect_report.tree_sha256)).installed, true);
}
const hub = spawn(cli, ["serve"], { env, stdio: "ignore" });
let app, browser;
async function ready(url) {
  const until = Date.now() + 45000;
  while (Date.now() < until) {
    if (await fetch(url).then(r => r.ok, () => false)) return;
    await delay(300);
  }
  throw Error(`No response from ${url}`);
}
try {
  await ready("http://127.0.0.1:9477/healthz");
  const desktop = join(env.LOCALAPPDATA, "Orqella Desktop/orqella-desktop.exe");
  app = spawn(desktop, [], { env: { ...env,
    WEBVIEW2_USER_DATA_FOLDER: join(home, "webview"),
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: "--remote-debugging-port=19222"
  } });
  const endpoint = "http://127.0.0.1:19222";
  await ready(endpoint + "/json/version");
  browser = await chromium.connectOverCDP(endpoint);
  const context = browser.contexts()[0];
  const page = context.pages()[0] ?? await context.waitForEvent("page", { timeout: 30000 });
  page.setDefaultTimeout(30000);
  await page.getByRole("button", { name: "Cards", exact: true }).first().waitFor();
  assert.equal(await page.evaluate(() => window.OrqellaClient.client), "desktop");
  console.log("Atlas dashboard loaded on Windows Desktop");
  await page.getByRole("link", { name: "Shells and recovery" }).click();
  const once = version => page.locator("article").filter({ hasText: version })
    .getByRole("button", { name: "Use once", exact: true }).click();
  await once("0.8.5");
  await page.locator("[data-view=settings]:visible").first().waitFor();
  console.log("Installed official dashboard loaded");
  await page.locator("[data-view=settings]:visible").first().click();
  await page.locator("a[href*='/__orqella/recovery']:visible").first().click();
  await once("io.orqella.focus");
  await page.locator("#switcher[open]").waitFor();
  console.log("Focus picker loaded");
  await page.goto(new URL("/__orqella/recovery", page.url()).href);
  await page.getByRole("link", { name: "Open official UI once" }).click();
  await page.locator("[data-view=settings]:visible").first().waitFor();
  console.log("Embedded official UI recovered from loopback");
} finally {
  await browser?.close();
  app?.kill();
  hub.kill();
}
assert.equal(JSON.parse(run("shell", "reset")).default, "embedded");
console.log("Offline reset passed with daemon stopped");
