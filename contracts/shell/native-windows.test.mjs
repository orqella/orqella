import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { webcrypto } from "node:crypto";
import vm from "node:vm";
import test from "node:test";

const source = (await readFile(new URL("../../client/crates/orqella-desktop-gateway/src/adapter.js", import.meta.url), "utf8"))
  .replace("__APP_VIEW__", "yes");
const host = "demo.orqella.localhost";
const revision = "c".repeat(64);
const destination = (overrides = {}) => ({
  hub: "studio", node: "local", machine: "studio", mount: "demo", host, binding: "b".repeat(64), ...overrides,
});
const destinationKey = (target, sessionRevision = revision) => JSON.stringify([
  "app-v1", target.hub, target.node, target.mount, target.machine, target.binding, target.host, sessionRevision,
]);
const actions = f => f.commands.filter(command => command.action).map(command => command.action);

function fixture(handle = () => {}, options = {}) {
  const window = new EventTarget();
  window.top = window;
  const commands = [];
  const requests = [];
  let stream;
  const identity = {
    session: options.session ?? { privileged: true, session_revision: revision },
    info: options.info ?? { config: { machine_id: "studio" } },
  };
  const origin = options.origin ?? { origin: "http://127.0.0.2:4000/" };
  const Signal = options.timeoutMs === undefined ? AbortSignal : {
    any: signals => AbortSignal.any(signals),
    timeout: ms => AbortSignal.timeout(Math.min(ms, options.timeoutMs)),
  };
  const fetch = async (path, init = {}) => {
    requests.push({ path, init });
    if (path === "/__orqella/session" || path === "/api/v1/info") {
      const field = path === "/__orqella/session" ? "session" : "info";
      const value = await (typeof identity[field] === "function" ? identity[field](init) : identity[field]);
      return value instanceof Response ? value : Response.json(value);
    }
    if (path.endsWith("/app-origin")) {
      const value = await (typeof origin === "function" ? origin(init) : origin);
      return value instanceof Response ? value : Response.json(value);
    }
    const command = JSON.parse(init.body);
    commands.push(command);
    if (command.action === "watch") {
      const custom = await handle(command, init);
      if (custom) return custom;
      return watchResponse();
    }
    return await handle(command, init) || new Response(null, { status: 204 });
  };
  function watchResponse() {
    return new Response(new ReadableStream({ start(controller) {
      stream = controller;
      controller.enqueue(new TextEncoder().encode("ready\n"));
    } }));
  }
  vm.runInNewContext(source, { window, URL, fetch, crypto: webcrypto, TextDecoder, AbortSignal: Signal }, { timeout: 1000 });
  const bridge = window.OrqellaClient;
  return {
    window, commands, requests, bridge, identity,
    async open(signal, onClose = () => {}, handoff, confirm = async () => true, destinationValue) {
      await bridge.resolveApp({ node: "local", mount: "demo", host }, signal);
      return bridge.openApp({
        url: "http://127.0.0.2:4000/?__orqella_access=fixture",
        ...(handoff !== undefined ? { handoff } : {}),
        ...(destinationValue !== undefined ? { destination: destinationValue } : {}),
      }, signal, onClose, confirm);
    },
    emit(id) { stream.enqueue(new TextEncoder().encode(`${id}\n`)); },
    watchResponse,
    end() { stream?.close(); },
  };
}
function pageshow(window, persisted = true) {
  const event = new Event("pageshow");
  Object.defineProperty(event, "persisted", { value: persisted });
  window.dispatchEvent(event);
}

test("accepted native windows survive launcher departure and stale route cancellation", async () => {
  const f = fixture();
  const control = new AbortController();
  let closed = 0;
  assert.equal(await f.open(control.signal, () => closed++), true);
  assert.deepEqual(actions(f), ["watch", "open", "accept"]);
  assert.equal(f.commands.find(command => command.action === "open").destination, null);
  f.window.dispatchEvent(new Event("pagehide"));
  control.abort();
  assert.equal(f.commands.some(command => command.action === "close"), false);
  f.end();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(closed, 0);
});

