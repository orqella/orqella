// Browser-side protocol 1. The bootstrap, worker and bridge are daemon assets.
import { brokerTargetPath, brokerWsTargetPath, cleanPath } from "./origins.js";

export function cleanModuleInnerPath(value) {
  if (typeof value !== "string" || !value) return "/";
  return cleanPath(value);
}

const MAX_BODY = 32 * 1024 * 1024;
const MAX_ASSET = MAX_BODY / 2;

// A transport is bound by the trusted host, never by a module message. Its
// paths remain subject to the same module/machine filters as ordinary fetch.
const browserTransport = Object.freeze({
  fetch: (path, options) => fetch(path, options),
  socket(path, protocols) {
    const url = new URL(path, location.href);
    url.protocol = location.protocol === "https:" ? "wss:" : "ws:";
    return new WebSocket(url.toString(), protocols);
  },
});
function transportFor(value = browserTransport) {
  if (typeof value?.fetch !== "function" || typeof value?.socket !== "function") {
    throw new Error("Invalid module transport");
  }
  return Object.freeze({ fetch: value.fetch.bind(value), socket: value.socket.bind(value) });
}

// Content-Length can be absent or refer to compressed bytes. Stop reading as
// soon as the decoded size exceeds the budget, including chunked responses.
async function readBytes(response, max) {
  if (Number(response.headers.get("content-length")) > max) {
    await response.body?.cancel();
    throw new RangeError("Module response too large");
  }
  if (!response.body) return new Uint8Array();
  const reader = response.body.getReader();
  const chunks = [];
  let size = 0;
  try {
    for (;;) {
      const { value, done } = await reader.read();
      if (done) break;
      size += value.byteLength;
      if (size > max) {
        await reader.cancel();
        throw new RangeError("Module response too large");
      }
      chunks.push(value);
    }
  } finally { reader.releaseLock(); }
  const out = new Uint8Array(size);
  let offset = 0;
  for (const part of chunks) {
    out.set(part, offset);
    offset += part.byteLength;
  }
  return out;
}

function moduleDocumentPath(module, surface, path) {
  const id = encodeURIComponent(module.id);
  const prefix = module.remote_node
    ? `/n/${encodeURIComponent(module.remote_node)}/m/${id}`
    : `/m/${id}`;
  if (surface === "overview") return `${prefix}/overview`;
  if (surface === "settings") return `${prefix}/settings`;
  const inner = cleanModuleInnerPath(path);
  if (!inner) throw new Error("invalid module path");
  return `${prefix}${inner}`;
}

async function fetchModuleDocument(module, surface, path, signal, transport = browserTransport) {
  const target = moduleDocumentPath(module, surface, path);
  const prefix = module.remote_node
    ? `/n/${encodeURIComponent(module.remote_node)}/m/${encodeURIComponent(module.id)}`
    : `/m/${encodeURIComponent(module.id)}`;
  let resolved;
  try { resolved = new URL(target, location.origin); } catch (_) {
    throw new Error("invalid module path");
  }
  if (resolved.pathname !== prefix && !resolved.pathname.startsWith(`${prefix}/`)) {
    throw new Error("module path left its origin scope");
  }
  const response = await transport.fetch(target, {
    signal,
    credentials: "same-origin",
    cache: "no-store",
    redirect: "error",
    headers: { "X-Orqella": "1" },
  });
  const contentType = response.headers.get("content-type") || "";
  if (!response.ok) {
    await response.body?.cancel();
    throw new Error(`module document failed with HTTP ${response.status}`);
  }
  if (!contentType.includes("text/html")) {
    throw new Error("module document was not HTML");
  }
  return new TextDecoder().decode(await readBytes(response, MAX_BODY));
}

