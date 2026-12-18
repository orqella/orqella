import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import vm from "node:vm";

const source = readFileSync(new URL("../../src/assets/sdk.js", import.meta.url), "utf8");

function harness({ hash = "", pathname = "/m/demo/index.html", websocket = true } = {}) {
  const sent = [];
  const listeners = [];
  const appended = [];
  const prepended = [];
  const removed = [];
  const documents = [];
  const timers = new Map();
  const diagnostics = [];
  const clock = { now: 0 };

  class FakeCustomEvent {
    constructor(type, init = {}) {
      this.type = type;
      this.detail = init.detail;
    }
  }

  class FakeWebSocket {
    static CONNECTING = 0;
    static OPEN = 1;
    static CLOSING = 2;
    static CLOSED = 3;

    constructor(url, protocols) {
      this.url = url;
      this.protocols = protocols;
      this.sent = sent;
    }
  }

  const parent = {
    postMessage(message, targetOrigin) {
      sent.push({ message, targetOrigin });
    },
  };
  const window = {
    crypto: { randomUUID: () => "test-document" },
    location: new URL(`http://orqella.localhost:9477${pathname}${hash}`),
    scrollY: 0,
    addEventListener(type, callback) {
      listeners.push({ type, callback });
    },
    WebSocket: websocket ? FakeWebSocket : undefined,
  };
  const document = {
    readyState: "complete",
    documentElement: { dataset: {} },
    scrollingElement: { scrollTop: 0 },
    querySelectorAll(selector) {
      assert.equal(selector, 'link[rel="stylesheet"]');
      return documents.slice();
    },
    head: {
      appendChild(node) {
        appended.push(node);
      },
    },
    createElement(tag) {
      return { tag, href: "", onload: null, cloneNode() { return { ...this }; } };
    },
    dispatchEvent(event) {
      return event;
    },
    addEventListener() {},
  };
  const context = vm.createContext({
    window,
    document,
    location: window.location,
    parent,
    URL,
    performance: { now: () => clock.now },
    console: { error: (...args) => diagnostics.push(args.join(" ")) },
    setTimeout(callback, ms) {
      if (ms >= 30000) timers.set(callback, ms);
      else callback();
      return callback;
    },
    clearTimeout(callback) { timers.delete(callback); },
    CustomEvent: FakeCustomEvent,
  });
  vm.runInContext(source, context);
  const readyMessages = sent.splice(0);

  const dispatch = (data, ...ports) => {
    for (const listener of listeners) {
      if (listener.type === "message") {
        listener.callback({ source: parent, data, ports });
      }
    }
  };
  const scroll = (target) => {
    for (const listener of listeners) {
      if (listener.type === "scroll") {
        listener.callback({ target });
      }
    }
  };
  return {
    window,
    document,
    parent,
    sent,
    timers,
    diagnostics,
    clock,
    emit(type, event) {
      for (const listener of listeners) if (listener.type === type) listener.callback(event);
    },
    dispatch,
    scroll,
    appended,
    prepended,
    removed,
    documents,
    readyMessages,
    FakeWebSocket,
  };
}

test("recovery cancellation can precede frame focus without stealing a later edit", () => {
  for (const outcome of ["return", "expired", "new input", "disconnected", "removed"]) {
    const h = harness();
    const port = { postMessage() {}, close() {} };
    h.dispatch({ type: "orqella:init" }, port);
    port.onmessage({ data: { type: "orqella:context", recoveryShortcut: true,
      context: { module: { id: "demo" }, node: { id: "local" }, surface: "page" } } });
    let focused = true, restored = 0;
    h.document.hasFocus = () => focused;
    const input = { isConnected: true, focus() { restored++; } };
    h.document.activeElement = input;
    h.emit("keydown", { isTrusted: true, shiftKey: true, ctrlKey: true, code: "Period",
      preventDefault() {}, stopImmediatePropagation() {} });
    focused = false;
    h.document.activeElement = h.document.body = {};
    port.onmessage({ data: { type: "orqella:recovery-cancel" } });
    assert.equal(restored, 0);
    if (outcome === "expired") h.clock.now += 2000;
    if (outcome === "new input") h.document.activeElement = {};
    if (outcome === "removed") input.isConnected = false;
    if (outcome === "disconnected") port.onmessage({ data: { type: "orqella:disconnected" } });
    focused = true;
    h.emit("focus");
    h.emit("focus");
    assert.equal(restored, Number(outcome === "return"), outcome);
  }
});

