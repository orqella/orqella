import assert from "node:assert/strict";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { createServer } from "node:http";
import { once } from "node:events";
import { machine } from "./fleet.mjs";
import { resolveApp, presentApp } from "../apps.js";

const app = {
  node: "studio", mount: "demo", host: "demo.studio.orqella.localhost",
  url: "http://demo.studio.orqella.localhost:9477/", path_template: "/view/{server_key}?id=1",
  handoff: "/pair?proof=synthetic",
};
const location = new URL("http://127.0.0.1:9567/");

test("resolved origins bind both paths, tunnel parameters and arbitrary server-key templates", async () => {
  const { signal } = new AbortController();
  const adapter = { client: "desktop", resolveApp(input) {
    assert.deepEqual(Object.keys(input).sort(), ["host", "mount", "node"]);
    return "http://127.0.0.2:9191/?__orqella_tunnel=example";
  } };
  const result = await resolveApp(app, { signal, location, adapter });
  const key = Buffer.from("http://127.0.0.2:9191").toString("base64url");
  assert.equal(result.url, `http://127.0.0.2:9191/view/${key}?id=1&__orqella_tunnel=example`);
  assert.equal(result.handoff, "http://127.0.0.2:9191/pair?proof=synthetic&__orqella_tunnel=example");
  const signed = await resolveApp({ ...app, handoff: "/pair?value=a%20b&value=%2f" }, { signal, location, adapter });
  assert.equal(signed.handoff, "http://127.0.0.2:9191/pair?value=a%20b&value=%2f&__orqella_tunnel=example");
  for (const handoff of ["//elsewhere", "/\\elsewhere", "/%2e%2e/login", "/?__orqella_tunnel=replacement"]) {
    await assert.rejects(resolveApp({ ...app, handoff }, { signal, location, adapter }), { code: "app" });
  }
  adapter.resolveApp = () => location.href;
  await assert.rejects(resolveApp(app, { signal, location, adapter }), { code: "app" });
  adapter.resolveApp = () => { throw new Error("proof=private"); };
  await assert.rejects(resolveApp(app, { signal, location, adapter }), error =>
    error.code === "adapter" && !error.message.includes("private"));
});

const nativeApp = {
  node: "local", mount: "demo", host: "demo.studio.orqella.localhost",
  url: "http://demo.studio.orqella.localhost:9477/", title: "Demo",
};
const nativeInfo = {
  platform: { features: ["apps.access", "apps.handoff", "apps.destinations.v1"] },
  config: { machine_id: "desk" },
};
const appBinding = "b".repeat(64);
const exactDestination = {
  hub: "desk", node: "local", machine: "desk", mount: "demo",
  host: nativeApp.host, binding: appBinding,
};
function nativeLocation(t) {
  const previous = globalThis.location;
  globalThis.location = location;
  t.after(() => {
    if (previous === undefined) delete globalThis.location;
    else globalThis.location = previous;
  });
}
function verifiedApp(payload = nativeApp, expected = { machine: "desk", binding: appBinding }) {
  return {
    node: payload.node, mount: payload.mount, host: payload.host, url: payload.url,
    title: payload.title, expected,
  };
}
function nativeHub(payload = nativeApp, { destination = verifiedApp(payload), failure } = {}) {
  const requests = [];
  return {
    requests,
    async request(path, options = {}) {
      requests.push({ path, options });
      options.signal?.throwIfAborted();
      if (path.startsWith("/api/v1/apps/destination?")) {
        if (failure) throw failure;
        return destination;
      }
      if (path === "/api/v1/apps/access") {
        return { origin: payload.url, code: "a".repeat(32),
          ...(payload.handoff && { handoff_id: "c".repeat(32) }) };
      }
      if (path === "/api/v1/apps/handoff") return { delivered: true };
      throw new Error(`Unexpected request ${path}`);
    },
  };
}

test("ordinary root launch focuses the exact app before grant issuance and stops on hit", async t => {
  nativeLocation(t);
  const focus = [], opened = [], native = [];
  let resolved = 0, returns = 0;
  const hub = nativeHub();
  const adapter = {
    client: "desktop",
    resolveApp() { resolved++; return nativeApp.url; },
    focusApp(destination, signal) {
      assert.ok(signal instanceof AbortSignal);
      focus.push(destination);
      return true;
    },
    openApp() { opened.push(1); return true; },
  };
  await presentApp({ ...nativeApp, path: "/" }, {
    hub, info: nativeInfo, adapter, signal: new AbortController().signal,
    show: assert.fail, onNative(value) { native.push(value); }, onReturn() { returns++; },
  });
  assert.equal(resolved, 1);
  assert.deepEqual(focus, [exactDestination]);
  assert.equal(Object.isFrozen(focus[0]), true);
  assert.deepEqual(hub.requests.map(request => request.path),
    [`/api/v1/apps/destination?node=local&mount=demo&machine=desk`]);
  assert.equal(hub.requests[0].options.limit, 4096);
  assert.deepEqual(native, []);
  assert.equal(opened.length, 0);
  assert.equal(returns, 0);
});