test("departing during a pending native launch cancels it without acceptance", async () => {
  let started, complete;
  const starting = new Promise(resolve => { started = resolve; });
  const f = fixture(command => {
    if (command.action === "open") {
      started();
      return new Promise(resolve => { complete = resolve; });
    }
  });
  const opening = f.open(new AbortController().signal);
  await starting;
  f.window.dispatchEvent(new Event("pagehide"));
  complete(new Response(null, { status: 204 }));
  assert.equal(await opening, false);
  assert.deepEqual(actions(f), ["watch", "open", "close"]);
  f.end();
});

test("a failed handoff is never accepted and its window is closed", async () => {
  const f = fixture();
  await assert.rejects(f.open(new AbortController().signal, () => {},
    "http://127.0.0.2:4000/login", async () => false), /Sign-in was not confirmed/);
  assert.deepEqual(actions(f), ["watch", "open", "close"]);
  f.end();
});

test("a confirmed handoff transfers lifetime only after native acknowledgement", async () => {
  const f = fixture();
  assert.equal(await f.open(new AbortController().signal, () => {},
    "http://127.0.0.2:4000/login"), true);
  assert.deepEqual(actions(f), ["watch", "open", "confirm", "accept"]);
  f.window.dispatchEvent(new Event("pagehide"));
  assert.equal(f.commands.some(command => command.action === "close"), false);
  f.end();
});

test("duplicate and deep-link launches always create separate native views", async () => {
  const f = fixture();
  const signal = new AbortController().signal;
  const target = destination();
  assert.equal(await f.open(signal, () => {}, undefined, undefined, target), true);
  assert.equal(await f.open(signal, () => {}, undefined, undefined, target), true);
  const deepLink = "http://127.0.0.2:4000/threads/42?__orqella_access=deep";
  assert.equal(await f.bridge.openApp({ url: deepLink, destination: target }, signal), true);
  const opens = f.commands.filter(command => command.action === "open");
  assert.equal(opens.length, 3);
  assert.equal(new Set(opens.map(command => command.id)).size, 3);
  for (const command of opens) assert.equal(command.destination, destinationKey(target));
  assert.equal(opens[2].url, deepLink);
  assert.deepEqual(actions(f), ["watch", "open", "accept", "open", "accept", "open", "accept"]);
  assert.equal(f.commands.some(command => ["reuse", "focus"].includes(command.action)), false);
  f.end();
});

test("a lost watcher detaches accepted windows and reacquires them without reporting Close", async () => {
  const f = fixture();
  let closed = 0;
  const signal = new AbortController().signal;
  assert.equal(await f.open(signal, () => closed++), true);
  const first = f.commands.find(command => command.action === "open").id;
  f.end();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(closed, 0);
  assert.equal(await f.open(signal, () => closed++), true);
  assert.deepEqual(actions(f), ["watch", "open", "accept", "watch", "open", "accept"]);
  const opens = f.commands.filter(command => command.action === "open");
  assert.notEqual(opens[1].id, first);
  f.end();
});

test("pregrant focus sends only a canonical destination key and maps HTTP 204 to true", async () => {
  let currentRevision = revision;
  const f = fixture(undefined, {
    session: () => ({ privileged: true, session_revision: currentRevision }),
    info: init => ({ config: { machine_id: "studio" } }),
  });
  const signal = new AbortController().signal;
  const local = destination();
  assert.equal(await f.bridge.focusApp(local, signal), true);
  let identity = f.requests.filter(request => request.path === "/__orqella/session" || request.path === "/api/v1/info");
  assert.deepEqual(identity.map(request => request.path), ["/__orqella/session", "/api/v1/info"]);
  for (const request of identity) {
    assert.equal(request.init.redirect, "error");
    assert.equal(request.init.cache, "no-store");
    assert.ok(request.init.signal);
    assert.equal(request.init.headers["X-Orqella"], "1");
  }
  assert.equal(identity[1].init.headers["X-Orqella-Session-Revision"], revision);
  let focus = f.commands.filter(command => command.action === "focusdestination");
  assert.equal(focus.length, 1);
  assert.deepEqual(Object.keys(focus[0]).sort(), ["action", "destination"]);
  assert.equal(focus[0].destination, destinationKey(local));
  assert.equal(focus[0].destination.includes("http"), false);
  assert.equal(focus[0].destination.includes("__orqella_access"), false);
  assert.equal(focus[0].destination.includes("/"), false);
  currentRevision = "d".repeat(64);
  const remote = destination({
    node: "peer-1", machine: "peer-1", mount: "tools",
    host: "peer-1.orqella.localhost", binding: "e".repeat(64),
  });
  assert.equal(await f.bridge.focusApp(remote, signal), true);
  focus = f.commands.filter(command => command.action === "focusdestination");
  assert.equal(focus[1].destination, destinationKey(remote, currentRevision));
  identity = f.requests.filter(request => request.path === "/__orqella/session" || request.path === "/api/v1/info");
  assert.equal(identity[3].init.headers["X-Orqella-Session-Revision"], currentRevision);
  assert.deepEqual(actions(f), ["focusdestination", "focusdestination"]);
  f.end();
});

