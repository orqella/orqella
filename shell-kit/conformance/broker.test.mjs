import assert from "node:assert/strict";
import { test } from "node:test";
import { createModuleBroker, nestedDocument } from "../broker.js";

function fixture(t, fetch, transport) {
  const previous = { location: globalThis.location, fetch: globalThis.fetch };
  Object.assign(globalThis, { location: new URL("https://hub.example/"), fetch });
  const scope = { id: "demo", remote_node: "peer", enabled: true, ws_token: "private" };
  const broker = createModuleBroker({ module: scope, origin: "https://module.example", surface: "overview",
    nonce: "current", isCurrent: () => true, transport });
  const ports = [];
  function connect(message = {}) {
    const { port1, port2 } = new MessageChannel();
    ports.push(port1);
    broker.receive({ type: "orqella:module-broker", module: "demo", nonce: "current", ...message }, port2);
    return port1;
  }
  t.after(() => {
    broker.close();
    for (const port of ports) port.close();
    Object.assign(globalThis, previous);
  });
  return { broker, connect };
}

test("nested documents: permit only this module's static HTML on its own machine", async t => {
  const fetched = [];
  fixture(t, async (url, options) => {
    fetched.push(url);
    assert.equal(options.redirect, "error");
    assert.equal(options.credentials, "same-origin");
    return new Response("<!doctype html><p>guest</p>", { headers: { "Content-Type": "text/html" } });
  });
  const module = { id: "demo", remote_node: "peer" };
  const read = path => nestedDocument(module, path, new AbortController().signal);
  for (const path of ["/m/other/page.html", "/n/other/m/demo/page.html", "/api/v1/a.html", "/assets/themes/x.html",
    "/m/demo/media/token/page.html", "/m/demo/%77s/x.html", "/m/demo/../other/x.html",
    "/m/demo/%252e%252e/x.html", "/m/demo/b.js", "/m/demo/a.html?__orqella_ws=value"]) {
    await assert.rejects(read(path), /Invalid nested/);
  }
  assert.deepEqual(fetched, []);
  const html = await read("/m/demo/ui/guest.html?name=a%2Bb");
  assert.deepEqual(fetched, ["/n/peer/m/demo/ui/guest.html?name=a%2Bb"]);
  assert.match(html, /^<!doctype html><script>window.__ORQELLA_MODULE_URL="\/n\/peer\/m\/demo\/ui\/guest.html\?name=a%2Bb"/);
  assert.ok(html.endsWith("<p>guest</p>"));
});

test("broker: peer paths, filtered binary ranges, redirect refusal and byte budgets", { timeout: 5000 }, async t => {
  const requests = [];
  let cancelled = 0;
  const { connect } = fixture(t, async (url, options) => {
    requests.push({ url, options });
    if (url.endsWith("redirect")) throw new TypeError("secret redirect");
    if (url.endsWith("large")) return new Response(new ReadableStream({
      cancel() { cancelled++; },
    }), { headers: { "Content-Length": String(33 << 20) } });
    if (url.endsWith("chunked")) {
      const block = new Uint8Array(1 << 20);
      return new Response(new ReadableStream({
        pull(controller) { controller.enqueue(block); },
        cancel() { cancelled++; },
      }));
    }
    return new Response(new Uint8Array([0, 255]), { status: 206, headers: {
      "Content-Type": "application/octet-stream", "Content-Range": "bytes 1-2/4",
      "Set-Cookie": "private", "X-Private": "private", "Location": "https://other.example",
    } });
  });
  const port = connect();
  let next = 0;
  async function request(path, extra = {}) {
    const id = String(++next);
    const reply = new Promise(resolve => { port.onmessage = event => resolve(event.data); });
    port.postMessage({ type: "http.request", id, path, ...extra });
    const response = await reply;
    assert.equal(response.id, id);
    assert.equal(response.type, "http.response");
    return response;
  }
  for (const path of ["/api/v1/info", "/n/another/m/demo/page", "/m/other/", "/m/demo/%252e%252e/api"]) {
    assert.equal((await request(path)).status, 403);
  }
  assert.equal((await request("/m/demo/", { method: "TRACE" })).status, 405);
  assert.equal((await request("/m/demo/", { method: "POST", body: "bad" })).status, 413);
  assert.equal(requests.length, 0);
  const response = await request("/m/demo/café?key=a%2Bb", { headers: {
    Cookie: "private", "X-Orqella": "1", Authorization: "private", Range: "bytes=1-2",
  } });
  assert.equal(response.status, 206);
  assert.deepEqual([...new Uint8Array(response.body)], [0, 255]);
  assert.deepEqual(response.headers, { "content-range": "bytes 1-2/4", "content-type": "application/octet-stream" });
  assert.equal(requests[0].url, "/n/peer/m/demo/caf%C3%A9?key=a%2Bb");
  assert.deepEqual(requests[0].options.headers, { Range: "bytes=1-2" });
  assert.equal(requests[0].options.redirect, "error");
  for (const path of ["large", "chunked"]) assert.equal((await request(`/m/demo/${path}`)).status, 413);
  assert.equal(cancelled, 2);
  const rejected = await request("/m/demo/redirect");
  assert.equal(rejected.status, 502);
  assert.ok(!JSON.stringify(rejected).includes("secret"));
});

