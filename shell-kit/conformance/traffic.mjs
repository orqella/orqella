// Compare the requests the two packaged shells actually construct to the
// published inventory. Retain only operation IDs, never fixture URLs or data.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

async function load() {
  let dir = fileURLToPath(new URL("../contracts/", import.meta.url));
  const build = !existsSync(join(dir, "operations.json"));
  if (build) dir = await mkdtemp(join(tmpdir(), "traffic-"));
  try {
    if (build) execFileSync(process.execPath, [
      fileURLToPath(new URL("../../contracts/shell/compile.mjs", import.meta.url)), dir,
    ]);
    const protocols = JSON.parse(await readFile(join(dir, "protocols.json")));
    const operations = JSON.parse(await readFile(join(dir, "operations.json")))
      .concat(protocols.gateways.desktop.native)
      .map(op => ({ ...op, segments: op.path.split("/") }))
      .sort((a, b) => Number(a.path.includes("{*")) - Number(b.path.includes("{*")) ||
        a.path.split("{").length - b.path.split("{").length || b.path.length - a.path.length);
    return { operations, protocols };
  } finally {
    if (build) await rm(dir, { recursive: true, force: true });
  }
}

let inventory;
export async function trafficRecorder(t, client = "browser", required = ["hub.info"]) {
  const { operations, protocols } = await (inventory ??= load());
  const seen = new Set(), errors = new Set();
  t.after(() => {
    assert.deepEqual([...errors], [], "Dashboard request drift");
    for (const id of required) assert.ok(seen.has(id), `No ${id} captured`);
  });
  return (url, method, rawHeaders) => {
    if (client === "connect" && protocols.gateways.connect.privateQuery.some(key => url.searchParams.has(key))) {
      errors.add("Connect marker reached daemon");
    }
    const path = url.pathname.split("/");
    const op = operations.find(op => (op.method === method || op.method === "ANY") &&
      (path.length === op.segments.length || (op.path.includes("{*") && path.length > op.segments.length)) &&
      op.segments.every((part, i) => part === path[i] || (part.startsWith("{") && path[i])));
    if (!op || op.deprecated || op.debugOnly || (!["public", "shell", "chooser", "document", "resource", "transport", "media",
      "bootstrap", "native", "serve"].includes(op.audience) && !(client === "desktop" && op.audience === "client-only"))) {
      return errors.add(`Unexpected ${op?.id ?? "operation"}`);
    }
    seen.add(op.id);
    const headers = new Headers(rawHeaders);
    for (const [key, value] of Object.entries(op.headers)) {
      const actual = headers.get(key);
      if (!actual || (!value.startsWith("<") && actual !== value)) errors.add(`${op.id}: missing ${key}`);
    }
    if (op.audience !== "shell") return;
    if (op.request && headers.get("Content-Type")?.split(";")[0] !== op.request) errors.add(`${op.id}: content type`);
    for (const key of url.searchParams.keys()) {
      if (!Object.hasOwn(op.query?.properties ?? {}, key)) errors.add(`${op.id}: unknown query parameter`);
    }
    for (const key of op.query?.required ?? []) {
      if (!url.searchParams.has(key)) errors.add(`${op.id}: missing ${key}`);
    }
  };
}

export async function checkTraffic(t, page, origin, client, required) {
  const record = await trafficRecorder(t, client, required);
  page.on("request", request => {
    const url = new URL(request.url());
    if (url.origin === origin) record(url, request.method(), request.headers());
  });
}

// Observe the host side of disposable synthetic frames only. Keep names and
// ordering, never a nonce, document, request ID, body, URL or context value.
export async function observeWire(page) {
  const { protocols } = await (inventory ??= load());
  await page.addInitScript(({ messages, context }) => {
    if (window !== top) return;
    const traces = new Map(), errors = new Set(), watched = new WeakSet();
    function check(record, fields, name, ports) {
      for (const [key, type] of Object.entries(fields)) {
        if (typeof type !== "string" || type.endsWith("?")) continue;
        if (key === "$transfer" ? !ports?.length : record?.[key] === undefined) errors.add(`${name}: missing ${key}`);
      }
    }
    function record(port, data, ports) {
      const type = data?.type;
      if (!Object.hasOwn(messages, type)) return;
      check(data, messages[type].fields, type, ports);
      if (type === "orqella:context") {
        check(data.context, context, "context");
        for (const key of ["module", "node"]) check(data.context?.[key], context[key], key);
      }
      if (!traces.has(port)) traces.set(port, []);
      traces.get(port).push(type);
    }
    function watch(port) {
      if (watched.has(port)) return;
      watched.add(port);
      port.addEventListener("message", e => record(port, e.data, e.ports));
    }
    // Register before the host's onmessage can synchronously deny a request.
    // Adding a listener does not start delivery or take ownership of port2.
    window.MessageChannel = class extends MessageChannel {
      constructor() { super(); watch(this.port1); }
    };
    window.addEventListener("message", e => {
      if (!Object.hasOwn(messages, e.data?.type)) return;
      record(e.source, e.data, e.ports);
      for (const port of e.ports) watch(port);
    });
    const send = MessagePort.prototype.postMessage;
    MessagePort.prototype.postMessage = function(data, ...args) {
      record(this, data);
      return send.call(this, data, ...args);
    };
    window.readWireTrace = () => ({ traces: [...traces.values()], errors: [...errors] });
  }, { messages: protocols.messages, context: protocols.context });
}

export async function verifyWire(page) {
  const { traces, errors } = await page.evaluate(() => window.readWireTrace());
  assert.deepEqual(errors, []);
  for (const sequence of [
    ["orqella:module-bootstrap", "orqella:module-broker", "orqella:frame-ready"],
    ["orqella:module-document"],
    ["http.request", "http.response"],
    ["orqella:context", "orqella:context-ready", "orqella:disconnected"],
    ["orqella:context", "orqella:request", "orqella:response",
      "orqella:request", "orqella:response", "orqella:disconnected"],
  ]) {
    const matches = traces.filter(trace => {
      let index = 0;
      for (const type of trace) if (type === sequence[index]) index++;
      return index === sequence.length;
    });
    assert.equal(matches.length, 2, `Expected local and peer ${sequence.join(" → ")}: ${JSON.stringify(traces)}`);
  }
}