test("pregrant focus maps HTTP 404 to false without fallback", async () => {
  const f = fixture(command => command.action === "focusdestination"
    ? new Response(null, { status: 404 }) : undefined);
  assert.equal(await f.bridge.focusApp(destination(), new AbortController().signal), false);
  assert.deepEqual(actions(f), ["focusdestination"]);
  assert.deepEqual(f.requests.map(request => request.path),
    ["/__orqella/session", "/api/v1/info", "/__orqella/native/app-view"]);
  f.end();
});

test("pregrant focus rejects uncertain replies and transport failures without fallback", async () => {
  for (const status of [200, 201, 202, 400, 409, 500, 503]) {
    const f = fixture(command => command.action === "focusdestination"
      ? new Response(null, { status }) : undefined);
    await assert.rejects(f.bridge.focusApp(destination(), new AbortController().signal),
      /App focus was not confirmed/);
    assert.deepEqual(actions(f), ["focusdestination"]);
    assert.equal(f.commands.some(command =>
      ["watch", "open", "accept", "close"].includes(command.action)), false);
    assert.equal(f.requests.some(request =>
      request.path.endsWith("/app-origin") || request.path.includes("/apps/")), false);
    f.end();
  }
  const failing = fixture(command => {
    if (command.action === "focusdestination") throw new Error("network down");
  });
  await assert.rejects(failing.bridge.focusApp(destination(), new AbortController().signal), /network down/);
  assert.deepEqual(actions(failing), ["focusdestination"]);
  failing.end();
});

test("pregrant focus honors timeout and abort during identity reads", async () => {
  {
    const f = fixture(undefined, {
      timeoutMs: 25,
      session: init => new Promise((_, reject) => {
        init.signal.addEventListener("abort", () => reject(init.signal.reason), { once: true });
      }),
    });
    await assert.rejects(f.bridge.focusApp(destination(), new AbortController().signal));
    assert.deepEqual(f.requests.map(request => request.path), ["/__orqella/session"]);
    assert.deepEqual(actions(f), []);
  }
  {
    const started = Promise.withResolvers();
    const f = fixture(undefined, {
      session: init => {
        started.resolve();
        return new Promise((_, reject) => {
          init.signal.addEventListener("abort", () => reject(init.signal.reason), { once: true });
        });
      },
    });
    const controller = new AbortController();
    const pending = f.bridge.focusApp(destination(), controller.signal);
    await started.promise;
    controller.abort();
    await assert.rejects(pending);
    assert.deepEqual(f.requests.map(request => request.path), ["/__orqella/session"]);
    assert.deepEqual(actions(f), []);
  }
});