test("private context receipt, replacement and stale-port refusal are document scoped", async () => {
  const h = harness({ hash: "#__orqella_frame=abc" });
  const api = h.window.orqella;
  const contexts = [], ready = [];
  api.onContext(value => contexts.push(value));
  api.ready(value => ready.push(value));
  const context = { module: { id: "demo" }, surface: "settings", node: { id: "local" } };
  function connect() {
    const messages = [];
    const port = { postMessage: message => messages.push(message), close() { this.closed = true; } };
    h.dispatch({ type: "orqella:init" }, port);
    return { messages, port, update: context => port.onmessage({ data: { type: "orqella:context", context } }) };
  }
  const first = connect();
  const pending = api.call("storage.set", { value: 1 });
  for (const value of [null, [], {}, { ...context, node: { id: "peer" } }]) first.update(value);
  h.dispatch({ type: "orqella:init", context });
  assert.deepEqual(first.messages, []);
  assert.equal(api.context, null);
  first.update(context);
  first.update({ ...context, surface: "page" });
  first.update({ ...context, module: { id: "other" } });
  assert.deepEqual(first.messages.map(m => m.type), ["orqella:request", "orqella:context-ready"]);
  const second = connect();
  await assert.rejects(pending, /disconnected/);
  assert.ok(first.port.closed);
  first.update(context);
  second.update(context);
  second.update(context);
  assert.deepEqual(second.messages.map(m => m.type), ["orqella:context-ready"]);
  assert.deepEqual(ready, [context]);
  assert.deepEqual(contexts, [context, context, context]);
  assert.equal(h.timers.size, 0);
});

test("a missed announcement can be recovered; broken callbacks never strand context or calls", async () => {
  const h = harness({ hash: "#__orqella_frame=frame" });
  const api = h.window.orqella;
  h.dispatch({ type: "orqella:ping", nonce: "stale" });
  assert.equal(h.sent.length, 0);
  h.dispatch({ type: "orqella:ping", nonce: "frame" });
  assert.equal(h.sent.pop().message.documentId, "test-document");
  const observed = [];
  const fail = () => { throw new Error("private detail"); };
  api.onContext(fail);
  api.ready(async () => fail());
  api.ready(ctx => observed.push(ctx.module.id));
  const queued = api.call("module.info");
  const messages = [];
  const port = { postMessage: data => messages.push(data), close() {} };
  h.dispatch({ type: "orqella:init" }, port);
  const context = { module: { id: "demo" }, node: { id: "local" }, surface: "overview" };
  port.onmessage({ data: { type: "orqella:context", context } });
  h.dispatch({ type: "orqella:ping", nonce: "frame" });
  api.ready(fail);
  assert.deepEqual(observed, ["demo"]);
  assert.equal(h.sent.length, 0);
  assert.deepEqual(messages.map(m => m.type), ["orqella:request", "orqella:context-ready"]);
  port.onmessage({ data: { type: "orqella:response", id: messages[0].id, ok: true, result: "done" } });
  assert.equal(await queued, "done");
  assert.equal(h.diagnostics.length, 3);
  assert.ok(h.diagnostics.every(text => !text.includes("private")));
});

test("requests are queued until init and carry the frame nonce", async () => {
  const h = harness({ hash: "#__orqella_frame=nonce%201" });
  assert.equal(h.readyMessages.at(-1).message.type, "orqella:frame-ready");
  assert.equal(h.readyMessages.at(-1).message.nonce, "nonce 1");
  const pending = h.window.orqella.call("module.info", { x: 1 });
  assert.equal(h.sent.length, 0);
  h.dispatch({ type: "orqella:init", context: { theme: "signal", module: { id: "demo" } } });
  await Promise.resolve();
  assert.equal(h.sent.length, 1);
  const request = h.sent[0].message;
  assert.equal(request.type, "orqella:request");
  assert.equal(request.method, "module.info");
  assert.deepEqual(request.params, { x: 1 });
  assert.equal(request.nonce, "nonce 1");
  assert.equal(h.window.orqella.context.theme, "signal");
  assert.equal(h.document.documentElement.dataset.orqellaTheme, "signal");
  h.dispatch({ type: "orqella:response", id: request.id, ok: true, result: { ok: true } });
  assert.deepEqual(await pending, { ok: true });
});