test("broker pause settles reads, denies new requests and never replays them on resume", { timeout: 5000 }, async t => {
  const started = Promise.withResolvers();
  const paths = [];
  const { connect, broker } = fixture(t, async (url, { signal }) => {
    paths.push(url);
    if (url.endsWith("stall")) {
      started.resolve(signal);
      return new Promise((_, reject) => signal.addEventListener("abort", reject, { once: true }));
    }
    return new Response("fresh");
  });
  const port = connect();
  function send(id) {
    return new Promise(resolve => {
      port.onmessage = ({ data }) => resolve(data);
      port.postMessage({ type: "http.request", method: "GET", path: "/m/demo/" + id, id });
    });
  }
  const stale = send("stall");
  const signal = await started.promise;
  broker.pause();
  assert.equal(signal.aborted, true);
  assert.equal((await stale).status, 503);
  assert.equal((await send("paused")).status, 503);
  broker.resume();
  assert.equal((await send("fresh")).status, 200);
  assert.deepEqual(paths, ["/n/peer/m/demo/stall", "/n/peer/m/demo/fresh"]);
});

test("broker: bounded stalled requests, duplicate IDs, stale registrations and teardown", { timeout: 5000 }, async t => {
  const signals = [];
  const { connect, broker } = fixture(t, (_, { signal }) => {
    signals.push(signal);
    return new Promise((_, reject) => signal.addEventListener("abort", reject, { once: true }));
  });
  function send(port, id) {
    port.postMessage({ type: "http.request", id: String(id), method: "POST", path: "/m/demo/submit" });
  }
  send(connect({ nonce: "old" }), 0);
  send(connect({ module: "other" }), 0);
  const port = connect();
  const busy = new Promise(resolve => { port.onmessage = event => resolve(event.data); });
  send(port, 1);
  for (let i = 1; i <= 33; i++) send(port, i);
  assert.deepEqual(await busy, { type: "http.response", id: "33", status: 429, body: null, headers: {} });
  assert.equal(signals.length, 32);
  assert.ok(signals.every(s => !s.aborted));
  port.postMessage({ type: "request.cancel", id: "4" });
  await new Promise(resolve => signals[3].addEventListener("abort", resolve, { once: true }));
  assert.equal(signals.filter(s => s.aborted).length, 1);
  const replacement = connect();
  assert.ok(signals.every(s => s.aborted));
  const response = new Promise(resolve => { replacement.onmessage = event => resolve(event.data); });
  send(port, 34);
  send(replacement, 34);
  replacement.postMessage({ type: "http.request", path: "/api/v1/info", id: "35" });
  assert.equal((await response).status, 403);
  assert.equal(signals.length, 33);
  broker.close();
  broker.close();
  assert.ok(signals.every(s => s.aborted));
});