test("pregrant focus rejects locked sessions, changed hubs and malformed descriptors", async () => {
  for (const [kind, session] of [
    ["locked", { privileged: false, session_revision: revision }],
    ["disabled", { privileged: true, dashboard: false, session_revision: revision }],
    ["reconnect", { privileged: true, session_revision: revision, reconnect_required: true }],
    ["bad revision", { privileged: true, session_revision: "not-a-digest" }],
  ]) {
    const pathCalls = [];
    const f = fixture(undefined, {
      session: () => {
        pathCalls.push("/__orqella/session");
        return session;
      },
      info: () => {
        pathCalls.push("/api/v1/info");
        return { config: { machine_id: "studio" } };
      },
    });
    await assert.rejects(f.bridge.focusApp(destination()), /Dashboard locked/);
    assert.deepEqual(f.requests.map(request => request.path), ["/__orqella/session"], kind);
    assert.deepEqual(actions(f), []);
  }
  {
    const f = fixture(undefined, {
      session: { privileged: true, session_revision: revision },
      info: { config: { machine_id: "other" } },
    });
    await assert.rejects(f.bridge.focusApp(destination()), /App computer changed/);
    assert.deepEqual(f.requests.map(request => request.path), ["/__orqella/session", "/api/v1/info"]);
    assert.deepEqual(actions(f), []);
  }
  const base = destination();
  const malformed = [
    undefined, null, {}, "destination", [],
    { ...base, hub: "local" }, { ...base, machine: "local" },
    { ...base, machine: "other" }, { ...base, node: "peer-1" },
    { ...base, node: "local", machine: "peer-1" }, { ...base, node: "peer-1", machine: "studio" },
    { ...base, hub: "studio", node: "peer-1", machine: "peer-1", mount: "bad/mount" },
    { ...base, mount: "" }, { ...base, mount: "a".repeat(97) },
    { ...base, binding: "b".repeat(63) }, { ...base, binding: "G".repeat(64) }, { ...base, binding: undefined },
    { ...base, host: "localhost" }, { ...base, host: `http://${host}` }, { ...base, host: `${host}/x` },
    { ...base, host: host.toUpperCase() }, { ...base, host: "a".repeat(254) },
    { ...base, host: "-demo.orqella.localhost" }, { ...base, host: "demo..orqella.localhost" },
    { ...base, host: "demo_x.orqella.localhost" }, { ...base, hub: "-hub" }, { ...base, hub: "a".repeat(97) },
  ];
  const f = fixture();
  for (const target of malformed) {
    await assert.rejects(f.bridge.focusApp(target, new AbortController().signal), /Invalid app destination/);
  }
  assert.deepEqual(f.requests, []);
  assert.deepEqual(f.commands, []);
});

test("pagehide during destination identity reads prevents late focus and open commands", async () => {
  for (const pending of ["session", "info"]) {
    const started = Promise.withResolvers();
    const gate = Promise.withResolvers();
    const f = fixture(undefined, {
      session: pending === "session"
        ? async () => { started.resolve(); return gate.promise; }
        : { privileged: true, session_revision: revision },
      info: pending === "info"
        ? async () => { started.resolve(); return gate.promise; }
        : { config: { machine_id: "studio" } },
    });
    const opening = f.bridge.focusApp(destination(), new AbortController().signal);
    await started.promise;
    f.window.dispatchEvent(new Event("pagehide"));
    gate.resolve(pending === "session"
      ? { privileged: true, session_revision: revision }
      : { config: { machine_id: "studio" } });
    await assert.rejects(opening, /Dashboard disconnected/);
    assert.deepEqual(actions(f), []);
  }
  for (const pending of ["session", "info"]) {
    const started = Promise.withResolvers();
    const gate = Promise.withResolvers();
    const f = fixture(undefined, {
      session: pending === "session"
        ? async () => { started.resolve(); return gate.promise; }
        : { privileged: true, session_revision: revision },
      info: pending === "info"
        ? async () => { started.resolve(); return gate.promise; }
        : { config: { machine_id: "studio" } },
    });
    const signal = new AbortController().signal;
    await f.bridge.resolveApp({ node: "local", mount: "demo", host }, signal);
    const opening = f.bridge.openApp({
      url: "http://127.0.0.2:4000/?__orqella_access=late", destination: destination(),
    }, signal);
    await started.promise;
    f.window.dispatchEvent(new Event("pagehide"));
    gate.resolve(pending === "session"
      ? { privileged: true, session_revision: revision }
      : { config: { machine_id: "studio" } });
    await assert.rejects(opening, /Dashboard disconnected/);
    assert.deepEqual(actions(f), []);
    assert.equal(f.requests.some(request => request.path.endsWith("/app-view")), false);
    f.end();
  }
  const f = fixture();
  f.window.dispatchEvent(new Event("pagehide"));
  await assert.rejects(f.bridge.focusApp(destination()), /Dashboard disconnected/);
  await assert.rejects(f.bridge.openApp({
    url: "http://127.0.0.2:4000/?__orqella_access=retired", destination: destination(),
  }, new AbortController().signal), /Dashboard disconnected/);
  assert.deepEqual(f.requests, []);
  assert.deepEqual(f.commands, []);
});