function moduleAssetTarget(module, baseHref, value) {
  const raw = String(value || "").trim();
  if (!raw || /^(data:|blob:|#|javascript:|mailto:)/i.test(raw)) return "";
  let base;
  try { base = new URL(baseHref || "/", location.origin); } catch (_) { base = new URL("/", location.origin); }
  let resolved;
  try { resolved = new URL(raw, base); } catch (_) { return ""; }
  if (resolved.origin !== location.origin) return "";
  return brokerTargetPath(module, resolved.pathname + resolved.search);
}

async function fetchBundleAsset(target, signal, transport) {
  const response = await transport.fetch(target, {
    signal,
    credentials: "same-origin",
    cache: "no-store",
    redirect: "error",
    headers: { "X-Orqella": "1" },
  });
  if (!response.ok) throw new Error(`asset ${target} failed with HTTP ${response.status}`);
  const bytes = await readBytes(response, MAX_ASSET);
  return {
    bytes,
    type: response.headers.get("content-type") || "application/octet-stream",
  };
}

function assetDataUrl(asset) {
  return `data:${asset.type.split(";")[0] || "application/octet-stream"};base64,${base64FromBytes(asset.bytes)}`;
}

async function inlineCss(css, cssBase, module, assetFor, depth = 0, seen = new Set()) {
  let out = String(css || "");
  if (depth > 4) return out;
  const imports = [...out.matchAll(/@import\s+(?:url\(\s*)?(["']?)([^"')\s]+)\1\s*\)?\s*;/gi)];
  for (const match of imports) {
    const target = moduleAssetTarget(module, cssBase, match[2]);
    if (!target || seen.has(target)) continue;
    try {
      seen.add(target);
      const asset = await assetFor(target);
      const imported = await inlineCss(
        new TextDecoder().decode(asset.bytes),
        target,
        module,
        assetFor,
        depth + 1,
        seen,
      );
      out = out.replace(match[0], imported);
    } catch (_) {}
  }
  const urls = [...out.matchAll(/url\(\s*(["']?)([^"')\s]+)\1\s*\)/gi)];
  for (const match of urls) {
    const target = moduleAssetTarget(module, cssBase, match[2]);
    if (!target) continue;
    try {
      const asset = await assetFor(target);
      out = out.replace(match[0], `url("${assetDataUrl(asset)}")`);
    } catch (_) {}
  }
  return out;
}

async function bundleModuleDocument(module, surface, path, options = {}) {
  const { signal, transport = browserTransport } = options;
  let html = await fetchModuleDocument(module, surface, path, signal, transport);
  const baseMatch = html.match(/<base\b[^>]*\bhref\s*=\s*(?:"([^"]*)"|'([^']*)')[^>]*>/i);
  const baseHref = baseMatch?.[1] || baseMatch?.[2]
    || (module.remote_node
      ? `/n/${encodeURIComponent(module.remote_node)}/m/${encodeURIComponent(module.id)}/`
      : `/m/${encodeURIComponent(module.id)}/`);
  // Remove the base before parsing so the shell's base-uri CSP does not
  // reject it in the temporary DOMParser document; re-add it to the bundle.
  html = html.replace(/<base\b[^>]*>/gi, "");
  const doc = new DOMParser().parseFromString(html, "text/html");

  // Preload/icon/manifest links cannot be served without a module service
  // worker, and their targets are inlined below when actually needed.
  for (const link of [...doc.querySelectorAll("link[rel]")]) {
    const rel = (link.getAttribute("rel") || "").toLowerCase().split(/\s+/);
    if (rel.some((value) => ["preload", "modulepreload", "prefetch", "icon", "manifest"].includes(value))) {
      link.remove();
    }
  }

  // Inline transports used to wait one round trip per asset. Transform
  // independent nodes in a bounded pool. Nothing executes until serialization,
  // so replacing in place preserves script and stylesheet order.
  const pending = new Map();
  function assetFor(target) {
    if (!pending.has(target)) {
      pending.set(target, fetchBundleAsset(target, signal, transport).finally(() => pending.delete(target)));
    }
    return pending.get(target);
  }
  const tasks = [];
  // Without worker control an iframe cannot fetch its document from the
  // isolated host. Bundle one level of static module HTML. Leave provider
  // URLs, existing srcdoc and the module's own sandbox attributes alone.
  if (!options.nested) {
    for (const child of doc.querySelectorAll("iframe[src]:not([srcdoc])")) {
      const target = moduleAssetTarget(module, baseHref, child.getAttribute("src"));
      const inner = nestedPath(module, target);
      if (!inner) continue;
      tasks.push(async () => {
        const html = await bundleModuleDocument(module, "page", inner, {
          ...options, nested: true, urlPath: `/m/${encodeURIComponent(module.id)}${inner}`,
        });
        child.removeAttribute("src");
        child.setAttribute("srcdoc", html);
      });
    }
  }
  for (const link of doc.querySelectorAll('link[rel~="stylesheet"][href]')) {
    const target = moduleAssetTarget(module, baseHref, link.getAttribute("href"));
    if (!target) continue;
    tasks.push(async () => {
      const asset = await assetFor(target);
      const style = doc.createElement("style");
      if (target.split("?")[0] === "/assets/themes/current.css") style.setAttribute("data-orqella-theme-base", "");
      const media = link.getAttribute("media");
      if (media) style.setAttribute("media", media);
      style.textContent = await inlineCss(
        new TextDecoder().decode(asset.bytes),
        target,
        module,
        assetFor,
      );
      link.replaceWith(style);
    });
  }

  for (const style of doc.querySelectorAll("style")) {
    tasks.push(async () => {
      style.textContent = await inlineCss(style.textContent, baseHref, module, assetFor);
    });
  }
  for (const element of doc.querySelectorAll("[style]")) {
    tasks.push(async () => {
      element.setAttribute("style", await inlineCss(element.getAttribute("style"), baseHref, module, assetFor));
    });
  }

  for (const script of doc.querySelectorAll("script[src]")) {
    const target = moduleAssetTarget(module, baseHref, script.getAttribute("src"));
    if (!target) continue;
    tasks.push(async () => {
      const asset = await assetFor(target);
      const replacement = doc.createElement("script");
      for (const attribute of [...script.attributes]) {
        if (["src", "integrity", "crossorigin"].includes(attribute.name.toLowerCase())) continue;
        replacement.setAttribute(attribute.name, attribute.value);
      }
      replacement.textContent = new TextDecoder()
        .decode(asset.bytes)
        .replace(/<\/(script)/gi, "<\\/$1");
      script.replaceWith(replacement);
    });
  }

  const sources = [
    ["img", "src"],
    ["source", "src"],
    ["video", "poster"],
    ["input[type=image]", "src"],
  ];
  for (const [selector, attribute] of sources) {
    for (const element of [...doc.querySelectorAll(selector)]) {
      const value = element.getAttribute(attribute);
      if (!value) continue;
      const target = moduleAssetTarget(module, baseHref, value);
      if (!target) continue;
      tasks.push(async () => {
        const asset = await assetFor(target);
        element.setAttribute(attribute, assetDataUrl(asset));
      });
    }
  }

  for (const element of doc.querySelectorAll("[srcset]")) {
    const entries = String(element.getAttribute("srcset") || "").split(",").map((entry) => entry.trim()).filter(Boolean);
    entries.forEach((entry, index) => {
      const [value, descriptor] = entry.split(/\s+/, 2);
      const target = moduleAssetTarget(module, baseHref, value);
      if (!target) return;
      tasks.push(async () => {
        const asset = await assetFor(target);
        entries[index] = `${assetDataUrl(asset)}${descriptor ? ` ${descriptor}` : ""}`;
        element.setAttribute("srcset", entries.join(", "));
      });
    });
  }

  let cursor = 0;
  async function worker() {
    while (!signal.aborted && cursor < tasks.length) {
      const task = tasks[cursor++];
      // Preserve the original reference if an optional asset didn't load.
      try { await task(); } catch {}
    }
  }
  await Promise.all(Array.from({ length: Math.min(4, tasks.length) }, worker));
  if (signal.aborted) return "";

  const serialized = doc.documentElement.outerHTML;
  const escapedBase = baseHref
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
  const injectedBase = `<base href="${escapedBase}">`;
  let withBase = /<head(\s[^>]*)?>/i.test(serialized)
    ? serialized.replace(/<head(\s[^>]*)?>/i, (match) => `${match}${injectedBase}`)
    : `${injectedBase}${serialized}`;
  if (options.nested) {
    const moduleOrigin = options.origin;
    let host = location.host;
    let protocol = location.protocol;
    try {
      if (moduleOrigin) {
        const parsed = new URL(moduleOrigin);
        host = parsed.host;
        protocol = parsed.protocol;
      }
    } catch (_) {}
    const urlPath = options.urlPath || `/m/${encodeURIComponent(module.id)}${path.startsWith("/") ? path : `/${path}`}`;
    const value = (input) => JSON.stringify(String(input ?? "")).replace(/</g, "\\u003c");
    const marker = `<script>window.__ORQELLA_MODULE_NESTED=true;window.__ORQELLA_MODULE_ID=${value(module.id)};window.__ORQELLA_MODULE_URL=${value(urlPath)};window.__ORQELLA_MODULE_HOST=${value(host)};window.__ORQELLA_MODULE_PROTOCOL=${value(protocol)};</script><script src="/module-bridge.js"></script>`;
    withBase = /<head(\s[^>]*)?>/i.test(withBase)
      ? withBase.replace(/<head(\s[^>]*)?>/i, (match) => `${match}${marker}`)
      : `${marker}${withBase}`;
  }
  return `<!doctype html>\n${withBase}`;
}

function base64FromBytes(view) {
  let text = "";
  for (let index = 0; index < view.length; index += 0x8000) {
    text += String.fromCharCode(...view.subarray(index, index + 0x8000));
  }
  return btoa(text);
}

function bytesFromBase64(value) {
  const text = atob(value || "");
  const out = new Uint8Array(text.length);
  for (let index = 0; index < text.length; index += 1) out[index] = text.charCodeAt(index);
  return out;
}

function brokerHeaders(headers) {
  const safe = new Set([
    "accept",
    "accept-language",
    "content-type",
    "if-modified-since",
    "if-none-match",
    "range",
  ]);
  const out = {};
  for (const [name, value] of Object.entries(headers || {})) {
    if (safe.has(name.toLowerCase())) out[name] = String(value);
  }
  return out;
}

function brokerResponseHeaders(headers) {
  const out = {};
  for (const [name, value] of headers.entries()) {
    const lower = name.toLowerCase();
    if (!["accept-ranges", "cache-control", "content-language", "content-range",
      "content-type", "etag", "last-modified", "x-content-type-options",
      "x-orqella-frame-origins"].includes(lower)) continue;
    out[name] = value;
  }
  return out;
}

async function handleBrokerHttp(entry, message, signal) {
  const id = message.id;
  const target = brokerTargetPath(entry.module, message.path || "");
  if (!target) {
    entry.port.postMessage({ type: "http.response", id, status: 403, headers: {}, body: null });
    return;
  }
  const method = String(message.method || "GET").toUpperCase();
  if (!["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"].includes(method)) {
    entry.port.postMessage({ type: "http.response", id, status: 405, headers: {}, body: null });
    return;
  }
  let body;
  if (!["GET", "HEAD"].includes(method) && message.body) {
    if (!(message.body instanceof ArrayBuffer) || message.body.byteLength > MAX_BODY) {
      entry.port.postMessage({ type: "http.response", id, status: 413, headers: {}, body: null });
      return;
    }
    body = message.body;
  }
  try {
    const response = await entry.transport.fetch(target, {
      method,
      signal,
      headers: brokerHeaders(message.headers),
      body,
      credentials: "same-origin",
      cache: "no-store",
      // Never let a module route redirect the shell's authenticated fetch
      // into /api, another module, or an app surface.
      redirect: "error",
    });
    const buffer = method === "HEAD" ? null : (await readBytes(response, MAX_BODY)).buffer;
    if (entry.closed || signal.aborted) return;
    entry.port.postMessage({
      type: "http.response",
      id,
      status: response.status,
      headers: brokerResponseHeaders(response.headers),
      body: buffer,
    }, buffer ? [buffer] : []);
  } catch (error) {
    if (entry.closed || signal.aborted && signal.reason?.name !== "TimeoutError") return;
    entry.port.postMessage({
      type: "http.response",
      id,
      status: error instanceof RangeError ? 413 : error.name === "TimeoutError" ? 504 : 502,
      headers: {},
      body: null,
    });
  }
}

async function openBrokerSocket(entry, message) {
  const id = String(message.id || "");
  const target = brokerWsTargetPath(entry.module, message.path || "");
  function reject() {
    entry.port.postMessage({ type: "ws.event", id, event: "error" });
    entry.port.postMessage({ type: "ws.event", id, event: "close", code: 1006, clean: false });
  }
  if (!id || !target || !entry.module.ws_token ||
      (message.protocols != null && (!Array.isArray(message.protocols) ||
        message.protocols.length > 32 || message.protocols.some(value => typeof value !== "string" || value.length > 4096) ||
        message.protocols.join(", ").length > 4096))) return reject();
  let url;
  try {
    url = new URL(target, location.href);
    url.protocol = location.protocol === "https:" ? "wss:" : "ws:";
    const token = entry.module.ws_token || "";
    if (token) url.searchParams.set("__orqella_ws", token);
  } catch (_) {
    return reject();
  }
  const existing = entry.sockets.get(id);
  if (existing) {
    entry.sockets.delete(id);
    try { existing.abort(); } catch (_) {}
  }
  if (entry.sockets.size >= 32) {
    return reject();
  }
  let socket;
  const controller = new AbortController();
  const pending = {
    get readyState() { return socket?.readyState ?? 0; },
    get bufferedAmount() { return socket?.bufferedAmount ?? 0; },
    send(data) { socket?.send(data); },
    close(code, reason) {
      if (socket) { socket.close(code, reason); return; }
      pending.abort();
    },
    abort() {
      controller.abort();
      socket?.close();
      if (!socket && entry.sockets.get(id) === pending) {
        entry.sockets.delete(id);
        if (!entry.closed && !entry.paused) entry.port.postMessage({ type: "ws.event", id, event: "close", code: 1006, clean: false });
      }
    },
  };
  entry.sockets.set(id, pending);
  const signal = controller.signal;
  const timer = setTimeout(() => pending.abort(), 30000);
  try {
    const protocols = Array.isArray(message.protocols) && message.protocols.length
      ? message.protocols
      : [];
    socket = await entry.transport.socket(url.pathname + url.search, protocols, { signal });
    if (signal.aborted || entry.closed || entry.paused || entry.sockets.get(id) !== pending) {
      socket.close();
      return;
    }
  } catch (_) {
    if (entry.sockets.get(id) === pending) {
      entry.sockets.delete(id);
      if (!entry.closed && !entry.paused) reject();
    }
    return;
  } finally { clearTimeout(timer); }
  if ("binaryType" in socket) socket.binaryType = "arraybuffer";
  socket.addEventListener("open", () => {
    if (entry.closed || entry.paused || entry.sockets.get(id) !== pending) return;
    entry.port.postMessage({ type: "ws.event", id, event: "open", protocol: socket.protocol });
  });
  socket.addEventListener("message", (event) => {
    if (entry.closed || entry.paused || entry.sockets.get(id) !== pending) return;
    if ((typeof event.data === "string" ? new TextEncoder().encode(event.data).length : event.data.byteLength) > MAX_BODY) {
      socket.close(4009, "Receive limit reached");
      return;
    }
    if (typeof event.data === "string") {
      entry.port.postMessage({ type: "ws.event", id, event: "message", kind: "text", data: event.data });
    } else if (event.data instanceof ArrayBuffer) {
      entry.port.postMessage({
        type: "ws.event",
        id,
        event: "message",
        kind: "binary",
        data: base64FromBytes(new Uint8Array(event.data)),
      });
    }
  });
  socket.addEventListener("error", () => {
    if (entry.closed || entry.paused || entry.sockets.get(id) !== pending) return;
    entry.port.postMessage({ type: "ws.event", id, event: "error" });
  });
  socket.addEventListener("close", (event) => {
    if (entry.sockets.get(id) !== pending) return;
    entry.sockets.delete(id);
    if (entry.closed || entry.paused) return;
    entry.port.postMessage({
      type: "ws.event",
      id,
      event: "close",
      code: event.code || 1000,
      reason: event.reason || "",
      clean: event.wasClean !== false,
    });
  });
}

function nestedPath(module, target) {
  if (!target || target.length > 8192 || target.includes("#") || !/\.html?$/i.test(target.split("?")[0])) return "";
  const prefix = (module.remote_node ? `/n/${encodeURIComponent(module.remote_node)}` : "")
    + `/m/${encodeURIComponent(module.id)}`;
  if (!target.startsWith(`${prefix}/`)) return "";
  const inner = target.slice(prefix.length);
  const url = new URL(inner, "https://module.invalid");
  if (!cleanPath(inner) || /^\/(?:media|ws)\//i.test(decodeURIComponent(url.pathname)) ||
      [...url.searchParams.keys()].some(name => name.startsWith("__orqella"))) return "";
  return inner;
}

// Opaque frames cannot present SameSite cookies. The host fetches only the
// nested HTML. Relative JS/CSS use the daemon's injected base as usual.
export async function nestedDocument(module, path, signal, transport) {
  const inner = nestedPath(module, brokerTargetPath(module, path));
  if (!inner) throw new Error("Invalid nested module path");
  const html = await fetchModuleDocument(module, "page", inner, signal, transportFor(transport));
  signal.throwIfAborted();
  const value = input => JSON.stringify(input).replace(/</g, "\\u003c");
  const marker = `<script>window.__ORQELLA_MODULE_URL=${value(moduleDocumentPath(module, "page", inner))};window.__ORQELLA_MODULE_HOST=${value(location.host)};window.__ORQELLA_MODULE_PROTOCOL=${value(location.protocol)};</script>`;
  const doctype = /^\s*<!doctype\s+html\s*>/i.exec(html)?.[0] || "";
  return doctype + marker + html.slice(doctype.length);
}

async function handleBrokerBundle(entry, message, signal) {
  const id = String(message.id || "");
  try {
    const target = brokerTargetPath(entry.module, message.path || "");
    const inner = nestedPath(entry.module, target);
    if (!inner) throw new Error("nested module document is not allowed");
    const html = await bundleModuleDocument(entry.module, "page", inner, {
      signal,
      transport: entry.transport,
      nested: true, origin: entry.origin,
      urlPath: `/m/${encodeURIComponent(entry.module.id)}${inner}`,
    });
    if (entry.closed || signal.aborted) return;
    entry.port.postMessage({ type: "bundle.response", id, html });
  } catch (error) {
    if (entry.closed || signal.aborted && signal.reason?.name !== "TimeoutError") return;
    entry.port.postMessage({
      type: "bundle.response",
      id,
      error: "Nested module document unavailable",
    });
  }
}

function handleBrokerMessage(entry, message) {
  if (!entry || entry.closed || !message || typeof message !== "object") return;
  const { id } = message;
  if (typeof id !== "string" || !id || id.length > 128) return;
  if (entry.paused) {
    if (message.type === "ws.open") {
      entry.port.postMessage({ type: "ws.event", id, event: "error" });
      entry.port.postMessage({ type: "ws.event", id, event: "close", code: 1006, clean: false });
    } else if (message.type === "http.request" || message.type === "bundle.request") {
      unavailable(entry, id, message.type === "bundle.request");
    }
    return;
  }
  if (message.type === "request.cancel") {
    entry.pending.get(id)?.controller.abort();
    return;
  }
  if (message.type === "bundle.request" || message.type === "http.request") {
    if (entry.pending.has(id)) return;
    const bundle = message.type === "bundle.request";
    if (entry.pending.size >= 32) {
      entry.port.postMessage(bundle ? { type: "bundle.response", id, error: "Busy" }
        : { type: "http.response", id, status: 429, headers: {}, body: null });
      return;
    }
    const controller = new AbortController();
    entry.pending.set(id, { controller, bundle });
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(30000)]);
    (bundle ? handleBrokerBundle : handleBrokerHttp)(entry, message, signal)
      .finally(() => {
        if (entry.pending.get(id)?.controller === controller) entry.pending.delete(id);
      });
    return;
  }
  if (message.type === "ws.open") {
    openBrokerSocket(entry, message);
    return;
  }
  if (message.type === "ws.send") {
    const socket = entry.sockets.get(String(message.id || ""));
    if (!socket || socket.readyState !== 1) return;
    try {
      if (typeof message.data !== "string" || !["text", "binary"].includes(message.kind)) throw new Error();
      const binary = message.kind === "binary";
      if (message.data.length > (binary ? 4 * Math.ceil(MAX_BODY / 3) : MAX_BODY)) {
        return socket.close(4009, "Send limit reached");
      }
      const payload = binary ? bytesFromBase64(message.data) : message.data;
      const size = binary ? payload.byteLength : new TextEncoder().encode(payload).length;
      if (socket.bufferedAmount + size > MAX_BODY) return socket.close(4009, "Send limit reached");
      socket.send(payload);
    } catch { socket.close(4007, "Invalid socket message"); }
    return;
  }
  if (message.type === "ws.close") {
    const id = String(message.id || "");
    const socket = entry.sockets.get(id);
    if (!socket) return;
    const requested = Number(message.code || 1000);
    const code = Number.isInteger(requested) && requested >= 3000 && requested <= 4999 ? requested : 1000;
    const reason = String(message.reason || "");
    socket.close(code, new TextEncoder().encode(reason).length <= 123 ? reason : "");
  }
}

function unavailable(entry, id, bundle) {
  entry.port.postMessage(bundle ? { type: "bundle.response", id, error: "Hub connection paused." }
    : { type: "http.response", id, status: 503, headers: {}, body: null });
}

/** The parent must match the window and assigned origin before calling receive. */
export function createModuleBroker({ module, origin, surface, nonce, isCurrent, transport }) {
  transport = transportFor(transport);
  if (!nonce || !module?.enabled || !origin || origin === location.origin ||
      !/^https?:\/\//.test(origin) || new URL(origin).origin !== origin) {
    throw new Error("Invalid module broker binding");
  }
  let closed = false;
  let paused = false;
  let bootstrap;
  let active;
  function disconnect() {
    if (!active) return;
    const previous = active;
    active = null;
    for (const { controller } of previous.pending.values()) controller.abort();
    previous.pending.clear();
    previous.port.postMessage({ type: "orqella:module-broker-error", error: "Module disconnected." });
    previous.port.close();
    for (const socket of previous.sockets.values()) socket.abort();
    previous.sockets.clear();
  }
  function close() {
    closed = true;
    bootstrap?.abort();
    disconnect();
  }
  function pause() {
    if (closed || paused) return;
    paused = true;
    bootstrap?.abort();
    if (!active) return;
    for (const [id, { controller, bundle }] of active.pending) {
      controller.abort();
      unavailable(active, id, bundle);
    }
    active.pending.clear();
    for (const [id, socket] of active.sockets) {
      active.port.postMessage({ type: "ws.event", id, event: "close", code: 1006, clean: false });
      socket.abort();
    }
    active.sockets.clear();
  }
  function receive(message, port) {
    if (!port) return;
    if (closed || paused || !isCurrent() || message?.module !== module.id || message.nonce !== nonce) return port.close();
    if (message.type === "orqella:module-broker") {
      disconnect();
      const entry = {
        module, origin, port, transport, sockets: new Map(), pending: new Map(),
        get paused() { return paused; },
        get closed() { return closed || this !== active || !isCurrent(); },
      };
      active = entry;
      port.onmessage = event => handleBrokerMessage(entry, event.data);
      return;
    }
    if (message.type !== "orqella:module-bootstrap" || message.surface !== surface ||
        (message.node || "") !== (module.remote_node || "")) return port.close();
    disconnect();
    bootstrap?.abort();
    const controller = new AbortController();
    bootstrap = controller;
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(30000)]);
    const request = message.inline === true
      ? bundleModuleDocument(module, surface, message.path, { signal, origin, transport })
      : fetchModuleDocument(module, surface, message.path, signal, transport);
    request.then(html => {
      if (!signal.aborted && isCurrent()) port.postMessage({ type: "orqella:module-document", html });
    }).catch(() => {
      if (!controller.signal.aborted && isCurrent()) {
        port.postMessage({ type: "orqella:module-error", error: "Module document unavailable" });
      }
    }).finally(() => {
      if (bootstrap === controller) bootstrap = null;
      // Let Firefox deliver the queued response before closing the sender.
      setTimeout(() => port.close(), 0);
    });
  }
  function updateSocketToken(token) {
    if (closed) return;
    module = { ...module, ws_token: token };
    if (active) active.module = module;
  }
  return Object.freeze({ receive, close, pause, resume() { paused = false; }, nonce, updateSocketToken });
}
