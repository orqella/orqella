/* Generic service worker for a per-module browser origin. It holds no module
   credentials and relays module traffic through the page bridge. */
"use strict";

const MODULE_PAGE_CSP = "default-src 'self'; script-src 'self' 'unsafe-inline' 'unsafe-eval' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; media-src 'self' blob: data:; connect-src 'self'; worker-src 'self' blob:; frame-src 'self'; base-uri 'self'; form-action 'self'; frame-ancestors 'self' http://orqella.localhost:* http://*.orqella.localhost:* http://127.0.0.1:* http://localhost:*";

function safeFrameOrigin(value) {
  const origin = String(value || "").trim();
  if (!origin || origin.length > 200) return "";
  return /^https:\/\/[a-z0-9.-]+(?::\d{1,5})?$/i.test(origin) ? origin : "";
}

function frameOriginsFromHeader(value) {
  if (!value) return [];
  return String(value).split(/\s+/).map(safeFrameOrigin).filter(Boolean);
}

function modulePageCsp(frameOrigins) {
  const sources = (frameOrigins || []).map(safeFrameOrigin).filter(Boolean);
  if (!sources.length) return MODULE_PAGE_CSP;
  return MODULE_PAGE_CSP.replace(
    "frame-src 'self'",
    `frame-src 'self' ${sources.join(" ")}`,
  );
}

// An origin belongs to one mounted surface. Descendant frames and workers
// share its bridge; they must never be tried as alternate relays.
let bridge;
let nextClient;
const waiting = new Set();

function resetBridge(clientId) {
  bridge?.control.abort();
  bridge = null;
  nextClient = clientId;
  for (const done of waiting) done(null);
}

async function pingBridges() {
  const all = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
  for (const client of all) {
    if (!isModuleClient(client)) continue;
    try { client.postMessage({ type: "orqella-module-bridge-ping" }); } catch (_) {}
  }
}

function waitForBridge(signal) {
  if (signal.aborted || waiting.size >= 32) return null;
  if (bridge) return bridge;
  return new Promise(resolve => {
    const cancel = () => done(null);
    const timer = setTimeout(cancel, 10000);
    function done(value) {
      clearTimeout(timer);
      signal.removeEventListener("abort", cancel);
      waiting.delete(done);
      resolve(value);
    }
    signal.addEventListener("abort", cancel, { once: true });
    waiting.add(done);
    // A terminated worker has lost the association. Ask the live document
    // to re-announce; never broadcast the actual request.
    if (waiting.size === 1) pingBridges().catch(() => {});
  });
}

function isModulePath(path) {
  return path === "/assets/theme.css"
    || path === "/assets/module.css"
    || path === "/assets/logo.png"
    || path.startsWith("/assets/themes/")
    || path.startsWith("/m/")
    || path.startsWith("/n/");
}

self.addEventListener("install", event => {
  event.waitUntil(self.skipWaiting());
});

self.addEventListener("activate", (event) => {
  event.waitUntil(self.clients.claim());
});

self.addEventListener("message", (event) => {
  const data = event.data;
  const source = event.source;
  if (!data || !source?.id || !isModuleClient(source)) return;
  if (data.type === "orqella-module-retire") {
    if (bridge?.clientId !== source.id || bridge.nonce !== data.nonce) return;
    resetBridge();
    // During a reload the replacement may still be committing. Limit
    // cleanup to this random, now-empty mount origin.
    event.waitUntil((async () => {
      await new Promise(resolve => setTimeout(resolve, 1000));
      const clients = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
      if (!clients.length && !bridge && !nextClient) await self.registration.unregister();
    })());
    return;
  }
  if (data.type !== "orqella-module-register") return;
  if (!data.module || !data.nonce || (nextClient && source.id !== nextClient)) return;
  if (bridge) return;
  nextClient = null;
  bridge = {
    module: data.module,
    node: data.node || "",
    nonce: data.nonce,
    surface: data.surface || "page",
    clientId: source.id,
    control: new AbortController(),
  };
  for (const done of waiting) done(bridge);
});

function surfaceFromPath(path, moduleId) {
  const prefix = `/m/${encodeURIComponent(moduleId)}`;
  const normalized = path.length > 1 ? path.replace(/\/+$/, "") : path;
  if (normalized === `${prefix}/overview`) return "overview";
  if (normalized === `${prefix}/settings`) return "settings";
  return "page";
}

function moduleIdFromPath(path) {
  const match = /^\/m\/([^/]+)/.exec(path);
  if (!match) return "";
  try { return decodeURIComponent(match[1]); } catch (_) { return match[1]; }
}

function isModuleClient(client) {
  try {
    const path = new URL(client.url).pathname;
    return path === "/module-bootstrap.html" || path.startsWith("/m/");
  } catch (_) {
    return false;
  }
}

function askClient(client, request, nonce, signal) {
  signal.throwIfAborted();
  return new Promise((resolve, reject) => {
    const channel = new MessageChannel();
    const cancel = () => {
      channel.port1.postMessage("cancel");
      cleanup();
      reject(new Error("Module request interrupted"));
    };
    const timer = setTimeout(cancel, 30000);
    signal.addEventListener("abort", cancel, { once: true });
    function cleanup() {
      clearTimeout(timer);
      signal.removeEventListener("abort", cancel);
      channel.port1.close();
    }
    channel.port1.onmessage = (event) => {
      cleanup();
      resolve(event.data);
    };
    try {
      client.postMessage(
        { type: "orqella-module-fetch", nonce, request },
        request.body ? [channel.port2, request.body] : [channel.port2],
      );
    } catch (error) {
      cleanup();
      reject(error);
    }
  });
}

