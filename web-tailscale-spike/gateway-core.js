// Shared logic for the Tailscale browser gateway.
//
// A controller page owns the Tailscale WASM IPN and transport. A service
// worker proxies browser requests to that page. Keeping the mapping and HTML
// rewriting here makes the protocol testable without a real browser.

const encoder = new TextEncoder();
const decoder = new TextDecoder();

export const GATEWAY_HTML = "/gateway.html";
export const GATEWAY_SHIM = "/gateway-ws-shim.js";

const CONTROLLER_ASSETS = new Set([
  GATEWAY_HTML,
  "/gateway-controller.js",
  "/gateway-core.js",
  "/gateway-sw.js",
  "/gateway-ws-shim.js",
  "/core.js",
  "/transport.js",
  "/spike.css",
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
export function injectGatewayShim(html) {
  if (html.includes(GATEWAY_SHIM)) return html;
  const tag = `<script src="${GATEWAY_SHIM}"></script>`;
  const head = html.match(/<head[^>]*>/i);
  if (head) {
    const index = head.index + head[0].length;
    return `${html.slice(0, index)}${tag}${html.slice(index)}`;
  }
  return `${tag}${html}`;
}

function headerArray(headers) {
  const values = [];
  for (const [name, value] of headers.entries()) {
    const lower = name.toLowerCase();
    if (["transfer-encoding", "content-length", "content-encoding", "set-cookie"].includes(lower)) {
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
export async function proxyRequest(transport, hub, request) {
  const url = mapToHub(request.path, hub);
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
  const init = {
    method,
    headers,
  };
  if (request.body && request.body.byteLength) {
    init.body = new Uint8Array(request.body);
  }
  const response = await transport.request(url, init);
  let bytes = response.body;
  const contentType = response.headers.get("content-type") || "";
  if (contentType.toLowerCase().includes("text/html")) {
    bytes = encoder.encode(injectGatewayShim(decoder.decode(bytes)));
  }
  return {
    status: response.status,
    statusText: response.statusText,
    headers: headerArray(response.headers),
    body: bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength),
  };
}
