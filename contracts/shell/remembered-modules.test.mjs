import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { webcrypto } from "node:crypto";
import vm from "node:vm";
import test from "node:test";

const source = (await readFile(new URL("../../client/crates/orqella-desktop-gateway/src/adapter.js", import.meta.url), "utf8"))
  .replaceAll("__SHORTCUT__", "")
  .replace("__REMEMBERED_MODULE_VIEWS__", "yes");
const action = "11111111-1111-4111-8111-111111111111";
const revision = "a".repeat(64);

function withAbort(promise, signal) {
  if (!signal) return Promise.resolve(promise);
  if (signal.aborted) return Promise.reject(signal.reason);
  return new Promise((resolve, reject) => {
    const abort = () => reject(signal.reason);
    signal.addEventListener("abort", abort, { once: true });
    Promise.resolve(promise).then(value => {
      signal.removeEventListener("abort", abort);
      resolve(value);
    }, error => {
      signal.removeEventListener("abort", abort);
      reject(error);
    });
  });
}

function fixture(handler, options = {}) {
  const window = new EventTarget();
  window.top = window;
  let currentRevision = options.revision ?? revision;
  let machine = options.machine ?? "studio";
  const calls = [];
  let sessionReads = 0;
  const fetch = (path, init = {}) => withAbort((async () => {
    calls.push({ path, init, body: init.body ? JSON.parse(init.body) : null });
    if (path === "/__orqella/session") {
      sessionReads++;
      if (options.session) return await options.session(init, { sessionReads });
      return Response.json({ authenticated: true, privileged: true, dashboard: true,
        reconnect_required: false, session_revision: currentRevision });
    }
    if (path === "/api/v1/info") {
      return Response.json({ config: { machine_id: machine } });
    }
    if (path === "/__orqella/native/remembered-modules") {
      assert.equal(init.headers["X-Orqella-Native"], "fixture-token");
      if (options.nativeError) throw options.nativeError;
      const body = JSON.parse(init.body);
      const result = await handler(body, {
        get revision() { return currentRevision; },
        setRevision(value) { currentRevision = value; },
        setMachine(value) { machine = value; },
      });
      if (result instanceof Response) return result;
      if (result?.error) return Response.json({ error: result.error }, { status: result.status ?? 503 });
      return Response.json(result);
    }
    throw new Error(`unexpected request ${path}`);
  })(), init.signal);
  vm.runInNewContext(source.replace("__NATIVE_TOKEN__", "fixture-token"), {
    window, URL, fetch, crypto: webcrypto, TextDecoder, AbortSignal,
  }, { timeout: 1000 });
  return {
    window,
    bridge: window.OrqellaClient,
    calls,
    sessionReads: () => sessionReads,
    commands: () => calls.filter(call => call.path.endsWith("/remembered-modules")).map(call => call.body),
    setRevision(value) { currentRevision = value; },
    setMachine(value) { machine = value; },
  };
}

const summary = { action, module: "sample", label: "Sample", phase: "remembered",
  localPurgeComplete: true, hubRevokeComplete: true };

test("remembered module adapter exposes a distinct capability and guards every operation with fresh Home context", async () => {
  const replies = {
    availability: { available: true, reason: "ready" },
    list: [summary],
    status: summary,
    review: { action, module: "sample", resourceName: "Sample", permissions: ["backend"], expiresInSecs: 120 },
    confirm: { action, phase: "remembered" },
    reconcile: { action, phase: "pending" },
    cancel: { action, canceled: true },
    open: { state: "opened", action },
    forget: { action, phase: "pending", localPurgeComplete: true, hubRevokeComplete: false },
    retryForget: { action, phase: "forgotten", localPurgeComplete: true, hubRevokeComplete: true },
  };
  const f = fixture(body => replies[body.command]);
  const bridge = f.bridge;
  assert.equal(bridge.rememberedModuleViews, true);
  assert.equal(bridge.openApp, undefined);
  assert.equal(bridge.focusApp, undefined);
  const signal = new AbortController().signal;
  const plain = value => JSON.parse(JSON.stringify(value));
  assert.deepEqual(plain(await bridge.rememberedModuleAvailability(signal)), replies.availability);
  assert.deepEqual(plain(await bridge.listRememberedModules(signal)), [summary]);
  assert.deepEqual(plain(await bridge.statusRememberedModule(action, signal)), summary);
  assert.deepEqual(plain(await bridge.reviewRememberedModule({ module: "sample", label: "Sample",
    permissions: ["admin"], receipt: "forged" }, signal)), replies.review);
  assert.deepEqual(plain(await bridge.confirmRememberedModule(action, signal)), replies.confirm);
  assert.deepEqual(plain(await bridge.reconcileRememberedModule(action, signal)), replies.reconcile);
  assert.deepEqual(plain(await bridge.cancelRememberedModule(action, signal)), { action, canceled: true });
  assert.deepEqual(plain(await bridge.openRememberedModule({ module: "sample", duplicate: false,
    hub: "http://evil.invalid", credential: "secret" }, signal)), replies.open);
  assert.deepEqual(plain(await bridge.openRememberedModule({ action, module: "sample", duplicate: true }, signal)), replies.open);
  assert.deepEqual(plain(await bridge.forgetRememberedModule(action, signal)), replies.forget);
  assert.deepEqual(plain(await bridge.retryRememberedModuleForget(action, signal)), replies.retryForget);

  const commands = f.commands();
  assert.equal(commands.length, 11);
  const home = JSON.stringify(["remembered-v1", "studio", revision]);
  for (const command of commands) {
    assert.equal(command.home, home);
    assert.equal(command.home.includes("http"), false);
    assert.equal(command.home.includes("secret"), false);
    assert.deepEqual(Object.keys(command).filter(key =>
      ["hub", "url", "credential", "receipt", "permissions"].includes(key)), []);
  }
  assert.equal(f.sessionReads(), commands.length * 2);
  assert.equal(f.calls.some(call => call.path.endsWith("/app-view")), false);
  assert.equal(f.calls.some(call => call.path.endsWith("/app-origin")), false);
  assert.equal(commands[3].label, "Sample");
  assert.equal(commands[7].duplicate, false);
  assert.equal(commands[8].duplicate, true);
  assert.equal(commands[8].action, action);
});