async function readBody(request, signal) {
  const max = 32 * 1024 * 1024;
  if (!request.body) return null;
  const reader = request.body.getReader();
  const cancel = () => reader.cancel().catch(() => {});
  signal.addEventListener("abort", cancel, { once: true });
  try {
    const parts = [];
    let size = 0;
    while (!signal.aborted) {
      const { value, done } = await reader.read();
      if (done) break;
      size += value.byteLength;
      if (size > max) {
        cancel();
        throw new RangeError("Request too large");
      }
      parts.push(value);
    }
    signal.throwIfAborted();
    return new Blob(parts).arrayBuffer();
  } finally {
    signal.removeEventListener("abort", cancel);
    reader.releaseLock();
  }
}

async function relay(request) {
  const registration = await waitForBridge(request.signal);
  if (!registration || registration !== bridge) throw new Error("Module disconnected");
  const signal = AbortSignal.any([request.signal, registration.control.signal]);
  const url = new URL(request.url);

  // A module document navigation must go back through the bootstrap, not
  // through a raw relayed document. Otherwise the replacement document loses
  // the broker bridge and its SDK context.
  let fromModulePage = false;
  if (request.mode === "navigate" && request.referrer) {
    try { fromModulePage = new URL(request.referrer).origin === self.location.origin; } catch (_) {}
  }
  if (request.mode === "navigate") {
    const moduleId = moduleIdFromPath(url.pathname);
    const prefix = moduleId ? `/m/${encodeURIComponent(moduleId)}` : "";
    const path = url.pathname.replace(/\/+$/, "");
    const canonicalTop = Boolean(prefix)
      && (path === prefix || path === `${prefix}/overview` || path === `${prefix}/settings`);
    if (moduleId && (!fromModulePage || canonicalTop)) {
      const surface = surfaceFromPath(url.pathname, moduleId);
      if (registration.module !== moduleId || registration.surface !== surface) {
        return new Response(null, { status: 403 });
      }
      const target = new URL("/module-bootstrap.html", url.origin);
      target.searchParams.set("module", moduleId);
      if (registration.node) target.searchParams.set("node", registration.node);
      target.searchParams.set("surface", surface);
      target.searchParams.set("nonce", registration.nonce);
      if (surface === "page") target.searchParams.set("path", (url.pathname.slice(prefix.length) || "/") + url.search);
      return Response.redirect(target.toString(), 302);
    }
  }

  const client = await self.clients.get(registration.clientId);
  if (!isModuleClient(client)) throw new Error("Module disconnected");
  const result = await askClient(client, {
    path: `${url.pathname}${url.search}`,
    method: request.method,
    headers: Object.fromEntries(request.headers.entries()),
    body: await readBody(request, signal),
  }, registration.nonce, signal);
  signal.throwIfAborted();
  if (!result || result.error) throw new Error("Module request failed");
  return relayResponse(request, result);
}

function relayResponse(request, result) {
  const headers = new Headers(result.headers);
  for (const name of ["content-length", "content-encoding", "transfer-encoding", "connection", "set-cookie"]) {
    headers.delete(name);
  }
  const status = result.status || 200;
  let body = [204, 205, 304].includes(status) ? null : (result.body || null);
  const contentType = headers.get("content-type") || "";
  const origins = frameOriginsFromHeader(headers.get("x-orqella-frame-origins"));
  headers.delete("x-orqella-frame-origins");
  if (request.mode === "navigate") {
    headers.set("Content-Security-Policy", modulePageCsp(origins));
    if (body && contentType.includes("text/html")) {
      const html = new TextDecoder().decode(body);
      const inject = '<script>window.__ORQELLA_MODULE_NESTED=true;</script><script src="/module-bridge.js"></script>';
      const head = /<head(\s[^>]*)?>/i.exec(html.split(/<script\b/i, 1)[0]);
      const at = head ? head.index + head[0].length : 0;
      body = new TextEncoder().encode(html.slice(0, at) + inject + html.slice(at)).buffer;
    }
  }
  return new Response(body, { status, headers });
}

self.addEventListener("fetch", (event) => {
  const request = event.request;
  let url;
  try { url = new URL(request.url); } catch (_) { return; }
  if (url.origin !== self.location.origin) return;
  // A new module bootstrap will announce a fresh bridge. Do not relay its
  // first stylesheet or script requests against the previous document's
  // readiness. Nested module iframes navigate normally and must not reset the
  // existing bridge.
  if (request.mode === "navigate" && url.pathname === "/module-bootstrap.html") {
    resetBridge(event.resultingClientId);
  }
  if (!isModulePath(url.pathname)) return;
  if (request.method === "OPTIONS") return;
  event.respondWith(relay(request).catch(error =>
    new Response("Module request unavailable", { status: error instanceof RangeError ? 413 : 503 })));
});