test("focus miss issues one bound grant and one native launch with the verified destination", async t => {
  nativeLocation(t);
  const focus = [], opened = [], native = [];
  const hub = nativeHub();
  const adapter = {
    client: "desktop",
    resolveApp() { return nativeApp.url; },
    focusApp(destination) { focus.push(destination); return false; },
    openApp(app) { opened.push(app); return true; },
  };
  await presentApp(nativeApp, {
    hub, info: nativeInfo, adapter, signal: new AbortController().signal,
    show: assert.fail, onNative(value) { native.push(value); },
  });
  assert.deepEqual(focus, [exactDestination]);
  const access = hub.requests.filter(request => request.path === "/api/v1/apps/access");
  assert.equal(access.length, 1);
  assert.deepEqual(access[0].options.body, {
    host: nativeApp.host, mount: "demo", node: "local",
    expected: { machine: "desk", binding: appBinding },
  });
  assert.equal(opened.length, 1);
  assert.deepEqual(opened[0].destination, exactDestination);
  assert.equal(opened[0].handoff, "");
  assert.match(opened[0].url, /^http:\/\/demo\.studio\.orqella\.localhost:9477\/\?__orqella_access=a{32}$/);
  assert.deepEqual(native, [{ title: "Demo", origin: "http://demo.studio.orqella.localhost:9477" }]);
});

test("private paths, templates, handoffs and explicit duplicates bypass focus", async t => {
  nativeLocation(t);
  const variants = [
    { ...nativeApp, path: "/private" },
    { ...nativeApp, path_template: "/view/{server_key}" },
    { ...nativeApp, duplicate: true },
    { ...nativeApp, handoff: "/pair" },
  ];
  for (const payload of variants) {
    const focus = [], opened = [], native = [];
    let handoffs = 0;
    const hub = nativeHub(payload);
    const adapter = {
      client: "desktop", verifiedHandoff: true,
      resolveApp() { return payload.url; },
      focusApp() { focus.push(1); return true; },
      async openApp(app, _signal, _close, confirm) {
        opened.push(app);
        if (payload.handoff) {
          handoffs++;
          assert.equal(await confirm(), true);
        }
        return true;
      },
    };
    await presentApp(payload, {
      hub, info: nativeInfo, adapter, signal: new AbortController().signal,
      show: assert.fail, onNative(value) { native.push(value); },
    });
    assert.equal(focus.length, 0, JSON.stringify(payload));
    assert.equal(opened.length, 1);
    assert.deepEqual(opened[0].destination, exactDestination);
    assert.equal(hub.requests.filter(request => request.path === "/api/v1/apps/access").length, 1);
    assert.equal(hub.requests.filter(request => request.path === "/api/v1/apps/handoff").length,
      payload.handoff ? 1 : 0);
    assert.equal(handoffs, payload.handoff ? 1 : 0);
    assert.equal(native.length, 1);
    if (payload.handoff) {
      const access = hub.requests.find(request => request.path === "/api/v1/apps/access");
      assert.equal(access.options.body.handoff, true);
    }
  }
});

