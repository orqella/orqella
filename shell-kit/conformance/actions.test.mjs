import assert from "node:assert/strict";
import { test } from "node:test";
import { createFullscreen, createMicrophone, dispatchModuleRequest, openExternal, openModuleChannel, permissionReview } from "../surfaces.js";

test("external links: a background caller cannot launch or replay a dismissed offer", async () => {
  const launches = [];
  const frame = { isConnected: true };
  const host = { navigator: { userActivation: { isActive: true } }, document: { activeElement: {} },
    OrqellaClient: { openExternal(url) { launches.push(url); return true; } } };
  const source = new AbortController();
  let offered, dismissed = 0;
  const options = { host, frame, signal: source.signal,
    offer(value) { offered = value; return () => { dismissed++; }; } };
  for (const url of ["data:text/plain,hi", "https://user@bad.test/", "/relative", "invalid"]) {
    await assert.rejects(openExternal(url, options), { code: "url" });
  }
  const url = "https://news.test:444/path?private";
  assert.deepEqual(await openExternal(url, options), { ok: false, pending: true });
  assert.equal(offered.host, "news.test:444");
  assert.deepEqual(launches, []);
  assert.ok(offered.open());
  assert.equal(offered.open(), false);
  host.document.activeElement = frame;
  assert.deepEqual(await openExternal(url, options), { ok: true });
  host.navigator.userActivation.isActive = false;
  assert.equal((await openExternal(url, options)).pending, true);
  assert.equal(offered.open(), false);
  host.navigator.userActivation.isActive = true;
  host.document.activeElement = null;
  const delayed = openExternal(url, options);
  source.abort();
  host.document.activeElement = frame;
  await assert.rejects(delayed, { name: "AbortError" });
  assert.equal(offered.open(), false);
  assert.deepEqual(launches, [url, url]);
  assert.equal(dismissed, 2);
});

test("fullscreen is document-owned and disposal compensates even for an unacknowledged native entry", async () => {
  const changes = [], calls = [];
  const host = { document: new EventTarget(), OrqellaClient: {
    async fullscreen(enabled, signal) {
      calls.push(enabled);
      if (calls.length === 1) return new Promise(() => {});
      return !signal.aborted;
    },
  } };
  const ui = createFullscreen({ host, changed: value => changes.push(value) });
  const original = new AbortController(), next = new AbortController();
  const opening = ui.request({ enabled: true }, original);
  await Promise.resolve();
  original.abort();
  assert.deepEqual(await opening, { ok: false });
  assert.deepEqual(await ui.request({ enabled: true }, next), { ok: true });
  assert.deepEqual(await ui.request({ enabled: false }, original), { ok: false });
  assert.deepEqual(calls, [true, false, true]);
  assert.equal(changes.at(-1), true);
  next.abort();
  await ui.request({ enabled: false }, next);
  assert.deepEqual(calls, [true, false, true, false]);
  assert.equal(changes.at(-1), false);
  ui.dispose();
});

test("review pins the machine and policy, distinguishes pending changes and never infers consent", async () => {
  const calls = [];
  const target = { id: "peer", savePermissions: (id, body) => calls.push({ id, body }) };
  const module = {
    id: "files", remote_node: "peer", permission_revision: "a".repeat(64),
    backend: "sidecar", backend_sandbox: true, backend_sandbox_effective: false,
    permissions: ["node.proxy.manage:docs", "backend", "mcp"], granted_permissions: ["node.proxy.manage:docs"],
    pending_permissions: ["mcp", "backend"], mcp: { enabled: true, tools: [{ name: "write", mutating: true }] },
    permission_changes: { added: ["mcp"], removed: ["agent"], backend_policy_changed: true },
  };
  assert.throws(() => permissionReview({ ...target, id: "local" }, module), { code: "target" });
  const review = permissionReview(target, module);
  module.permission_revision = undefined;
  module.mcp.tools.length = 0;
  assert.equal(review.rows[0].mount, "docs");
  assert.ok(review.rows[0].granted && review.rows[0].managesProxy);
  assert.ok(review.rows[2].added && review.rows[2].pending);
  assert.ok(review.policyChanged && review.unsandboxed && review.sandboxRequested);
  assert.deepEqual(review.removed, ["agent"]);
  assert.equal(review.tools[0].mutating, true);
  await assert.rejects(permissionReview(target, module).save([]), { code: "unsupported" });
  await assert.rejects(review.save(["agent"]), { code: "permissions" });
  await assert.rejects(review.save(["backend"]), { code: "sandbox" });
  await assert.rejects(review.save([], { signal: AbortSignal.abort() }), { name: "AbortError" });
  assert.deepEqual(calls, []);
  await review.save(["backend"], { acknowledgeUnsandboxed: true });
  assert.deepEqual(calls, [{ id: "files", body: {
    permission_revision: "a".repeat(64), permissions: ["backend"], sandbox_acknowledged: true,
  } }]);
});

