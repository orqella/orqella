import assert from "node:assert/strict";
import { test } from "node:test";
import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";

const origin = "http://trusted.orqella.localhost:19477";

async function fixture(t) {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const context = await browser.newContext();
  const files = {
    "/__orqella/view-assets/host.js": "../../surface-host/host.js",
    "/__orqella/view-assets/scoped-adapter.js": "../../surface-host/scoped-adapter.js",
    "/__orqella/view-assets/scoped-host.js": "../../surface-host/scoped-host.js",
    "/__orqella/view-assets/recovery.js": "../../surface-host/recovery.js",
    "/__orqella/view-assets/board.js": "../../surface-host/board.js",
    "/__orqella/view-assets/app.js": "../../surface-host/app.js",
    "/__orqella/view-assets/services.js": "../../surface-host/services.js",
    "/__orqella/view-assets/instance-tabs.js": "../../surface-host/instance-tabs.js",
    "/__orqella/view-assets/kit.js": "../../shell-kit/kit.js",
    "/__orqella/view-assets/recovery-store.js": "../../shell-kit/recovery-store.js",
    "/__orqella/view-assets/apps.js": "../../shell-kit/apps.js",
    "/__orqella/view-assets/workspace.js": "../../shell-kit/workspace.js",
    "/__orqella/view-assets/destinations.js": "../../shell-kit/destinations.js",
    "/__orqella/view-assets/surfaces.js": "../../shell-kit/surfaces.js",
    "/__orqella/view-assets/origins.js": "../../shell-kit/origins.js",
    "/__orqella/view-assets/broker.js": "../../shell-kit/broker.js",
    "/__orqella/view-assets/recording.js": "../../shell-kit/recording.js",
  };
  await context.route(`${origin}/**`, async route => {
    const path = new URL(route.request().url()).pathname;
    if (path === "/" || path === "/__orqella/view/v1") {
      return route.fulfill({ path: fileURLToPath(new URL("../../surface-host/index.html", import.meta.url)), contentType: "text/html" });
    }
    if (path === "/assets/theme.css") return route.fulfill({ body: "", contentType: "text/css" });
    if (Object.hasOwn(files, path)) {
      return route.fulfill({ path: fileURLToPath(new URL(files[path], import.meta.url)), contentType: "text/javascript" });
    }
    return route.fulfill({ status: 404, body: "not found" });
  });
  return context;
}

function adapterScript({ destination, module, owner = "window", transportCalls = true } = {}) {
  const entry = destination || { version: 1, hub: "host-fixture", kind: "module", node: "local", machine: "host-fixture", module: "sample" };
  const inventory = module || {
    id: "sample", name: "Sample", version: "1.0.0", api_version: "1", enabled: true, has_page: true,
    has_overview: true, remote_node: "local", browser_origin_id: "m-0123456789abcdef", instance_id: "inst-1",
    permission_revision: "perm-1", permissions: [], granted_permissions: [], pending_permissions: [],
    frame_origins: [], grant_ids: {}, ws_token: "",
  };
  return `(() => {
    const calls = window.__scopedCalls = [];
    const revision = "1".repeat(64);
    const json = (value, status = 200) => new Response(JSON.stringify(value), { status, headers: { "Content-Type": "application/json" } });
    const transport = async (path, options = {}) => {
      const headers = options.headers || {};
      ${transportCalls ? "calls.push({ path, method: options.method || 'GET', revision: headers['X-Orqella-Session-Revision'] || null });" : ""}
      if (path === "/__orqella/session") return json({ privileged: true, dashboard: true, reconnect_required: false, session_revision: revision });
      if (path.startsWith("/api/") && (headers["X-Orqella"] !== "1" || headers["X-Orqella-Session-Revision"] !== revision)) return json({}, 401);
      if (path === "/api/v1/info") return json({ config: { machine_id: "host-fixture" }, node: { id: "local", name: "Local" } });
      if (path === "/api/v1/nodes/local/modules") return json(${JSON.stringify([inventory])});
      if (path === "/api/v1/views/recovery") return json({ owner: "a".repeat(64) });
      if (path === "/api/v1/views/module/recovery") return json({ owner: "a".repeat(64), binding: "b".repeat(64), purgeScope: {
        version: 1, installation: "11111111-1111-4111-8111-111111111111",
        approval: "22222222-2222-4222-8222-222222222222",
        generation: "33333333-3333-4333-8333-333333333333",
        device: "44444444-4444-4444-8444-444444444444", destination: { kind: "module", id: "sample" } } });
      return json({}, 404);
    };
    const moduleTransport = Object.freeze({ fetch: async () => new Response("", { status: 404 }), socket() { throw new Error("unused"); } });
    const adapter = Object.freeze({ version: 1, owner: ${owner}, origin: location.origin, destination: ${JSON.stringify(entry)},
      moduleOriginSuffix: ".modules.orqella.localhost", transport, moduleTransport, attach() {} });
    Object.defineProperty(window, "__orqellaScopedHostV1", { value: adapter, writable: false, configurable: false });
  })();`;
}

