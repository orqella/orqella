// Candidate checks use only the distributed contracts, CLI, HTTP and public
// browser behavior. No candidate scripts are imported into the test process.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createReadStream, existsSync } from "node:fs";
import { readFile, stat } from "node:fs/promises";
import { join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { observeWire, trafficRecorder } from "./traffic.mjs";
import { verifyConnect } from "./connect.mjs";

async function digest(file) {
  const hash = createHash("sha256");
  for await (const chunk of createReadStream(file)) hash.update(chunk);
  return hash.digest("hex");
}

// Optional JSON navigation steps, not arbitrary Node callbacks. Assertions
// and the expected target, version and grants always belong to the runner.
async function navigate(page, steps = []) {
  assert.ok(Array.isArray(steps) && steps.length <= 12);
  for (const step of steps) {
    if (typeof step.fill === "string" && typeof step.value === "string") await page.locator(step.fill).fill(step.value);
    else if (typeof step.check === "string") await page.locator(step.check).check();
    else if (typeof step.button === "string") await page.getByRole("button", { name: step.button, exact: true }).click();
    else if (typeof step.click === "string") await page.locator(step.click).click();
    else if (typeof step.select === "string" && typeof step.value === "string") {
      await page.locator(step.select).selectOption(step.value);
    } else assert.fail();
  }
}

async function simulate(page, client) {
  await page.addInitScript(client => {
    if (window !== top) return;
    const frames = new Map();
    const mobile = client === "android" || client === "ios";
    const appOrigin = `http://demo.orqella.localhost:${location.port}`;
    let closeApp;
    window.OrqellaClient = Object.freeze({
      version: 1, client, requireIsolation: true, moduleOriginSuffix: ".modules.orqella.localhost",
      resolveApp({ mount, host, node }, signal) {
        signal.throwIfAborted();
        if (mount !== "demo" || host !== "demo.orqella.localhost" || node !== "local") throw new Error("Unexpected app");
        return appOrigin;
      },
      // Simulate mobile's asynchronous, request-bound load acknowledgement
      // with actual navigations through the disposable app proxy.
      ...mobile && {
        verifiedHandoff: true,
        async openApp({ handoff, url }, signal, onClose, confirm) {
          if (closeApp || new URL(handoff).origin !== appOrigin || new URL(url).origin !== appOrigin) return false;
          const load = (src, hidden) => new Promise((resolve, reject) => {
            signal.throwIfAborted();
            const frame = document.createElement("iframe");
            frame.hidden = hidden;
            frame.referrerPolicy = "no-referrer";
            frame.onload = () => resolve(frame);
            signal.addEventListener("abort", () => { frame.remove(); reject(signal.reason); }, { once: true });
            frame.src = src;
            document.body.append(frame);
          });
          const login = await load(handoff, true);
          login.remove();
          if (signal.aborted || !await confirm()) return false;
          const app = await load(url, false);
          signal.throwIfAborted();
          closeApp = () => { app.remove(); onClose(); };
          signal.addEventListener("abort", () => { closeApp = undefined; }, { once: true });
          return true;
        },
      },
      registerFrame({ frame, origin, kind }) {
        if (!frame.isConnected || frames.has(frame) || !(kind === "module" ? new URL(frame.src).origin === origin :
            kind === "app" && !mobile && origin === appOrigin)) throw new Error("Invalid frame registration");
        frames.set(frame, origin);
        return () => frames.delete(frame);
      },
    });
    window.probeCloseApp = () => closeApp();
    window.probeAppCount = () => [...frames.values()].filter(origin => origin === appOrigin).length + Number(!!closeApp);
    window.probeRegistered = frame => frames.get(frame) === new URL(frame.src).origin;
  }, client);
}

async function probe(page, target, surface, client) {
  const peer = target === "peer";
  const text = `local:${surface}:sample:${peer ? "2" : "1"}.0.0`;
  const deadline = performance.now() + 8000;
  while (performance.now() < deadline) {
    for (const frame of page.mainFrame().childFrames()) {
      const line = frame.getByText(text, { exact: true });
      if (!await line.isVisible().catch(() => false)) continue;
      const owner = await frame.frameElement();
      assert.ok(await owner.isVisible());
      if (client !== "browser") {
        assert.match(new URL(frame.url()).hostname, /^m-[0-9a-f]{16}-[0-9a-f]{24}\.modules\.orqella\.localhost$/);
        assert.equal(await owner.evaluate(frame => window.probeRegistered(frame)), true);
      }
      const valid = await line.evaluate(async (element, expected) => {
        const api = window.orqella;
        const ctx = api.context;
        if (ctx.module.id !== "sample" || ctx.surface !== expected.surface || ctx.client !== expected.client ||
            (ctx.module.remote_node ?? "local") !== expected.target || ctx.node.id !== "local" ||
            ctx.nodes.length !== 1 || ctx.nodes[0].id !== "local" || ctx.module.granted_permissions.length ||
            ["ws_token", "grant_ids", "instance_id", "git", "resume_id"].some(key => key in ctx.module) ||
            getComputedStyle(element).getPropertyValue("--private-override").trim() ||
            getComputedStyle(element).borderTopStyle !== "solid") return false;
        try { await api.call("storage.get", { key: "denied" }); }
        catch { return (await api.call("module.info")).id === "sample"; }
        return false;
      }, { target, surface, client: ["android", "ios"].includes(client) ? "mobile" : client }, { timeout: 6000 });
      assert.equal(valid, true);
      const { traces, errors } = await page.evaluate(() => window.readWireTrace());
      assert.deepEqual(errors, []);
      // The SDK may call the host before acknowledging context. Require
      // context, acknowledgement and replies on the same live channel.
      assert.ok(traces.some(trace => trace[0] === "orqella:context" &&
        trace.includes("orqella:context-ready") && !trace.includes("orqella:disconnected") &&
        trace.filter(type => type === "orqella:request").length >= 3 &&
        trace.filter(type => type === "orqella:response").length >= 3));
      if (client !== "browser") {
        assert.ok(traces.some(trace => trace.includes("orqella:module-bootstrap") &&
          trace.includes("orqella:module-broker") && trace.includes("orqella:frame-ready")));
      }
      return;
    }
    await delay(50);
  }
  assert.fail();
}

const cleanup = [];
const fixture = { after: fn => cleanup.push(fn) };
const report = { schema: 1, transport: "loopback", platform: process.platform, arch: process.arch,
  node: process.version, scenarios: [] };
let current;
async function scenario(id, run) {
  current = { id, status: "failed" };
  report.scenarios.push(current);
  const result = await run();
  current.status = "passed";
  return result;
}

async function run() {
  const args = process.argv.slice(2);
  const simulation = args.at(-1)?.startsWith("--simulate=") ? args.pop().slice("--simulate=".length) : null;
  if (simulation !== null) assert.ok(["desktop", "android", "ios"].includes(simulation));
  const client = simulation ?? "browser";
  report.client = client;
  report.simulated = simulation !== null;
  const [binary, input, selection = "core", navigation, ...extra] = args;
  if (!binary || !input || extra.length) throw new Error();
  process.env.ORQELLA_TEST_DAEMON = resolve(binary);
  const { daemon, machine } = await import("./fleet.mjs");
  const contract = new URL("../contracts/protocols.json", import.meta.url);
  const protocols = JSON.parse(await readFile(contract));
  report.protocols = await digest(contract);
  const requested = new Set(["core", ...selection.split(",")]);
  for (const name of requested) assert.ok(Object.hasOwn(protocols.profiles, name));
  const driver = navigation ? JSON.parse(await readFile(navigation)) : {};
  report.requested = [...requested];
  report.daemon = await digest(daemon);
  report.kit = JSON.parse(await readFile(new URL("../package.json", import.meta.url))).version;
  const offline = { indexUrl: "http://127.0.0.1:1/index.json" };
  const peer = await machine(fixture, { ...offline, version: "2.0.0" });
  const hub = await machine(fixture, { ...offline, peer });
  const cli = (...args) => JSON.parse(hub.shell(...args));
  let path = resolve(input);
  const manifest = await scenario("package.verify", async () => {
    const directory = (await stat(path)).isDirectory();
    if (directory && existsSync(join(path, "shell.json"))) {
      const built = cli("pack", path, "--output", "candidate");
      path = join(hub.home, "candidate", `orqella-shell-${built.version}.tar.gz`);
    }
    const verified = cli("verify", path);
    assert.equal(verified.schema, 2);
    assert.match(verified.tree_sha256, /^[a-f0-9]{64}$/);
    report.tree = verified.tree_sha256;
    if (!(await stat(path)).isDirectory()) report.archive = await digest(path);
    const review = cli("install", path, "--activate");
    assert.equal(review.installed, false);
    assert.deepEqual(review.manifest, verified);
    const installed = cli("install", path, "--activate", "--approve", review.digest,
      ...verified.connect_report ? ["--reviewed-connect", verified.connect_report.tree_sha256] : []);
    assert.ok(installed.installed);
    assert.deepEqual(installed.manifest, verified);
    return verified;
  });
  const { product } = manifest;
  const registry = cli("list");
  const generation = registry.products.find(p => p.key === registry.default).releases[0].generation;
  report.claimed = Object.keys(protocols.profiles).filter(p => product.profiles.includes(p));
  report.unassessed = [...report.claimed];
  if (!product.clients.includes(client)) {
    report.scenarios.push({ id: "core.client", status: "unsupported", reason: "not-declared" });
    return;
  }
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  cleanup.push(() => browser.close());
  report.chromium = browser.version();
  const page = await browser.newPage();
  page.setDefaultTimeout(8000);
  if (simulation) await simulate(page, client);
  await observeWire(page);
  const checks = [];
  const record = await trafficRecorder({ after: fn => checks.push(fn) }, "browser",
    ["hub.info", "session.status", "session.bootstrap", "launch.product"]);
  let pageError = false, described = false;
  page.on("pageerror", () => { pageError = true; });
  page.on("response", response => {
    if (response.url() === hub.origin + "/api/v1/info" && response.status() === 200) described = true;
  });
  page.on("request", req => {
    const url = new URL(req.url());
    if (url.origin === hub.origin) record(url, req.method(), req.headers());
  });
  await page.addInitScript(() => {
    if (window === top) window.addEventListener("orqella:shell-ready", () => { window.__probeReady = true; });
  });
  const ready = () => page.waitForFunction(id =>
    window.OrqellaShell?.generation === id && window.__probeReady === true, generation, { timeout: 10000 });
  await scenario("core.locked", async () => {
    assert.equal((await page.request.get(hub.origin + "/api/v1/info")).status(), 401);
    await page.goto(hub.origin);
    // Older hubs give every client the local command. Newer native
    // clients must reconnect through their own sign-in flow.
    const guidance = simulation
      ? /^Locked\. (?:Reconnect to this hub from your original client|Run orqella open)/
      : /^Locked\. Run orqella open/;
    await page.getByText(guidance).waitFor();
    assert.equal(await page.evaluate(() => !!window.OrqellaShell), false);
  });
  await scenario("core.start", async () => {
    // A fragment-only change on the locked page would not rerun startup.
    await hub.unlock(page);
    await ready();
    assert.ok(described);
    const served = await page.evaluate(() => ({
      descriptor: OrqellaShell.descriptor, proof: /orqella_(bootstrap|native)=/.test(location.hash),
    }));
    assert.deepEqual(served, { descriptor: { product, api_min: manifest.api_min, api_max: manifest.api_max }, proof: false });
    const { platform } = await (await page.request.get(hub.origin + "/api/v1/info")).json();
    assert.equal(platform.local.api, "1.1");
    assert.equal(platform.adapter, product.adapter);
    assert.equal(platform.local.sdk, product.sdk);
    assert.equal(platform.local.broker, product.broker);
    for (const name of requested) if (product.profiles.includes(name)) assert.ok(platform.profiles.includes(name));
    assert.equal(pageError, false);
  });
  await scenario("core.recovery", async () => {
    await navigate(page, driver.recovery);
    if (driver.recovery === undefined) await page.locator('a[href^="/__orqella/recovery"]:visible').first().click();
    assert.equal(new URL(page.url()).pathname, "/__orqella/recovery");
    await page.getByRole("link", { name: "Open official UI once" }).click();
    await page.waitForFunction(() => window.OrqellaShell?.installation === "official" && OrqellaShell.generation === null);
    assert.equal(cli("list").default, registry.default);
    await page.goto(hub.origin);
    await ready();
    await page.keyboard.press("Control+Shift+Period");
    await page.getByRole("heading", { name: "Shells and recovery" }).waitFor({ timeout: 2000 });
  });
  for (const name of requested) {
    if (name === "core") continue;
    if (!product.profiles.includes(name)) {
      report.scenarios.push({ id: name, status: "unsupported", reason: "not-declared" });
      continue;
    }
    if (name === "connect-shared-origin") {
      if (simulation || !process.env.ORQELLA_CONNECT_SITE) {
        report.scenarios.push({ id: name, status: "failed", reason: "requires-connect-site-in-browser" });
        continue;
      }
      report.connect_report = await verifyConnect({ machine, fixture, browser, path, manifest, scenario,
        site: resolve(process.env.ORQELLA_CONNECT_SITE), recover: frame => navigate(frame, driver.recovery) });
      continue;
    }
    if (["apps", "workspace", "build", "administration", "fleet"].includes(name)) {
      const { exercise } = await import("./profiles.mjs");
      await exercise({ browser, name, path, manifest, driver, scenario, navigate, simulate, simulation });
      continue;
    }
    const surface = { modules: "page", overview: "overview", settings: "settings", remote: "page" }[name];
    if (!surface) {
      report.scenarios.push({ id: name, status: "failed", reason: "requires-specialized-suite" });
      continue;
    }
    await scenario(`${name}.surface`, async () => {
      const target = name === "remote" ? "peer" : "local";
      const support = await (await page.request.get(`${hub.origin}/api/v1/nodes/${target}/capabilities`,
        { headers: { "X-Orqella": "1" } })).json();
      assert.ok(support.node === target && support.state === "known" && support.support.features.includes("modules.rpc"));
      // Each documented surface sequence starts at Home. A candidate may
      // resume its last workspace by default, so clear saved view state while
      // retaining the authenticated session cookie.
      if (new URL(page.url()).origin === hub.origin) {
        await page.evaluate(() => { try { localStorage.clear(); } catch {} });
      }
      await page.goto(hub.origin + (name === "modules" && !driver.modules ? "/?module=sample" : "/"));
      await ready();
      await navigate(page, driver[name]);
      await probe(page, target, surface, client);
      // A driver cannot satisfy an optional claim by switching to official.
      assert.equal(await page.evaluate(() => window.OrqellaShell?.generation), generation);
    });
  }
  await scenario("core.traffic", async () => {
    assert.equal(pageError, false);
    for (const check of checks) check();
  });
}

try {
  await run();
} catch {
  // Never serialize exception messages, request values or candidate paths.
  if (current?.status !== "failed") report.scenarios.push({ id: "runner.setup", status: "failed" });
} finally {
  for (const close of cleanup.reverse()) {
    try { await close(); } catch { report.scenarios.push({ id: "runner.cleanup", status: "failed" }); }
  }
  report.status = report.scenarios.some(s => s.status === "failed") ? "failed" :
    report.scenarios.some(s => s.status === "unsupported") ? "unsupported" : "passed";
  if (report.claimed) report.unassessed = report.claimed.filter(name =>
    !report.scenarios.some(test => test.id === name || test.id.startsWith(`${name}.`)));
  if (report.status !== "passed") delete report.connect_report;
  process.exitCode = report.status === "passed" ? 0 : report.status === "unsupported" ? 2 : 1;
  console.log(JSON.stringify(report));
}