test("ready callbacks run immediately or after init", () => {
  const h = harness();
  const seen = [];
  h.window.orqella.ready((context) => seen.push(context));
  assert.equal(seen.length, 0);
  h.dispatch({ type: "orqella:init", context: { theme: "daybreak" } });
  assert.deepEqual(seen, [{ theme: "daybreak" }]);
  h.window.orqella.ready((context) => seen.push(context));
  assert.equal(seen.length, 2);
  h.window.orqella.onContext((context) => seen.push(context));
  h.dispatch({ type: "orqella:context", context: { theme: "foundry" } });
  assert.deepEqual(h.window.orqella.context, { theme: "foundry" });
});

test("queued and sent calls expire exactly once, without replay or credential fallback", async () => {
  const h = harness({ hash: "#__orqella_ws=expired" });
  const api = h.window.orqella;
  const pending = Array.from({ length: 64 }, () => api.call("agent.start"));
  await assert.rejects(api.call("agent.start"), /Too many/);
  const expired = Promise.all(pending.map(p => assert.rejects(p, /did not connect/)));
  for (const fn of h.timers.keys()) { h.timers.delete(fn); fn(); }
  await expired;
  h.dispatch({ type: "orqella:init", context: { ws_token: "fresh" } });
  assert.equal(h.sent.length, 0);
  const socket = () => new URL(new h.window.WebSocket("ws://orqella.localhost:9477/m/demo/ws/live").url);
  assert.equal(socket().searchParams.get("__orqella_ws"), "fresh");
  const sent = api.call("agent.start");
  const [timer] = h.timers.keys();
  h.timers.delete(timer);
  timer();
  await assert.rejects(sent, /before retrying/);
  h.dispatch({ type: "orqella:response", id: h.sent[0].message.id, ok: true });
  h.dispatch({ type: "orqella:context", context: { ws_token: "" } });
  assert.equal(socket().search, "");
  const last = api.call("agent.status");
  h.dispatch({ type: "orqella:disconnected" });
  await assert.rejects(last, /disconnected/);
  await assert.rejects(api.call("module.info"), /disconnected/);
  assert.equal(h.timers.size, 0);
  assert.equal(h.sent.length, 2);
});

test("failed responses reject with the daemon error", async () => {
  const h = harness();
  h.dispatch({ type: "orqella:init", context: {} });
  const pending = h.window.orqella.call("system.metrics", {});
  await Promise.resolve();
  const request = h.sent[0].message;
  h.dispatch({
    type: "orqella:response",
    id: request.id,
    ok: false,
    error: "permission denied",
  });
  await assert.rejects(pending, /permission denied/);
});

test("hook helpers use the generic host API", async () => {
  const h = harness();
  h.dispatch({ type: "orqella:init", context: {} });
  const listed = h.window.orqella.hooks.list();
  await Promise.resolve();
  assert.equal(h.sent.at(-1).message.method, "hooks.list");
  h.dispatch({ type: "orqella:response", id: h.sent.at(-1).message.id, ok: true, result: [] });
  assert.deepEqual(await listed, []);

  const ran = h.window.orqella.hooks.run("agent.prompt", { prompt: "hi" });
  await Promise.resolve();
  const request = h.sent.at(-1).message;
  assert.equal(request.method, "hooks.run");
  assert.equal(request.params.name, "agent.prompt");
  assert.equal(request.params.params.prompt, "hi");
  h.dispatch({ type: "orqella:response", id: request.id, ok: true, result: { job: 1 } });
  assert.deepEqual(await ran, { job: 1 });
});