test("bound transports own initial documents, nested HTML and filtered requests without ambient fetch", { timeout: 5000 }, async t => {
  const calls = [];
  const transport = {
    async fetch(path, init) {
      assert.equal(this, transport);
      calls.push({ path, init });
      return new Response("<p>view-owned</p>", { headers: { "Content-Type": "text/html" } });
    },
    socket() { throw new Error("Unused"); },
  };
  const { broker, connect } = fixture(t, () => { throw new Error("Ambient fetch is unavailable"); }, transport);
  const initial = new MessageChannel();
  t.after(() => initial.port1.close());
  const ready = new Promise(resolve => { initial.port1.onmessage = ({ data }) => resolve(data); });
  broker.receive({ type: "orqella:module-bootstrap", module: "demo", node: "peer", nonce: "current",
    surface: "overview", path: "/" }, initial.port2);
  assert.deepEqual(await ready, { type: "orqella:module-document", html: "<p>view-owned</p>" });
  const nested = await nestedDocument({ id: "demo", remote_node: "peer" }, "/m/demo/nested.html",
    new AbortController().signal, transport);
  assert.ok(nested.endsWith("<p>view-owned</p>"));
  const port = connect();
  const response = new Promise(resolve => { port.onmessage = ({ data }) => resolve(data); });
  port.postMessage({ type: "http.request", id: "one", path: "/m/demo/data", method: "POST",
    body: new Uint8Array([7]).buffer, headers: { Cookie: "discarded", "Content-Type": "text/plain" } });
  assert.equal((await response).status, 200);
  assert.deepEqual(calls.map(call => call.path), ["/n/peer/m/demo/overview", "/n/peer/m/demo/nested.html", "/n/peer/m/demo/data"]);
  assert.ok(calls.every(call => call.init.redirect === "error"));
  assert.deepEqual(calls[2].init.headers, { "Content-Type": "text/plain" });
  assert.throws(() => createModuleBroker({ transport: { fetch() {} } }), /Invalid module transport/);
});

test("async socket opens are view-bound, cancel on pause, and cannot attach a late socket", { timeout: 5000 }, async t => {
  const started = Promise.withResolvers(), release = Promise.withResolvers();
  let signal, closed = 0, sent = 0;
  const socket = new EventTarget();
  Object.assign(socket, { readyState: 1, protocol: "chat", send() { sent++; }, close() { closed++; } });
  const { broker, connect } = fixture(t, () => { throw new Error("Ambient fetch"); }, {
    fetch() { throw new Error("Unused"); },
    async socket(path, protocols, options) {
      assert.equal(path, "/n/peer/m/demo/ws/live?__orqella_ws=private");
      assert.deepEqual(protocols, ["chat"]);
      signal = options.signal;
      started.resolve();
      await release.promise;
      return socket;
    },
  });
  const port = connect();
  const reply = new Promise(resolve => { port.onmessage = ({ data }) => resolve(data); });
  port.postMessage({ type: "ws.open", id: "stream", path: "/m/demo/ws/live", protocols: ["chat"] });
  await started.promise;
  broker.pause();
  assert.equal(signal.aborted, true);
  assert.deepEqual(await reply, { type: "ws.event", id: "stream", event: "close", code: 1006, clean: false });
  const lateClosed = Promise.withResolvers();
  socket.close = () => { closed++; lateClosed.resolve(); };
  release.resolve();
  await lateClosed.promise;
  broker.resume();
  const settled = new Promise(resolve => { port.onmessage = ({ data }) => resolve(data); });
  port.postMessage({ type: "ws.send", id: "stream", kind: "text", data: "old input" });
  port.postMessage({ type: "http.request", id: "barrier", path: "/api/v1/info" });
  assert.equal((await settled).status, 403);
  assert.equal(closed, 1);
  assert.equal(sent, 0);
});
