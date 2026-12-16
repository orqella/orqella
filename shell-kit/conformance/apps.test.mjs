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
