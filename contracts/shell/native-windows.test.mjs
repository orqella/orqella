import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { webcrypto } from "node:crypto";
import vm from "node:vm";
import test from "node:test";

const source = (await readFile(new URL("../../client/crates/orqella-desktop-gateway/src/adapter.js", import.meta.url), "utf8"))
  .replace("__APP_VIEW__", "yes");

function fixture(handle = () => {}) {
  const window = new EventTarget();
  window.top = window;
  const commands = [];
  let stream;
  const fetch = async (path, options) => {
    const command = JSON.parse(options.body);
    commands.push(command);
    if (path.endsWith("/app-origin")) return Response.json({ origin: "http://127.0.0.2:4000/" });
    if (command.action === "watch") {
      return new Response(new ReadableStream({ start(controller) {
        stream = controller;
        controller.enqueue(new TextEncoder().encode("ready\n"));
      } }));
    }
    return await handle(command, options) ||
      new Response(null, { status: command.action === "reuse" ? 404 : 204 });
  };
  vm.runInNewContext(source, { window, URL, fetch, crypto: webcrypto, TextDecoder }, { timeout: 1000 });
  const bridge = window.OrqellaClient;
  return {
    window, commands, bridge,
    async open(signal, onClose = () => {}, handoff, confirm = async () => true) {
      await bridge.resolveApp({ node: "local", mount: "demo", host: "demo.orqella.localhost" }, signal);
      return bridge.openApp({ url: "http://127.0.0.2:4000/?__orqella_access=fixture", handoff },
        signal, onClose, confirm);
    },
    end() { stream?.close(); },
  };
}

test("accepted native windows survive launcher departure and stale route cancellation", async () => {
  const f = fixture();
  const control = new AbortController();
  let closed = 0;
  assert.equal(await f.open(control.signal, () => closed++), true);
  assert.deepEqual(f.commands.filter(c => c.action).map(c => c.action), ["watch", "reuse", "open", "accept"]);
  f.window.dispatchEvent(new Event("pagehide"));
  control.abort();
  assert.equal(f.commands.some(c => c.action === "close"), false);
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
  assert.deepEqual(f.commands.filter(c => c.action).map(c => c.action), ["watch", "reuse", "open", "close"]);
  f.end();
});

test("a failed handoff is never accepted and its window is closed", async () => {
  const f = fixture();
  await assert.rejects(f.open(new AbortController().signal, () => {},
    "http://127.0.0.2:4000/login", async () => false), /Sign-in was not confirmed/);
  assert.deepEqual(f.commands.filter(c => c.action).map(c => c.action), ["watch", "open", "close"]);
  f.end();
});

test("a confirmed handoff transfers lifetime only after native acknowledgement", async () => {
  const f = fixture();
  assert.equal(await f.open(new AbortController().signal, () => {},
    "http://127.0.0.2:4000/login"), true);
  assert.deepEqual(f.commands.filter(c => c.action).map(c => c.action),
    ["watch", "open", "confirm", "accept"]);
  f.window.dispatchEvent(new Event("pagehide"));
  assert.equal(f.commands.some(c => c.action === "close"), false);
  f.end();
});

test("a fresh launcher reuses an accepted native destination without another launch", async () => {
  const f = fixture(command => command.action === "reuse" ? Response.json({ id: "existing" }) : undefined);
  assert.equal(await f.open(new AbortController().signal), true);
  assert.deepEqual(f.commands.filter(c => c.action).map(c => c.action), ["watch", "reuse"]);
  assert.equal(f.commands.find(c => c.action === "reuse").url, "http://127.0.0.2:4000/");
  f.window.dispatchEvent(new Event("pagehide"));
  assert.equal(f.commands.some(c => c.action === "close"), false);
  f.end();
});

test("a lost watcher detaches accepted windows and reacquires them without reporting Close", async () => {
  let accepted;
  const f = fixture(command => {
    if (command.action === "accept") accepted = command.id;
    if (command.action === "reuse" && accepted) return Response.json({ id: accepted });
  });
  let closed = 0;
  const signal = new AbortController().signal;
  assert.equal(await f.open(signal, () => closed++), true);
  f.end();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(closed, 0);
  assert.equal(await f.open(signal, () => closed++), true);
  assert.deepEqual(f.commands.filter(c => c.action).map(c => c.action),
    ["watch", "reuse", "open", "accept", "watch", "reuse"]);
  f.end();
});