async function open(context, script) {
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  if (script) await page.addInitScript({ content: script });
  await page.goto(`${origin}/`);
  return { page, errors };
}

test("scoped Surface Host validates the injected top-level adapter and never falls back to Home", { timeout: 30000 }, async t => {
  const context = await fixture(t);
  const { page, errors } = await open(context, adapterScript({ owner: "{}" }));
  await page.locator("#status", { hasText: "could not be verified" }).waitFor();
  assert.deepEqual(await page.evaluate(() => window.__scopedCalls), []);
  assert.equal(await page.locator("main > iframe").count(), 0);
  assert.equal(await page.locator("#signOut").isHidden(), true);
  assert.deepEqual(errors, []);
});

test("scoped Surface Host refuses non-local destinations before any hub read", { timeout: 30000 }, async t => {
  const context = await fixture(t);
  for (const destination of [
    { version: 1, hub: "host-fixture", kind: "board", board: "ops" },
    { version: 1, hub: "host-fixture", kind: "module", node: "studio", machine: "studio", module: "sample" },
  ]) {
    const opened = await open(context, adapterScript({ destination, transportCalls: false }));
    await opened.page.locator("#status", { hasText: "not supported by this host" }).waitFor();
    assert.equal(await opened.page.locator("main > iframe").count(), 0);
    assert.deepEqual(await opened.page.evaluate(() => window.__scopedCalls), []);
    assert.deepEqual(opened.errors, []);
    await opened.page.close();
  }
});

test("scoped Surface Host stops unsupported module shapes before mount and Home-only routes", { timeout: 30000 }, async t => {
  const context = await fixture(t);
  const base = {
    id: "sample", name: "Sample", version: "1.0.0", api_version: "1", enabled: true, has_page: true,
    has_overview: true, remote_node: "local", browser_origin_id: "m-0123456789abcdef", instance_id: "inst-1",
    permission_revision: "perm-1", permissions: [], granted_permissions: [], pending_permissions: [],
    frame_origins: [], grant_ids: {}, ws_token: "",
  };
  const cases = [
    [{ ...base, frame_origins: ["https://example.test"] }, "frame origins"],
    [{ ...base, remote_node: "studio" }, "Remote modules"],
    [{ ...base, instances: { navigation: 1 } }, "Multi-instance modules"],
    [{ ...base, browser_origin_id: "" }, "isolated page"],
  ];
  for (const [module, message] of cases) {
    const { page, errors } = await open(context, adapterScript({ module }));
    await page.locator("#status", { hasText: message }).waitFor();
    assert.equal(await page.locator("main > iframe").count(), 0);
    const recorded = await page.evaluate(() => window.__scopedCalls);
    assert.deepEqual(recorded.map(call => call.path), ["/__orqella/session", "/api/v1/info", "/api/v1/nodes/local/modules"]);
    assert.equal(recorded[1].revision, "1".repeat(64));
    assert.equal(recorded[2].revision, "1".repeat(64));
    assert.equal(recorded.some(call => call.path === "/__orqella/recovery" || call.path === "/api/v1/views/session/end" ||
      call.path.startsWith("/api/v1/shell/")), false);
    assert.deepEqual(errors, []);
    await page.close();
  }
});