test("changed bindings and descriptor verification failures reject without focus or fallback", async t => {
  nativeLocation(t);
  const payload = { ...nativeApp, expected: { machine: "desk", binding: appBinding } };
  const cases = [
    [payload, verifiedApp(payload, { machine: "desk", binding: "c".repeat(64) }), undefined, "app"],
    [payload, { ...verifiedApp(payload), host: "other.studio.orqella.localhost" }, undefined, "app"],
    [payload, { ...verifiedApp(payload), url: "http://other.studio.orqella.localhost:9477/" }, undefined, "app"],
    [payload, null, new Error("descriptor unavailable"), "descriptor unavailable"],
  ];
  for (const [input, response, failure, expected] of cases) {
    const focus = [], opened = [], native = [];
    const hub = nativeHub(payload, { destination: response, failure });
    const adapter = {
      client: "desktop",
      resolveApp() { return payload.url; },
      focusApp() { focus.push(1); return true; },
      openApp() { opened.push(1); return true; },
    };
    await assert.rejects(presentApp(input, {
      hub, info: nativeInfo, adapter, signal: new AbortController().signal,
      show: assert.fail, onNative() { native.push(1); },
    }), error => typeof expected === "string" && expected !== "app"
      ? error === failure : error.code === expected);
    assert.equal(focus.length, 0);
    assert.equal(opened.length, 0);
    assert.equal(native.length, 0);
    assert.equal(hub.requests.some(request => request.method === "POST" ||
      request.path === "/api/v1/apps/access" || request.options.method === "POST"), false);
    assert.equal(hub.requests.filter(request => request.path.startsWith("/api/v1/apps/destination?")).length, 1);
  }
});

test("focus cancellation and adapter errors never mint a grant or fall back", async t => {
  nativeLocation(t);
  const opened = [], native = [];
  const started = Promise.withResolvers();
  const controller = new AbortController();
  let focusSignal;
  const hub = nativeHub();
  const adapter = {
    client: "desktop",
    resolveApp() { return nativeApp.url; },
    focusApp(_destination, signal) {
      focusSignal = signal;
      started.resolve();
      return new Promise(() => {});
    },
    openApp() { opened.push(1); return true; },
  };
  const task = presentApp(nativeApp, {
    hub, info: nativeInfo, adapter, signal: controller.signal,
    show: assert.fail, onNative() { native.push(1); },
  });
  await started.promise;
  controller.abort();
  await assert.rejects(task, { name: "AbortError" });
  assert.equal(focusSignal.aborted, true);
  assert.equal(opened.length, 0);
  assert.equal(native.length, 0);
  assert.equal(hub.requests.some(request => request.path === "/api/v1/apps/access"), false);

  const failedHub = nativeHub();
  const failing = {
    client: "desktop",
    resolveApp() { return nativeApp.url; },
    focusApp() { throw new Error("private focus failure"); },
    openApp() { opened.push(1); return true; },
  };
  await assert.rejects(presentApp(nativeApp, {
    hub: failedHub, info: nativeInfo, adapter: failing,
    signal: new AbortController().signal, show: assert.fail, onNative() { native.push(1); },
  }), error => error.code === "adapter" && !error.message.includes("private"));
  assert.equal(opened.length, 0);
  assert.equal(native.length, 0);
  assert.equal(failedHub.requests.some(request => request.path === "/api/v1/apps/access"), false);
});

test("focus timeout never mints a grant or falls back", async t => {
  nativeLocation(t);
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const opened = [], native = [];
  const started = Promise.withResolvers();
  const hub = nativeHub();
  const adapter = {
    client: "desktop",
    resolveApp() { return nativeApp.url; },
    focusApp() { started.resolve(); return new Promise(() => {}); },
    openApp() { opened.push(1); return true; },
  };
  const task = presentApp(nativeApp, {
    hub, info: nativeInfo, adapter, signal: new AbortController().signal,
    show: assert.fail, onNative() { native.push(1); },
  });
  await started.promise;
  t.mock.timers.tick(15000);
  await assert.rejects(task, { code: "timeout" });
  assert.equal(opened.length, 0);
  assert.equal(native.length, 0);
  assert.equal(hub.requests.some(request => request.path === "/api/v1/apps/access"), false);
});

test("focus requires verified destinations and legacy adapters keep the existing launch payload", async t => {
  nativeLocation(t);
  let focus = 0, resolved = 0, opened = 0;
  const hub = nativeHub();
  const adapter = {
    client: "desktop",
    resolveApp() { resolved++; return nativeApp.url; },
    focusApp() { focus++; return true; },
    openApp() { opened++; return true; },
  };
  const legacyInfo = { platform: { features: ["apps.access"] }, config: { machine_id: "desk" } };
  await assert.rejects(presentApp(nativeApp, {
    hub, info: legacyInfo, adapter, signal: new AbortController().signal, show: assert.fail,
  }), { code: "unsupported" });
  assert.deepEqual([focus, resolved, opened], [0, 0, 0]);
  assert.equal(hub.requests.length, 0);

  const legacyOpen = [];
  const legacyHub = nativeHub();
  const legacy = {
    client: "desktop",
    resolveApp() { return nativeApp.url; },
    openApp(app) { legacyOpen.push(app); return true; },
  };
  await presentApp(nativeApp, {
    hub: legacyHub, info: legacyInfo, adapter: legacy, signal: new AbortController().signal,
    show: assert.fail, onNative() {},
  });
  assert.deepEqual(legacyHub.requests.map(request => request.path), ["/api/v1/apps/access"]);
  assert.equal(legacyOpen.length, 1);
  assert.deepEqual(Object.keys(legacyOpen[0]).sort(), ["handoff", "title", "url"]);
});