test("remembered module adapter rejects invalid input before any native call", async () => {
  const f = fixture(() => { throw new Error("must not be called"); });
  const signal = new AbortController().signal;
  for (const [invoke, code] of [
    [() => f.bridge.openRememberedModule({ module: "../escape" }, signal), "invalid_input"],
    [() => f.bridge.openRememberedModule({ module: "local" }, signal), "invalid_input"],
    [() => f.bridge.openRememberedModule({ module: "sample", duplicate: "yes" }, signal), "invalid_input"],
    [() => f.bridge.confirmRememberedModule("not-a-uuid", signal), "invalid_input"],
    [() => f.bridge.reviewRememberedModule({ module: "sample", label: "bad\u0000label" }, signal), "invalid_input"],
  ]) {
    await assert.rejects(invoke(), error => error.code === code);
  }
  assert.equal(f.commands().length, 0);
  assert.equal(f.calls.length, 0);
});

test("remembered module adapter maps truthful keychain, cleanup and review errors", async () => {
  for (const [code, status] of [["keychain_unavailable", 503], ["cleanup_pending", 409],
    ["review_changed", 409], ["forget_pending", 409], ["unsupported", 501]]) {
    const f = fixture(() => ({ status, error: { code, message: `safe ${code}` } }));
    await assert.rejects(f.bridge.reviewRememberedModule({ module: "sample" }, new AbortController().signal),
      error => error.code === code && error.message === `safe ${code}`);
    assert.deepEqual(Object.keys(f.commands()[0]).sort(), ["command", "home", "module"]);
  }
  const invalid = fixture(() => ({ ok: "not-a-list" }));
  await assert.rejects(invalid.bridge.listRememberedModules(new AbortController().signal),
    error => error.code === "unavailable");
  const unauthorized = fixture(() => ({}), { session: () => Response.json({
    authenticated: false, privileged: false, dashboard: true, reconnect_required: false,
    session_revision: revision,
  }) });
  await assert.rejects(unauthorized.bridge.listRememberedModules(new AbortController().signal),
    error => error.code === "unauthorized");
  assert.equal(unauthorized.commands().length, 0);
});

test("remembered module adapter discards pending responses after Home revision change, navigation or abort", async () => {
  const rotating = fixture((body, state) => {
    if (body.command === "list") {
      state.setRevision("b".repeat(64));
      return [summary];
    }
    return [];
  });
  await assert.rejects(rotating.bridge.listRememberedModules(new AbortController().signal),
    error => error.code === "connection_changed");

  let release;
  const held = new Promise(resolve => { release = resolve; });
  const leaving = fixture(body => body.command === "status" ? held : []);
  const pending = leaving.bridge.statusRememberedModule(action, new AbortController().signal);
  while (leaving.commands().length === 0) await new Promise(resolve => setImmediate(resolve));
  leaving.window.dispatchEvent(new Event("pagehide"));
  release(summary);
  await assert.rejects(pending, error => error.code === "unavailable");

  let abortRelease;
  const abortHeld = new Promise(resolve => { abortRelease = resolve; });
  const aborting = fixture(body => body.command === "status" ? abortHeld : []);
  const controller = new AbortController();
  const abortPending = aborting.bridge.statusRememberedModule(action, controller.signal);
  while (aborting.commands().length === 0) await new Promise(resolve => setImmediate(resolve));
  controller.abort();
  await assert.rejects(abortPending, error => error.name === "AbortError");
  abortRelease(summary);
});

