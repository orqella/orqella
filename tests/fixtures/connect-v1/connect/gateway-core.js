// Shared logic for the Tailscale browser gateway.
//
// A controller page owns the Tailscale WASM IPN and transport. A service
// worker proxies browser requests to that page. Keeping the mapping and HTML
// rewriting here makes the protocol testable without a real browser.

const encoder = new TextEncoder();
const decoder = new TextDecoder();

const GATEWAY_BASE = globalThis.__ORQELLA_GATEWAY_BASE || "";

export const GATEWAY_SHIM = `${GATEWAY_BASE}/gateway-ws-shim.js?v=20261220-1`;
export const APP_RESOLVER = `${GATEWAY_BASE}/gateway-app-resolver.js`;

const CONTROLLER_ASSETS = new Set([
  `${GATEWAY_BASE}/index.html`,
  `${GATEWAY_BASE}/gateway-controller.js`,
  `${GATEWAY_BASE}/gateway-core.js`,
  `${GATEWAY_BASE}/gateway-ws-shim.js`,
  APP_RESOLVER,
  `${GATEWAY_BASE}/core.js`,
  `${GATEWAY_BASE}/transport.js`,
  `${GATEWAY_BASE}/__dial`,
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

export function isModuleSurfacePath(path) {
  const value = String(path || "");
  return value.startsWith("/m/") || (value.startsWith("/n/") && value.includes("/m/"));
}

export function rewriteModuleCsp(result, path, origin, shared = false) {
  if (!result?.headers || !isModuleSurfacePath(path)) return result;
  for (const header of result.headers) {
    if (String(header[0]).toLowerCase() !== "content-security-policy") continue;
    header[1] = String(header[1]).split(";").map((part) => {
      const value = part.trim();
      // Hub module documents ship with `CSP: sandbox allow-scripts ...`.
      // That directive forces an opaque origin even when the iframe has
      // allow-same-origin, which would stop the service worker from proxying
      // the module's CSS, scripts, and APIs. Keep the sandbox restrictions
      // but let the gateway-origin frame stay same-origin.
      if (shared && /^sandbox(?:\s|$)/i.test(value)) {
        return /(^|\s)allow-same-origin(?:\s|$)/i.test(value)
          ? value
          : `${value} allow-same-origin`;
      }
      if (!value.includes("'self'") || value.includes(origin)) return value;
      return `${value} ${origin}`;
    }).join("; ");
  }
  return result;
}

export function injectGatewayShim(html) {
  const prefix = html.match(/^\s*<!doctype\b[^>]*>/i)?.[0] || "";
  const tags = `<script src="${APP_RESOLVER}?v=2"></script><script src="${GATEWAY_SHIM}"></script>`;
  return html.startsWith(tags, prefix.length) ? html : prefix + tags + html.slice(prefix.length);
}

export function injectModuleShim(html) {
  if (html.includes(GATEWAY_SHIM)) return html;
  return injectBeforeHead(html, `<script src="${GATEWAY_SHIM}"></script>`);
}

export function injectSameOriginAppShim(html, appOrigin) {
  if (html.includes("gateway-ws-shim.js?")) return html;
  const host = new URL(appOrigin).hostname;
  const labels = host.split(".");
  const mount = labels[0] || "";
  const node = labels.slice(1, -2).join(".");
  const params = new URLSearchParams({ app: mount });
  if (node) params.set("node", node);
  const separator = GATEWAY_SHIM.includes("?") ? "&" : "?";
  return injectBeforeHead(html, `<script src="${GATEWAY_SHIM}${separator}${params}"></script>`);
}

export function appHostFor(payload) {
  const configured = typeof payload?.host === "string" ? payload.host.trim().replace(/:\d+$/, "") : "";
  if (configured) {
    if (!isAppHost(configured)) throw new Error("app host must end in .orqella.localhost");
    return configured;
  }
  const mount = String(payload?.mount || "").trim();
  if (!mount) throw new Error("app payload has no mount");
  const node = payload?.node && payload.node !== "local" ? `${payload.node}.` : "";
  const host = `${mount}.${node}orqella.localhost`;
  if (!isAppHost(host)) throw new Error("app host is not a valid orqella.localhost name");
  return host;
}

export function appOriginFor(payload, port = globalThis.location?.port) {
  const host = appHostFor(payload);
  return `http://${host}${port ? `:${port}` : ""}`;
}

export function isAppHost(host) {
  return /^[a-z0-9_-]+(?:\.[a-z0-9_-]+)*\.orqella\.localhost$/i.test(host);
}

export function appRouteFor(appOrigin, path, hub) {
  const origin = new URL(appOrigin);
  if (!isAppHost(origin.hostname)) throw new Error("not an app origin");
  // App messages come from page scripts, so never let an absolute URL or a
  // scheme-relative path escape the configured hub origin.
  const target = mapToHub(path || "/", hub);
  return {
    url: target,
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
    const lower = name.toLowerCase();
    if (
      lower === "origin"
      || lower === "referer"
      || lower === "cookie"
      || lower.startsWith("tailscale-")
      || lower.startsWith("x-forwarded-")
    ) {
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
 * `request` is the postMessage shape used by connect-sw.js.
 */
export async function proxyRequest(transport, hub, request, options = {}) {
  const route = options.appOrigin
    ? appRouteFor(options.appOrigin, request.path, hub)
    : { url: mapToHub(request.path, hub), hostHeader: null };
  const url = route.url;
  const method = request.method || "GET";
  const shell = !options.appOrigin && /^\/(?:index\.html|__orqella\/(?:recovery|ui\/[^/]+))?$/.test(new URL(url).pathname);
  const headers = Object.fromEntries(request.headers || []);
  for (const name of Object.keys(headers)) {
    const lower = name.toLowerCase();
    if (
      lower === "origin"
      || lower === "referer"
      || lower === "cookie"
      || lower === "x-orqella-shell-client"
      || lower.startsWith("tailscale-")
      || lower.startsWith("x-forwarded-")
    ) {
      delete headers[name];
    }
  }
  if (method !== "GET" && method !== "HEAD") {
    // Hub requests look like same-origin requests from the Serve origin.
    // App requests must look like they came from the app host so the app's
    // CSRF and Origin checks keep working through the gateway prefix.
    const origin = options.appOrigin ? new URL(options.appOrigin).origin : new URL(hub).origin;
    headers.origin = origin;
    headers.referer = `${origin}/`;
  }
  if (route.hostHeader) headers.host = route.hostHeader;
  if (shell && options.sharedOrigin) headers["x-orqella-shell-client"] = "connect-shared-origin";
  const init = {
    method,
    headers,
    streamEvents: options.sameOriginApp === true,
  };
  if (route.hostHeader) init.hostHeader = route.hostHeader;
  if (request.body && request.body.byteLength) {
    init.body = new Uint8Array(request.body);
  }
  const response = await transport.request(url, init);
  const responseHeaders = headerArray(response.headers);
  if (response.events) {
    // A transferable stream fits the worker's existing Response(body) contract.
    // Keep bytes intact across packet boundaries, including split UTF-8.
    const body = new ReadableStream({
      async pull(controller) {
        try {
          const { done, value } = await response.events.next();
          if (!done) return controller.enqueue(value);
          controller.close();
        } catch (error) {
          controller.error(error);
        }
        response.close();
      },
      cancel: response.close,
    });
    return { ok: true, status: response.status, statusText: response.statusText, headers: responseHeaders, body };
  }
  let bytes = response.body;
  const contentType = response.headers.get("content-type") || "";
  if (contentType.toLowerCase().includes("text/html")) {
    const html = decoder.decode(bytes);
    bytes = encoder.encode(
      options.appOrigin
        ? injectSameOriginAppShim(html, options.appOrigin)
        : isModuleSurfacePath(request.path)
          ? injectModuleShim(html)
          : shell ? injectGatewayShim(html) : html,
    );
  }
  return {
    ok: response.status >= 200 && response.status < 300,
    status: response.status,
    statusText: response.statusText,
    headers: responseHeaders,
    body: bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength),
  };
}