test("abort retires a pending app resolution even if the adapter never answers", async () => {
  const controller = new AbortController();
  let operation;
  const adapter = { resolveApp(_, signal) { operation = signal; return new Promise(() => {}); } };
  const task = presentApp(app, { adapter, signal: controller.signal, show: assert.fail });
  controller.abort();
  await assert.rejects(task, { name: "AbortError" });
  assert.ok(operation.aborted);
});

test("declined and failed app launches retire native callbacks and frame leases immediately", async t => {
  const previous = globalThis.location;
  globalThis.location = location;
  t.after(() => {
    if (previous === undefined) delete globalThis.location;
    else globalThis.location = previous;
  });
  const payload = { ...app, handoff: "" };
  const options = {
    hub: { request: async () => ({ origin: app.url, code: "a".repeat(32) }) },
    info: { platform: { features: ["apps.access"] } },
    show: assert.fail, onNative: assert.fail,
  };
  for (const failure of ["decline", "throw", "close"]) {
    const owner = new AbortController();
    let late, returns = 0, operation;
    const adapter = {
      resolveApp: () => app.url,
      openApp({ url }, signal, close) {
        late = close;
        operation = signal;
        if (failure === "throw") throw new Error(url);
        if (failure === "close") close();
        return false;
      },
    };
    const opening = presentApp(payload, { ...options, adapter, signal: owner.signal, onReturn() { returns++; } });
    if (failure === "close") await opening;
    else await assert.rejects(opening, error => error.code === "adapter" && !error.message.includes("__orqella_access"));
    assert.ok(operation.aborted);
    late();
    late();
    assert.equal(returns, Number(failure === "close"));
    owner.abort();
  }
  for (const failure of ["load", "register", "cancel"]) {
    const owner = new AbortController();
    let removed = 0, released = 0;
    const frame = Object.assign(new EventTarget(), { removeAttribute() {}, remove() { removed++; } });
    Object.defineProperty(frame, "src", { set(url) {
      if (url !== "about:blank") queueMicrotask(() => frame.dispatchEvent(new Event("error")));
    } });
    const adapter = {
      resolveApp: () => app.url,
      registerFrame() {
        if (failure === "register") throw new Error("private tunnel");
        if (failure === "cancel") owner.abort();
        return () => { released++; };
      },
    };
    const opening = presentApp(payload, { ...options, adapter, signal: owner.signal, show: () => frame });
    await assert.rejects(opening, error => !error.message.includes("private") &&
      (failure === "cancel" ? error.name === "AbortError" : error.code === (failure === "load" ? "app_load" : "adapter")));
    assert.equal(released, Number(failure !== "register"));
    owner.abort();
    assert.equal(removed, 1);
    assert.equal(released, Number(failure !== "register"));
  }
});