function fixture() {
  const tracks = [];
  const recorders = [];
  class Recorder {
    static isTypeSupported(type) { return type === "audio/webm"; }
    constructor(_stream, { mimeType }) {
      this.mimeType = mimeType;
      recorders.push(this);
    }
    start() { this.state = "recording"; }
    stop() {
      this.state = "inactive";
      this.ondataavailable?.({ data: new Blob(["clip"]) });
      this.onstop?.();
    }
  }
  const env = { isSecureContext: true, MediaRecorder: Recorder, navigator: { mediaDevices: {
    async getUserMedia() {
      const track = { stop() { this.stopped = true; } };
      tracks.push(track);
      return { getTracks: () => [track], getAudioTracks: () => [track] };
    },
  } } };
  const microphone = createMicrophone(env);
  const permissions = ["media.record", "fs.pick", "agent"];
  const grant_ids = { "media.record": "recording", "fs.pick": "picker" };
  const module = { enabled: true, id: "voice", remote_node: "peer", version: "1", permissions, granted_permissions: permissions, grant_ids };
  const detail = { enabled: true, manifest: module, granted_permissions: permissions, grant_ids };
  const target = { id: "peer", detail: async () => detail, rpc: assert.fail };
  const call = (owner, method, params, handlers = {}) => dispatchModuleRequest({
    target, module, request: { method, params }, signal: owner.signal, microphone, handlers,
  });
  return { call, target, env, detail, tracks, recorders, microphone };
}

test("live channel releases only the affected microphone on grant rotation", { timeout: 3000 }, async t => {
  const { call, detail, tracks, microphone } = fixture();
  let port;
  const channel = openModuleChannel({
    frame: { isConnected: true, contentWindow: { postMessage(_, __, ports) { [port] = ports; } } },
    origin: "null", nonce: "probe", isCurrent: () => true,
    request: ({ method }, signal) => call({ signal }, method),
  });
  t.after(() => { channel.close(); port.close(); microphone.cancelAll(); });
  const update = () => channel.update({ module: { id: "voice", granted_permissions: detail.granted_permissions } }, detail.grant_ids);
  const record = () => new Promise(resolve => {
    port.onmessage = ({ data }) => {
      if (data.type === "orqella:response") resolve(data);
    };
    port.postMessage({ type: "orqella:request", method: "media.record.start", id: "start", nonce: "probe" });
  });
  update();
  assert.equal((await record()).ok, true);
  detail.grant_ids["fs.pick"] = "new-picker";
  update();
  assert.ok(!tracks[0].stopped);
  detail.grant_ids["media.record"] = "reapproved";
  update();
  assert.ok(tracks[0].stopped);
  assert.equal((await record()).ok, true);
  channel.pause();
  assert.ok(tracks[1].stopped);
});

test("only the originating document can stop a recording; revocation discards the clip", async t => {
  const { call, detail, tracks, microphone } = fixture();
  t.after(() => microphone.cancelAll());
  const page = new AbortController();
  const card = new AbortController();
  const oldReader = globalThis.FileReader;
  globalThis.FileReader = class {
    readAsDataURL() { this.result = "data:audio/webm;base64,Y2xpcA=="; this.onload(); }
  };
  t.after(() => { globalThis.FileReader = oldReader; });
  await call(page, "media.record.start");
  await assert.rejects(call(card, "media.record.stop"), /not recording/);
  assert.ok(!tracks[0].stopped);
  assert.deepEqual(await call(page, "media.record.stop"), { audio: "Y2xpcA==", mime: "audio/webm", size: 4 });
  assert.ok(tracks[0].stopped);
  await call(card, "media.record.start");
  detail.granted_permissions = [];
  await assert.rejects(call(card, "media.record.stop"), /media.record/);
  assert.ok(tracks[1].stopped);
  await assert.rejects(call(page, "media.record.start"), /media.record/);
  assert.equal(tracks.length, 2);
});

test("size and duration cutoffs immediately stop the tracks and reject partial clips", async t => {
  const { call, tracks, recorders, microphone } = fixture();
  t.after(() => microphone.cancelAll());
  const owner = new AbortController();
  const timers = new Map();
  const original = globalThis.setTimeout;
  globalThis.setTimeout = (fn, ms) => { timers.set(ms, fn); };
  t.after(() => { globalThis.setTimeout = original; });
  await call(owner, "media.record.start");
  recorders[0].ondataavailable({ data: { size: 20 * 1024 * 1024 } });
  assert.ok(tracks[0].stopped);
  await assert.rejects(call(owner, "media.record.stop"), /20 MiB/);
  await call(owner, "media.record.start");
  timers.get(300000)();
  assert.ok(tracks[1].stopped);
  await assert.rejects(call(owner, "media.record.stop"), /five-minute/);
});

test("withdrawn browser grants stay withdrawn after rapid reapproval", async t => {
  const { call, detail, tracks, microphone } = fixture();
  t.after(() => microphone.cancelAll());
  const owner = new AbortController();
  await assert.rejects(call(owner, "system.pick_directory", {}, {
    "system.pick_directory": () => {
      detail.grant_ids = { ...detail.grant_ids, "fs.pick": "replacement" };
      return { path: "/private" };
    },
  }), { code: "permission" });
  await call(owner, "media.record.start");
  const stopped = new Promise(resolve => { tracks[0].stop = resolve; });
  detail.grant_ids = { ...detail.grant_ids, "media.record": "replacement" };
  await stopped;
  await assert.rejects(call(owner, "media.record.stop"), { code: "permission" });
});