test("remembered module adapter rejects cross-wired action/module echoes", async () => {
  const other = "22222222-2222-4222-8222-222222222222";
  for (const [command, reply, invoke] of [
    ["status", { ...summary, action: other }, (bridge, signal) => bridge.statusRememberedModule(action, signal)],
    ["confirm", { action: other, phase: "remembered" }, (bridge, signal) => bridge.confirmRememberedModule(action, signal)],
    ["reconcile", { action: other, phase: "pending" }, (bridge, signal) => bridge.reconcileRememberedModule(action, signal)],
    ["forget", { action: other, phase: "pending", localPurgeComplete: true, hubRevokeComplete: false },
      (bridge, signal) => bridge.forgetRememberedModule(action, signal)],
    ["retryForget", { action: other, phase: "forgotten", localPurgeComplete: true, hubRevokeComplete: true },
      (bridge, signal) => bridge.retryRememberedModuleForget(action, signal)],
    ["review", { action, module: "other", resourceName: "Sample", permissions: ["backend"], expiresInSecs: 120 },
      (bridge, signal) => bridge.reviewRememberedModule({ module: "sample" }, signal)],
    ["open", { state: "focused", action: other },
      (bridge, signal) => bridge.openRememberedModule({ action, module: "sample" }, signal)],
    ["open", { state: "opened" },
      (bridge, signal) => bridge.openRememberedModule({ module: "sample" }, signal)],
  ]) {
    const f = fixture(body => body.command === command ? reply : (command === "open" ? reply : summary));
    await assert.rejects(invoke(f.bridge, new AbortController().signal),
      error => error.code === "unavailable", command);
  }
});

test("remembered module adapter aligns authoritative UTF-8 byte, resource, permission and list bounds", async () => {
  const longName = "é".repeat(256); // 512 UTF-8 bytes
  const manyPermissions = Array.from({ length: 256 }, (_, index) => `${String(index).padStart(3, "0")}-${"p".repeat(252)}`);
  const largeList = Array.from({ length: 4096 }, (_, index) => ({
    ...summary, action: `${String(index + 1).padStart(8, "0")}-1111-4111-8111-111111111111`,
  }));
  const replies = {
    review: { action, module: "sample", resourceName: longName, permissions: manyPermissions, expiresInSecs: 120 },
    list: largeList,
  };
  const f = fixture(body => replies[body.command]);
  const signal = new AbortController().signal;
  const review = await f.bridge.reviewRememberedModule({ module: "sample", label: "" }, signal);
  assert.equal(review.resourceName.length, 256);
  assert.equal(review.permissions.length, 256);
  assert.equal(f.commands()[0].label, "");
  assert.equal((await f.bridge.listRememberedModules(signal)).length, 4096);

  for (const invoke of [
    bridge => bridge.reviewRememberedModule({ module: "sample", label: "é".repeat(101) }, signal),
    bridge => bridge.reviewRememberedModule({ module: "sample", label: "bad\u0085label" }, signal),
  ]) {
    const rejected = fixture(() => { throw new Error("must not be called"); });
    await assert.rejects(invoke(rejected.bridge), error => error.code === "invalid_input");
    assert.equal(rejected.commands().length, 0);
  }
  for (const reply of [
    { action, module: "sample", resourceName: "x".repeat(513), permissions: [], expiresInSecs: 120 },
    { action, module: "sample", resourceName: "Sample", permissions: Array.from({ length: 257 }, () => "p"), expiresInSecs: 120 },
    { action, module: "sample", resourceName: "Sample", permissions: ["x".repeat(257)], expiresInSecs: 120 },
  ]) {
    const bad = fixture(body => body.command === "review" ? reply : []);
    await assert.rejects(bad.bridge.reviewRememberedModule({ module: "sample" }, signal),
      error => error.code === "unavailable");
  }
  const tooMany = fixture(body => body.command === "list"
    ? Array.from({ length: 4097 }, () => summary) : []);
  await assert.rejects(tooMany.bridge.listRememberedModules(signal), error => error.code === "unavailable");
});

test("remembered module adapter maps native transport failures to stable unavailable and preserves abort semantics", async () => {
  const network = fixture(() => { throw new Error("must not be called"); },
    { nativeError: new TypeError("network down") });
  await assert.rejects(network.bridge.listRememberedModules(new AbortController().signal),
    error => error.code === "unavailable");
  const preserved = fixture(() => { throw new Error("must not be called"); },
    { nativeError: Object.assign(new Error("session changed"), { code: "connection_changed" }) });
  await assert.rejects(preserved.bridge.listRememberedModules(new AbortController().signal),
    error => error.code === "connection_changed");
});