test("openApp binds a fresh destination key to the leased node, mount and host", async () => {
  let currentRevision = revision;
  const f = fixture(undefined, {
    session: () => ({ privileged: true, session_revision: currentRevision }),
    info: init => {
      assert.equal(init.headers["X-Orqella-Session-Revision"], currentRevision);
      return { config: { machine_id: "studio" } };
    },
  });
  const signal = new AbortController().signal;
  await f.bridge.resolveApp({ node: "local", mount: "demo", host }, signal);
  const target = destination();
  const before = f.requests.length;
  assert.equal(await f.bridge.openApp({
    url: "http://127.0.0.2:4000/?__orqella_access=once", destination: target,
  }, signal), true);
  assert.deepEqual(f.requests.slice(before)
    .map(request => request.path)
    .filter(path => path === "/__orqella/session" || path === "/api/v1/info"),
  ["/__orqella/session", "/api/v1/info"]);
  const first = f.commands.find(command => command.action === "open");
  assert.equal(first.destination, destinationKey(target));
  currentRevision = "d".repeat(64);
  assert.equal(await f.bridge.openApp({
    url: "http://127.0.0.2:4000/?__orqella_access=twice", destination: target,
  }, signal), true);
  const opens = f.commands.filter(command => command.action === "open");
  assert.equal(opens[1].destination, destinationKey(target, currentRevision));
  assert.notEqual(opens[1].id, opens[0].id);
  assert.equal(opens.every(command =>
    !command.destination.includes("__orqella_access") && !command.destination.includes("http")), true);
  assert.deepEqual(actions(f), ["watch", "open", "accept", "open", "accept"]);
  f.end();
});

test("openApp refuses destinations that do not match the leased origin", async () => {
  for (const target of [
    destination({ mount: "other" }),
    destination({ host: "other.orqella.localhost" }),
    destination({ node: "peer-1", machine: "peer-1" }),
  ]) {
    const f = fixture();
    const signal = new AbortController().signal;
    await f.bridge.resolveApp({ node: "local", mount: "demo", host }, signal);
    const before = f.requests.length;
    assert.equal(await f.bridge.openApp({
      url: "http://127.0.0.2:4000/?__orqella_access=mismatch", destination: target,
    }, signal), false);
    assert.equal(f.requests.length, before);
    assert.deepEqual(actions(f), []);
  }
  {
    const f = fixture();
    const signal = new AbortController().signal;
    await f.bridge.resolveApp({ node: "local", mount: "demo", host }, signal);
    await assert.rejects(f.bridge.openApp({
      url: "http://127.0.0.2:4000/?__orqella_access=malformed",
      destination: destination({ binding: "short" }),
    }, signal), /Invalid app destination/);
    assert.deepEqual(actions(f), []);
    assert.equal(f.requests.some(request =>
      request.path === "/__orqella/session" || request.path === "/api/v1/info"), false);
  }
});

test("openApp with a destination refuses locked sessions and changed hubs before opening", async () => {
  for (const [session, info, expected] of [
    [{ privileged: false, session_revision: revision }, { config: { machine_id: "studio" } }, /Dashboard locked/],
    [{ privileged: true, session_revision: revision }, { config: { machine_id: "other" } }, /App computer changed/],
  ]) {
    const f = fixture(undefined, { session, info });
    const signal = new AbortController().signal;
    await f.bridge.resolveApp({ node: "local", mount: "demo", host }, signal);
    await assert.rejects(f.bridge.openApp({
      url: "http://127.0.0.2:4000/?__orqella_access=locked", destination: destination(),
    }, signal), expected);
    assert.deepEqual(actions(f), []);
    assert.equal(f.requests.some(request => request.path.endsWith("/app-view")), false);
    f.end();
  }
});

