// Shared logic for the Tailscale browser gateway.
//
// A controller page owns the Tailscale WASM IPN and transport. A service
// worker proxies browser requests to that page. Keeping the mapping and HTML
// rewriting here makes the protocol testable without a real browser.

const encoder = new TextEncoder();
const decoder = new TextDecoder();

export const GATEWAY_HTML = "/gateway.html";
export const GATEWAY_SHIM = "/gateway-ws-shim.js";
export const APP_RESOLVER = "/gateway-app-resolver.js";
export const APP_RELAY = "/app-origin-relay.js";

const CONTROLLER_ASSETS = new Set([
  GATEWAY_HTML,
  "/gateway-controller.js",
  "/gateway-core.js",
  "/gateway-sw.js",
  "/gateway-ws-shim.js",
  APP_RESOLVER,
  APP_RELAY,
  "/app-origin.html",
  "/app-origin-bootstrap.js",
  "/core.js",
  "/transport.js",
  "/spike.css",
  "/__dial",
]);

/** Requests for the controller page and its assets must bypass the proxy. */
export function shouldProxyRequest(rawUrl, origin = globalThis.location?.origin) {
  let url;
  try {
    url = new URL(rawUrl);
  } catch {
    return false;
  }
  if (!origin || url.origin !== origin) return false;
  if (url.pathname.startsWith("/vendor/")) return false;
  if (CONTROLLER_ASSETS.has(url.pathname)) return false;
  return true;
}

/** Map a gateway-origin path to the hub origin. */
export function mapToHub(pathAndQuery, hub) {
  const base = new URL(hub);
  const target = new URL(pathAndQuery, base);
  if (target.origin !== base.origin) {
    throw new Error("gateway request escaped the hub origin");
  }
  return target.toString();
}

/** Inject the WebSocket bridge before the shell's own scripts run. */
function injectBeforeHead(html, tag) {
  const head = html.match(/<head[^>]*>/i);
  if (head) {
    const index = head.index + head[0].length;
    return `${html.slice(0, index)}${tag}${html.slice(index)}`;
  }
  return `${tag}${html}`;
}

export function injectGatewayShim(html) {
  if (html.includes(GATEWAY_SHIM)) return html;
  return injectBeforeHead(
    html,
    `<script src="${GATEWAY_SHIM}"></script><script src="${APP_RESOLVER}"></script>`,
  );
}

export function injectAppRelay(html) {
  if (html.includes(APP_RELAY)) return html;
  return injectBeforeHead(html, `<script src="${APP_RELAY}"></script>`);
}

export function appHostFor(payload) {
  const configured = typeof payload?.host === "string" ? payload.host.trim().replace(/:\d+$/, "") : "";
  if (configured) return configured;
  const mount = String(payload?.mount || "").trim();
  if (!mount) throw new Error("app payload has no mount");
  const node = payload?.node && payload.node !== "local" ? `${payload.node}.` : "";
  return `${mount}.${node}orqella.localhost`;
}

export function appOriginFor(payload, port = globalThis.location?.port) {
  if (!port) throw new Error("gateway port is required");
  return `http://${appHostFor(payload)}:${port}`;
}

export function isAppHost(host) {
  const value = String(host || "").toLowerCase();
  return value.endsWith(".orqella.localhost") && value !== "orqella.localhost";
}

export function appRouteFor(appOrigin, path, hub) {
  const origin = new URL(appOrigin);
  if (!isAppHost(origin.hostname)) throw new Error("not an app origin");
  const target = new URL(path || "/", hub);
  return {
    url: target.toString(),
    hostHeader: origin.hostname,
    cookieOrigin: origin.origin,
  };
}

/**
 * Stream an SSE/long-lived response through the Tailscale transport.
 * `onEvent` receives open/chunk/done/error events, which the service worker
 * forwards into a browser ReadableStream.
 */
export async function proxyStream(transport, hub, request, onEvent, options = {}) {
  const route = options.appOrigin
    ? appRouteFor(options.appOrigin, request.path, hub)
    : { url: mapToHub(request.path, hub), hostHeader: null };
  const headers = Object.fromEntries(request.headers || []);
  for (const name of Object.keys(headers)) {
    if (name.toLowerCase() === "origin" || name.toLowerCase() === "referer") {
      delete headers[name];
    }
  }
  if (route.hostHeader) headers.host = route.hostHeader;
  let response;
  try {
    response = await transport.stream(route.url, {
      method: request.method || "GET",
      headers,
      hostHeader: route.hostHeader,
      signal: options.signal,
    });
    onEvent({
      type: "open",
      status: response.status,
      statusText: response.statusText,
      headers: headerArray(response.headers),
    });
    const streamDecoder = new TextDecoder();
    for await (const chunk of response.body) {
      onEvent({ type: "chunk", data: streamDecoder.decode(chunk, { stream: true }) });
    }
    if (!options.signal?.aborted) onEvent({ type: "done" });
  } catch (error) {
    if (error?.name !== "AbortError") {
      onEvent({ type: "error", error: String(error?.message || error) });
    }
  } finally {
    response?.close?.();
  }
}

function headerArray(headers) {
  const values = [];
  const forbidden = new Set([
    "transfer-encoding",
    "content-length",
    "content-encoding",
    "set-cookie",
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "upgrade",
  ]);
  for (const [name, value] of headers.entries()) {
    const lower = name.toLowerCase();
    if (forbidden.has(lower)) {
      continue;
    }
    values.push([name, value]);
  }
  return values;
}

/**
 * Proxy one service-worker request through the Tailscale transport.
 * `request` is the postMessage shape used by gateway-sw.js.
 */
export async function proxyRequest(transport, hub, request, options = {}) {
  const route = options.appOrigin
    ? appRouteFor(options.appOrigin, request.path, hub)
    : { url: mapToHub(request.path, hub), hostHeader: null };
  const url = route.url;
  const method = request.method || "GET";
  const headers = Object.fromEntries(request.headers || []);
  for (const name of Object.keys(headers)) {
    if (name.toLowerCase() === "origin" || name.toLowerCase() === "referer") {
      delete headers[name];
    }
  }
  if (method !== "GET" && method !== "HEAD") {
    // The hub sees the gateway's requests as same-origin requests from its
    // own Serve origin, matching the daemon's CSRF allow-list.
    const origin = new URL(hub).origin;
    headers.origin = origin;
    headers.referer = `${origin}/`;
  }
  if (route.hostHeader) headers.host = route.hostHeader;
  const init = {
    method,
    headers,
  };
  if (route.hostHeader) init.hostHeader = route.hostHeader;
  if (request.body && request.body.byteLength) {
    init.body = new Uint8Array(request.body);
  }
  const response = await transport.request(url, init);
  let bytes = response.body;
  const contentType = response.headers.get("content-type") || "";
  if (contentType.toLowerCase().includes("text/html")) {
    const html = decoder.decode(bytes);
    bytes = encoder.encode(options.appOrigin ? injectAppRelay(html) : injectGatewayShim(html));
  }
  return {
    ok: response.status >= 200 && response.status < 300,
    status: response.status,
    statusText: response.statusText,
    headers: headerArray(response.headers),
    body: bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength),
  };
}
