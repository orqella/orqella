import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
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
const sample = join(home, "sample");
mkdirSync(sample);
writeFileSync(join(sample, "module.toml"), `schema=1
id="sample"
name="Sample"
api_version="1"
version="1.0.0"
entry="index.html"
permissions=["storage"]
`);
writeFileSync(join(sample, "index.html"), `<!doctype html><p>Signed Desktop test</p><script>
window.orqella.ready(async context => {
  await window.orqella.call("storage.set", {key:"receipt", value:context.client + ":" + context.surface});
  document.body.dataset.stage = "saved";
});
</script>`);
run("module", "install", sample);
const hub = spawn(cli, ["serve"], { env, stdio: "ignore" });
let app, browser;
function diagnose() {
  try {
    const log = readFileSync(join(env.LOCALAPPDATA, "io.orqella.desktop/logs/orqella.log"), "utf8");
    console.log("Desktop startup", log.split("\n").filter(l => /navigation|session|gateway|daemon|settings|origins|onboarding|ERROR|WARN/.test(l))
      .map(l => l.split(/[?#]/)[0].slice(0,180)).slice(-10));
  } catch { console.log("No Desktop log"); }
  console.log(execFileSync("powershell.exe", ["-NoProfile","-Command",
    "Get-Process orqella-desktop,msedge,msedgewebview2 -ErrorAction SilentlyContinue | Group-Object ProcessName | Select-Object Name,Count; Get-Process orqella-desktop | Select-Object Responding,MainWindowTitle | Format-List"], { encoding: "utf8" }));
}
setTimeout(() => {
  console.error("Native test exceeded 150 seconds");
  diagnose();
  app?.kill();
  hub.kill();
  process.exit(1);
}, 150000).unref();
async function ready(url) {
  const until = Date.now() + 45000;
  while (Date.now() < until) {
    if (await fetch(url, {signal: AbortSignal.timeout(2000)}).then(r => r.ok, () => false)) return;
    await delay(300);
  }
  throw Error(`No response from ${url}`);
}
try {
  await ready("http://127.0.0.1:9477/healthz");
  console.log("Hub ready");
  const desktop = join(env.LOCALAPPDATA, "Orqella Desktop/orqella-desktop.exe");
  console.log("Running installed signed Desktop");
  app = spawn(desktop, [], { stdio: "ignore", env: { ...env,
    RUST_LOG: "orqella_desktop_lib=info,orqella_desktop_gateway=info",
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: "--remote-debugging-port=19222"
  } });
  await ready("http://127.0.0.1:19477/healthz");
  console.log("Native gateway ready");
  const endpoint = "http://127.0.0.1:19222";
  await ready(endpoint + "/json/version");
  console.log("WebView2 ready");
  // Wait until the native launch navigation completes before attaching.
  const deadline = Date.now() + 45000;
  let previous;
  while (Date.now() < deadline) {
    const targets = await fetch(endpoint + "/json/list", {signal: AbortSignal.timeout(8000)}).then(r => r.json()).catch(() => []);
    const labels = targets.filter(t => t.type === "page").map(t => [new URL(t.url).origin, t.title.split(/[?#]/)[0].slice(0,50)]);
    if (JSON.stringify(labels) !== previous) console.log("Page targets", labels);
    previous = JSON.stringify(labels);
    if (labels.some(([origin, name]) => origin.startsWith("http://127.0.0.1:") && name === "Atlas")) break;
    await delay(1000);
  }
  browser = await chromium.connectOverCDP(endpoint, {timeout: 15000});
  const pages = browser.contexts().flatMap(context => context.pages());
  console.log("Connected", pages.map(p => new URL(p.url()).origin));
  const page = pages.find(p => p.url().startsWith("http://127.0.0.1:"));
  assert.ok(page, "Atlas did not reach the Desktop gateway");
  page.setDefaultTimeout(30000);
  await page.getByRole("button", { name: "Cards", exact: true }).first().waitFor();
  assert.equal(await page.evaluate(() => window.OrqellaClient.client), "desktop");
  console.log("Atlas dashboard loaded on Windows Desktop");
  diagnose();
  await page.locator("header summary").click();
  await page.getByRole("button", { name: "Desktop settings" }).click();
  await page.locator("#close:visible").waitFor();
  assert.equal(page.url(), "http://tauri.localhost/settings.html");
  await page.locator("#close").click();
  await page.getByRole("button", { name: "Cards", exact: true }).first().waitFor();
  console.log("Native settings round trip passed");
  execFileSync("powershell.exe", ["-NoProfile", "-Command", `
    if ((Get-NetTCPConnection -State Listen -LocalPort 19477 -LocalAddress 127.0.0.1).OwningProcess -ne ${app.pid}) { throw "Unexpected gateway owner" }
    if (Get-CimInstance Win32_Process -Filter "Name='msedge.exe'" | Where-Object { $_.CommandLine -match 'http://tauri\\.localhost/' }) { throw "Bundled page was opened externally" }
  `]);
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
  await page.locator("#switcher a[href*='/__orqella/recovery']").click();
  await page.locator("#products article").first().waitFor();
  await page.getByRole("link", { name: "Open official UI once" }).click();
  await page.locator("[data-view=settings]:visible").first().waitFor();
  console.log("Embedded official UI recovered from loopback");
  page.once("dialog", d => d.accept());
  spawn(desktop, ["orqella://module/sample?hub=desktop-test"], {stdio:"ignore", env});
  await page.frameLocator("main iframe").locator('body[data-stage="saved"]').waitFor();
  assert.equal(await page.evaluate(() => window.OrqellaShell.descriptor.product.id), "io.orqella.focus");
  assert.equal(new URL(page.url()).search, "");
  assert.equal(JSON.parse(readFileSync(join(home, "data/module-data/sample.json"), "utf8")).receipt, "desktop:page");
  console.log("Desktop Focus deep link and module storage passed");
} catch (error) {
  console.error("Check failed", error.name, error.message.split(/[?#]/)[0].slice(0,175));
  diagnose();
  console.log("Process exits", app?.exitCode, hub.exitCode);
  for (const p of browser?.contexts().flatMap(c => c.pages()) ?? []) {
    console.log("WebView state", await p.evaluate(() => ({
      origin: location.origin, title: document.title, adapter: window.OrqellaClient?.client,
      state: document.readyState, heading: document.querySelector("h1")?.textContent,
      buttons: [...document.querySelectorAll("button")].slice(0,12).map(b => b.id || b.textContent.slice(0,32)),
      status: document.querySelector("[role=status],#status")?.textContent.slice(0,160)
    })).catch(() => "closed"));
  }
  throw error;
} finally {
  app?.kill();
  hub.kill();
  await browser?.close().catch(() => {});
}
assert.equal(JSON.parse(run("shell", "reset")).default, "embedded");
console.log("Offline reset passed with daemon stopped");