test("focus and later launches never transfer the original accepted close callback", async () => {
  const f = fixture();
  const signal = new AbortController().signal;
  const target = destination();
  let firstClosed = 0, secondClosed = 0;
  assert.equal(await f.open(signal, () => firstClosed++, undefined, undefined, target), true);
  const firstId = f.commands.find(command => command.action === "open").id;
  assert.equal(await f.bridge.focusApp(target, signal), true);
  assert.equal(f.commands.some(command => command.action === "open" && command.id !== firstId), false);
  assert.equal(await f.open(signal, () => secondClosed++, undefined, undefined, target), true);
  const opens = f.commands.filter(command => command.action === "open");
  assert.notEqual(opens[1].id, firstId);
  assert.deepEqual(actions(f),
    ["watch", "open", "accept", "focusdestination", "open", "accept"]);
  f.emit(firstId);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(firstClosed, 1);
  assert.equal(secondClosed, 0);
  f.emit(opens[1].id);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(firstClosed, 1);
  assert.equal(secondClosed, 1);
  f.end();
});

test("BFCache restore permits new focus and open only after fresh identity", async () => {
  let currentRevision = revision;
  const f = fixture(undefined, {
    session: () => ({ privileged: true, session_revision: currentRevision }),
    info: init => {
      assert.equal(init.headers["X-Orqella-Session-Revision"], currentRevision);
      return { config: { machine_id: "studio" } };
    },
  });
  const signal = new AbortController().signal;
  f.window.dispatchEvent(new Event("pagehide"));
  pageshow(f.window, false);
  await assert.rejects(f.bridge.focusApp(destination(), signal), /Dashboard disconnected/);
  assert.deepEqual(f.requests, []);
  assert.deepEqual(actions(f), []);
  pageshow(f.window, true);
  currentRevision = "e".repeat(64);
  const target = destination();
  assert.equal(await f.bridge.focusApp(target, signal), true);
  assert.deepEqual(f.requests.map(request => request.path),
    ["/__orqella/session", "/api/v1/info", "/__orqella/native/app-view"]);
  assert.equal(f.commands.at(-1).action, "focusdestination");
  assert.equal(f.commands.at(-1).destination, destinationKey(target, currentRevision));
  await f.bridge.resolveApp({ node: "local", mount: "demo", host }, signal);
  assert.equal(await f.bridge.openApp({
    url: "http://127.0.0.2:4000/?__orqella_access=restored", destination: target,
  }, signal), true);
  assert.deepEqual(actions(f), ["focusdestination", "watch", "open", "accept"]);
  const open = f.commands.find(command => command.action === "open");
  assert.equal(open.destination, destinationKey(target, currentRevision));
  assert.equal(f.requests.filter(request =>
    request.path === "/__orqella/session" || request.path === "/api/v1/info").length, 4);
  f.end();
});

test("BFCache restore keeps accepted windows without Close or transferred callbacks", async () => {
  const f = fixture();
  const signal = new AbortController().signal;
  const target = destination();
  let firstClosed = 0, secondClosed = 0;
  assert.equal(await f.open(signal, () => firstClosed++, undefined, undefined, target), true);
  const firstId = f.commands.find(command => command.action === "open").id;
  f.window.dispatchEvent(new Event("pagehide"));
  pageshow(f.window, true);
  assert.equal(f.commands.some(command => command.action === "close"), false);
  assert.equal(await f.bridge.focusApp(target, signal), true);
  assert.equal(await f.open(signal, () => secondClosed++, undefined, undefined, target), true);
  const opens = f.commands.filter(command => command.action === "open");
  assert.equal(opens.length, 2);
  assert.notEqual(opens[1].id, firstId);
  assert.equal(f.commands.some(command => command.action === "close"), false);
  assert.deepEqual(actions(f), [
    "watch", "open", "accept", "focusdestination", "open", "accept",
  ]);
  f.emit(firstId);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(firstClosed, 1);
  assert.equal(secondClosed, 0);
  f.emit(opens[1].id);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(firstClosed, 1);
  assert.equal(secondClosed, 1);
  f.end();
});