test("self-navigation requires a page and projects only a checked inner path", async () => {
  const { call, detail } = fixture();
  const owner = new AbortController();
  const open = path => call(owner, "module.open", { path, module: "other", node: "local" },
    { "module.open": params => ({ ok: true, ...params, private: "private" }) });
  await assert.rejects(open("/"), { code: "unsupported" });
  detail.manifest.has_page = true;
  for (const path of [false, "//other", "/%252e%252e/other", "/a\\b", "/#hash"]) {
    await assert.rejects(open(path), { code: "path" });
  }
  assert.deepEqual(await open("/?session=one"), { ok: true, module: "voice", path: "/?session=one" });
});

test("navigation cancels an outstanding permission prompt and releases a late stream", async () => {
  const { call, env, tracks, recorders } = fixture();
  const owner = new AbortController();
  const { getUserMedia } = env.navigator.mediaDevices;
  let grant;
  const prompted = new Promise(resolve => {
    env.navigator.mediaDevices.getUserMedia = () => new Promise(accept => {
      grant = accept;
      resolve();
    });
  });
  const started = call(owner, "media.record.start");
  await prompted;
  owner.abort();
  await assert.rejects(started, { name: "AbortError" });
  grant(await getUserMedia());
  await Promise.resolve();
  assert.ok(tracks[0].stopped);
  assert.equal(recorders.length, 0);
});

test("peer picker is machine-scoped, checks the live grant twice and projects only the path", async () => {
  const { call, detail } = fixture();
  const owner = new AbortController();
  const pick = (node, handler) => call(owner, "system.pick_directory", { node }, { "system.pick_directory": handler });
  await assert.rejects(pick("other", assert.fail), { code: "scope" });
  assert.deepEqual(await pick("local", ({ node }) => {
    assert.equal(node, "peer");
    return { path: "/work", children: ["private"] };
  }), { path: "/work" });
  await assert.rejects(pick("peer", () => {
    detail.granted_permissions = [];
    return { path: "/work" };
  }), { code: "permission" });
});

test("peer module navigation never selects a cached, changed or display-name destination", async () => {
  const { call, target } = fixture();
  const owner = new AbortController();
  const events = [];
  let online = false, destination = "studio", cancel = false;
  target.launchTarget = async ({ action, node, expected }, signal) => {
    signal.throwIfAborted();
    events.push(action);
    assert.equal(node, "peer-alias");
    if (action === "resolve") {
      if (!online) throw Object.assign(new Error("verify manually"), { status: 409 });
      return { node: destination, live: true };
    }
    if (action === "prepare_wake") return { node: "studio", live: false };
    assert.equal(expected, "studio");
    online = true;
    return { node: "studio", ok: true, online };
  };
  const open = (params = {}) => call(owner, "modules.open", {
    module: "notes", node: "peer-alias", node_name: "Wrong", wake: true, ...params,
  }, {
    "modules.open": link => { events.push("open"); return { ok: true, ...link }; },
    "modules.wake": async ({ node, start }) => {
      assert.equal(node, "studio");
      if (cancel) return false;
      await start();
      await assert.rejects(start(), { code: "target" });
      return true;
    },
  });
  await assert.rejects(open({ path: "/../invalid" }), { code: "path" });
  await assert.rejects(open({ wake: false }), /verify manually/);
  assert.deepEqual(events.splice(0), ["resolve"]);
  cancel = true;
  await assert.rejects(open(), { code: "cancelled" });
  assert.deepEqual(events.splice(0), ["resolve", "prepare_wake"]);
  cancel = false;
  destination = "replacement";
  await assert.rejects(open(), { code: "target" });
  assert.deepEqual(events.splice(0), ["resolve", "prepare_wake", "wake", "resolve"]);
  online = false;
  destination = "studio";
  assert.deepEqual(await open(), { ok: true, module: "notes", path: "/", node: "studio", woke: true });
  assert.deepEqual(events.splice(0), ["resolve", "prepare_wake", "wake", "resolve", "open"]);
  assert.equal((await open({ node: "local" })).node, "peer");
  assert.deepEqual(events.splice(0), ["open"]);
  target.launchTarget = async () => {
    owner.abort();
    return { node: "studio", live: true };
  };
  await assert.rejects(open(), { name: "AbortError" });
  assert.deepEqual(events, []);
});

test("a failed viewer launch returns the accepted job without resubmitting or exposing the link", async () => {
  const { call, target } = fixture();
  let submissions = 0;
  target.rpc = async () => {
    submissions++;
    return { result: { job: "existing", open: { app: { handoff: "/one-use" } } } };
  };
  const result = await call(new AbortController(), "hooks.run", { name: "agent.prompt", params: { open: true } }, {
    "hook.open": () => { throw new Error("private redirect"); },
  });
  assert.deepEqual(result, { job: "existing", open_error: "Could not open the conversation viewer." });
  assert.equal(submissions, 1);
});