test("bookmarks and embedded apps require independent host access, including peer routes", { timeout: 60000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const upstream = [];
  const server = createServer((req, res) => {
    upstream.push({ path: req.url, cookie: req.headers.cookie });
    if (req.url === "/redirect") return res.writeHead(303, { Location: "/login?value=a%20b" }).end();
    if (req.url === "/broken-redirect") return res.writeHead(302, { Location: "/denied" }).end();
    if (req.url === "/denied") return res.writeHead(403, { "Content-Type": "text/html" }).end("Denied");
    if (req.url === "/truncated") return res.writeHead(200, {
      "Content-Length": "999", "Content-Type": "text/html", Connection: "close",
    }).end("incomplete");
    if (req.url.startsWith("/login")) res.setHeader("Set-Cookie", "login=ok; Path=/; HttpOnly; SameSite=None; Secure; Partitioned");
    res.writeHead(200, { "Content-Type": "text/html" });
    res.end("<p>Application</p>");
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => server.close());
  const apps = server.address().port;
  const peer = await machine(t, { apps });
  const hub = await machine(t, { peer, apps, web: fileURLToPath(new URL("./probe/", import.meta.url)) });
  const browser = await chromium.launch({ headless: true, executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const context = await browser.newContext();
  const page = await context.newPage();
  page.setDefaultTimeout(6000);
  const appBase = hub.origin.replace("127.0.0.1", "demo.orqella.localhost");
  const bookmark = `${appBase}/folder/a%2Fb?item=a%20b&item=2#pane`;
  await page.goto(bookmark);
  await page.getByRole("button", { name: "Retry" }).waitFor();
  assert.deepEqual(upstream, []);
  const unlocked = await page.context().newPage();
  await hub.unlock(unlocked, "/__orqella/recovery", true);
  await unlocked.locator("#install").waitFor();
  await page.getByRole("button", { name: "Retry" }).click();
  await page.getByText("Application", { exact: true }).waitFor();
  assert.equal(page.url(), bookmark);
  assert.equal(upstream[0].path, "/folder/a%2Fb?item=a%20b&item=2");
  const cookies = await context.cookies();
  assert.deepEqual(cookies.map(c => [c.name, c.httpOnly, c.domain]).sort(), [
    ["orqella_app_access", true, "demo.orqella.localhost"], ["orqella_session", true, "orqella.localhost"],
  ]);
  assert.equal((await page.request.get(`${hub.origin}/`, { headers: { host: "demo.peer.orqella.localhost" } })).status(), 401);
  const write = page.waitForRequest(r => r.url() === `${appBase}/write`);
  assert.equal(await page.evaluate(async () => (await fetch("/write", { method: "POST" })).status), 200);
  assert.deepEqual((await (await write).headerValue("cookie")).split(";").map(c => c.trim().split("=")[0]),
    ["orqella_app_access"]);
  await page.context().clearCookies();
  await hub.unlock(page);
  await page.locator("output", { hasText: "mounted" }).waitFor();
  for (const script of ["apps.js", "kit.js"]) {
    await page.route(`**/test/${script}`, route => route.fulfill({
      path: fileURLToPath(new URL(`../${script}`, import.meta.url)), contentType: "text/javascript",
    }));
  }
  await page.evaluate(async () => {
    const { createSession } = await import("/test/kit.js");
    const { presentApp } = await import("/test/apps.js");
    const hub = createSession();
    await hub.connect();
    const info = await hub.describe();
    window.launch = async (handoff, node, path) => {
      const host = `demo${node === "peer" ? ".peer" : ""}.orqella.localhost`;
      try {
        await presentApp({ node, mount: "demo", host, url: `http://${host}/`, handoff, path },
          { hub, info, signal: new AbortController().signal,
            show: () => document.body.appendChild(Object.assign(document.createElement("iframe"), { id: "application" })) });
        return "opened";
      } catch (error) { return error.code; }
    };
  });
  const confirmed = page.waitForRequest(r => r.url().endsWith("/api/v1/apps/handoff"));
  assert.equal(await page.evaluate(() => launch("/redirect", "peer", "/view")), "opened");
  const receipt = (await confirmed).postDataJSON();
  assert.deepEqual(Object.keys(receipt), ["handoff_id"]);
  const replay = await page.request.post(`${hub.origin}/api/v1/apps/handoff`,
    { headers: { "X-Orqella": "1" }, data: receipt });
  assert.deepEqual(await replay.json(), { delivered: false });
  await page.frameLocator("#application").getByText("Application").waitFor();
  assert.ok(upstream.some(req => req.path === "/login?value=a%20b"));
  assert.ok(upstream.some(req => req.path === "/view" && req.cookie === "login=ok"));
  for (const [node, handoff] of [["local", "/denied"], ["peer", "/broken-redirect"], ["local", "/truncated"]]) {
    const outcome = await page.evaluate(([path, node]) => launch(path, node, "/never"), [handoff, node]);
    // An interrupted body may leave the browser waiting without a load event.
    if (handoff === "/truncated") assert.match(outcome, /^handoff_(failed|timeout)$/);
    else assert.equal(outcome, "handoff_failed", handoff);
    assert.equal(await page.locator("iframe[hidden]").count(), 0);
  }
  // Redeem outside the browser, simulating a client that refuses Set-Cookie.
  await context.clearCookies({ name: "orqella_app_access" });
  const jar = await browser.newContext();
  await page.route("**/blocked?__orqella_access=*", async route => {
    const url = new URL(route.request().url());
    const response = await jar.request.get(`${hub.origin}${url.pathname}${url.search}`, {
      headers: { Host: url.host }, maxRedirects: 0,
    });
    assert.equal(response.status(), 303);
    await route.fulfill({ status: 303, headers: { location: response.headers().location } });
  });
  assert.equal(await page.evaluate(() => launch("/blocked", "local", "/never")), "handoff_failed");
  assert.ok(upstream.every(req => !["/blocked", "/never"].includes(req.path)));
  assert.ok(upstream.every(req => !req.path.includes("__orqella") && !req.cookie?.includes("orqella_")));
});

test("three machines: peer-relative app and viewer launches require a live common identity", { timeout: 60000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const studio = await machine(t, { machineId: "studio", apps: true });
  const peer = await machine(t, { machineId: "owner", apps: true, permissions: ["agent", "app.open"],
    routes: [studio.routeAs("production"), studio.routeAs("stale-route", "old-id")] });
  const hub = await machine(t, { peer, routes: [studio.routeAs("different-alias")],
    web: fileURLToPath(new URL("./probe/", import.meta.url)) });
  const browser = await chromium.launch({ headless: true, executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage();
  await hub.unlock(page);
  await page.locator("output", { hasText: "mounted" }).waitFor();
  const post = (action, data) => page.request.post(`${hub.origin}/api/v1/nodes/peer/modules/sample/${action}`,
    { headers: { "X-Orqella": "1" }, data });
  const open = (node, handoff = "/pair") => post("rpc", {
    method: "app.open", params: { mount: "demo", node, handoff, path: "/view/{server_key}" },
  });
  const viewer = node => post("rpc", {
    method: "hooks.run", params: { name: "conversation.open", params: { node, session: "example" } },
  });
  const link = (node, action = "resolve", expected) => page.request.post(
    `${hub.origin}/api/v1/nodes/peer/launch-target`, {
      headers: { "X-Orqella": "1" }, data: { node, action, expected },
    });
  assert.deepEqual(await (await link("production")).json(), { node: "studio", live: true });
  assert.equal((await link("production", "prepare_wake")).status(), 409);
  assert.equal((await link("different-alias")).status(), 409);
  assert.equal((await open("production")).status(), 403);
  const revision = async node => (await (await page.request.get(
    `${hub.origin}/api/v1/nodes/${node}/modules`)).json())[0].permission_revision;
  const save = (permission_revision, permissions) => post("permissions/reviewed", { permission_revision, permissions });
  const reviewed = await revision("peer");
  const grants = ["agent", "app.open"];
  assert.equal((await save(await revision("local"), grants)).status(), 409);
  assert.equal((await open("production")).status(), 403);
  assert.equal((await save(reviewed, grants)).ok(), true);
  assert.equal((await save(reviewed, [])).status(), 409);
  for (const [requested, expected] of [["local", "peer"], ["production", "studio"]]) {
    const { result } = await (await open(requested)).json();
    assert.equal(result.node, expected);
    assert.equal(result.host, `demo.${expected}.orqella.localhost`);
    assert.equal(result.handoff, "/pair");
    assert.equal(result.path, `/view/${Buffer.from(new URL(result.url).origin).toString("base64url")}`);
    const response = await (await viewer(requested)).json();
    assert.equal(response.result.open.node, expected);
    assert.equal(response.result.open.module, "sample");
  }
  assert.equal((await open("local", "//invalid")).status(), 403);
  for (const bad of ["old-id", "Peer", "unknown"]) {
    assert.equal((await link(bad)).status(), 409);
    assert.equal((await open(bad)).status(), 409);
    assert.equal((await viewer(bad)).status(), 409);
  }
  assert.equal((await page.request.get(`${hub.origin}/api/v1/peer/launch-target/local`)).ok(), false);
  const directWake = node => page.request.post(`${hub.origin}/api/v1/nodes/${node}/wake`, { headers: { "X-Orqella": "1" } });
  assert.equal((await directWake("different-alias")).status(), 409);
  assert.equal((await directWake("peer")).status(), 409, "unverified alias does not authorize a wake");
  const awake = await (await directWake("studio")).json();
  assert.deepEqual([awake.node, awake.online, awake.sent, awake.tcp_targets], ["studio", true, 0, 0]);
  await studio.stop();
  assert.equal((await viewer("production")).status(), 409);
  assert.equal((await link("production")).status(), 409);
  assert.deepEqual(await (await link("production", "prepare_wake")).json(), { node: "studio", live: false });
  assert.equal((await link("production", "wake", "someone-else")).status(), 409);
  assert.equal((await link("old-id", "prepare_wake")).status(), 409);
  assert.equal((await page.request.get(`${hub.origin}/api/v1/peer/launch-target/studio/cached`)).ok(), false);
});