test("module websocket URLs receive the frame token but other URLs do not", () => {
  const h = harness({ hash: "#__orqella_ws=ws-secret" });
  const socket = new h.window.WebSocket("ws://orqella.localhost:9477/m/terminal/ws/terminal");
  const target = new URL(socket.url);
  assert.equal(target.searchParams.get("__orqella_ws"), "ws-secret");
  assert.equal(target.pathname, "/m/terminal/ws/terminal");

  const remote = new h.window.WebSocket(
    "ws://orqella.localhost:9477/n/laptop/m/terminal/ws/terminal",
  );
  assert.equal(new URL(remote.url).searchParams.get("__orqella_ws"), "ws-secret");

  const app = new h.window.WebSocket("ws://orqella.localhost:9477/p/opencode/ws");
  assert.equal(new URL(app.url).searchParams.has("__orqella_ws"), false);

  const external = new h.window.WebSocket("wss://evil.example/m/demo/ws");
  assert.equal(external.url, "wss://evil.example/m/demo/ws");

  const existing = new h.window.WebSocket(
    "ws://orqella.localhost:9477/m/demo/ws?__orqella_ws=already",
  );
  assert.equal(new URL(existing.url).searchParams.get("__orqella_ws"), "already");
});

test("Home Screen sockets keep the frame's scope only on the selected machine and module", () => {
  const root = "/n/laptop/m/demo/";
  const scoped = `${root}~oq-link-${"a".repeat(32)}/`;
  const h = harness({ hash: "#__orqella_ws=ws-secret", pathname: `${scoped}index.html` });
  const socket = (path) => new URL(new h.window.WebSocket(`ws://${h.window.location.host}${path}`).url);
  assert.equal(socket(`${root}ws/live`).pathname, `${scoped}ws/live`);
  assert.equal(socket(`${scoped}ws/live`).pathname, `${scoped}ws/live`);
  assert.equal(socket(`${root}ws/live`).searchParams.get("__orqella_ws"), "ws-secret");
  for (const path of ["/m/demo/ws/live", "/n/laptop/m/other/ws/live", "/n/other/m/demo/ws/live"]) {
    assert.equal(socket(path).pathname, path);
  }
});

test("context updates refresh the theme stylesheet in place with a cache bust", () => {
  const h = harness();
  const oldParent = {
    insertBefore(node, ref) {
      h.prepended.push({ node, ref });
    },
  };
  const oldLink = {
    href: "http://orqella.localhost:9477/assets/theme.css",
    dataset: {},
    isConnected: true,
    parentNode: oldParent,
    cloneNode() {
      return { href: "", dataset: {}, onload: null, remove() {} };
    },
    remove() {
      h.removed.push(this);
    },
  };
  h.documents.push(oldLink);
  h.dispatch({ type: "orqella:init", context: { theme: "dark", theme_id: "nocturne" } });
  h.dispatch({ type: "orqella:context", context: { theme: "dark", theme_id: "nocturne" } });
  assert.equal(h.prepended.length, 0);
  h.dispatch({ type: "orqella:context", context: { theme: "dark", theme_id: "signal" } });
  assert.equal(h.appended.length, 0);
  assert.equal(h.prepended.length, 1);
  assert.equal(h.prepended[0].ref, oldLink);
  assert.match(h.prepended[0].node.href, /^\/assets\/theme\.css\?v=\d+$/);
  h.prepended[0].node.onload();
  assert.deepEqual(h.removed, [oldLink]);
});

test("scroll state follows an inner scroller and the document", () => {
  const h = harness();
  h.sent.length = 0;
  const scroller = {
    nodeType: 1,
    scrollTop: 0,
    scrollHeight: 800,
    clientHeight: 400,
    isConnected: true,
    parentElement: null,
  };

  scroller.scrollTop = 120;
  h.scroll(scroller);
  assert.equal(h.sent.at(-1)?.message.type, "orqella:scroll");
  assert.equal(h.sent.at(-1)?.message.atTop, false);

  scroller.scrollTop = 0;
  h.scroll(scroller);
  assert.equal(h.sent.at(-1)?.message.atTop, true);

  h.window.scrollY = 120;
  h.scroll(h.document);
  assert.equal(h.sent.at(-1)?.message.atTop, false);

  h.window.scrollY = 0;
  h.scroll(h.document);
  assert.equal(h.sent.at(-1)?.message.atTop, true);
});