test("BFCache restore keeps pending identity and watcher operations stale", async () => {
  for (const pending of ["session", "info"]) {
    const started = Promise.withResolvers();
    const gate = Promise.withResolvers();
    const f = fixture(undefined, {
      session: pending === "session"
        ? async () => { started.resolve(); return gate.promise; }
        : { privileged: true, session_revision: revision },
      info: pending === "info"
        ? async () => { started.resolve(); return gate.promise; }
        : { config: { machine_id: "studio" } },
    });
    const focus = f.bridge.focusApp(destination(), new AbortController().signal);
    await started.promise;
    f.window.dispatchEvent(new Event("pagehide"));
    pageshow(f.window, true);
    gate.resolve(pending === "session"
      ? { privileged: true, session_revision: revision }
      : { config: { machine_id: "studio" } });
    await assert.rejects(focus, /Dashboard disconnected/);
    assert.deepEqual(actions(f), []);
    assert.equal(f.requests.some(request => request.path.endsWith("/app-view")), false);
  }
  for (const pending of ["session", "info"]) {
    const started = Promise.withResolvers();
    const gate = Promise.withResolvers();
    const f = fixture(undefined, {
      session: pending === "session"
        ? async () => { started.resolve(); return gate.promise; }
        : { privileged: true, session_revision: revision },
      info: pending === "info"
        ? async () => { started.resolve(); return gate.promise; }
        : { config: { machine_id: "studio" } },
    });
    const signal = new AbortController().signal;
    await f.bridge.resolveApp({ node: "local", mount: "demo", host }, signal);
    const opening = f.bridge.openApp({
      url: "http://127.0.0.2:4000/?__orqella_access=stale", destination: destination(),
    }, signal);
    await started.promise;
    f.window.dispatchEvent(new Event("pagehide"));
    pageshow(f.window, true);
    gate.resolve(pending === "session"
      ? { privileged: true, session_revision: revision }
      : { config: { machine_id: "studio" } });
    await assert.rejects(opening, /Dashboard disconnected/);
    assert.deepEqual(actions(f), []);
    assert.equal(f.requests.some(request => request.path.endsWith("/app-view")), false);
    f.end();
  }
  {
    const started = Promise.withResolvers();
    let completeWatch;
    const f = fixture(command => {
      if (command.action === "watch") {
        started.resolve();
        return new Promise(resolve => { completeWatch = () => resolve(f.watchResponse()); });
      }
    });
    const signal = new AbortController().signal;
    await f.bridge.resolveApp({ node: "local", mount: "demo", host }, signal);
    const opening = f.bridge.openApp({
      url: "http://127.0.0.2:4000/?__orqella_access=watcher",
    }, signal);
    await started.promise;
    f.window.dispatchEvent(new Event("pagehide"));
    pageshow(f.window, true);
    completeWatch();
    await assert.rejects(opening, /Dashboard disconnected/);
    assert.deepEqual(actions(f), ["watch"]);
    f.end();
  }
});

test("BFCache restore rejects a stale late origin allocation without leasing", async () => {
  const started = Promise.withResolvers();
  const gate = Promise.withResolvers();
  const f = fixture(undefined, {
    origin: async () => {
      started.resolve();
      return gate.promise;
    },
  });
  const signal = new AbortController().signal;
  const resolving = f.bridge.resolveApp({ node: "local", mount: "demo", host }, signal);
  await started.promise;
  f.window.dispatchEvent(new Event("pagehide"));
  pageshow(f.window, true);
  gate.resolve({ origin: "http://127.0.0.2:4000/" });
  await assert.rejects(resolving, /Dashboard disconnected/);
  assert.equal(await f.bridge.openApp({
    url: "http://127.0.0.2:4000/?__orqella_access=unleased",
  }, signal), false);
  assert.deepEqual(actions(f), []);
  assert.equal(f.requests.some(request => request.path.endsWith("/app-view")), false);
});
