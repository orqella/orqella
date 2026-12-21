// Root-scoped service worker for the public browser gateway.
//
// The controller page lives at /connect/ and owns the Tailscale WASM node.
// The shell runs at /__orqella_shell/ and module pages at /m/…; requests from
// those clients are forwarded to the controller and proxied through the
// tailnet. The rest of the website falls through to GitHub Pages unchanged.

self.addEventListener("install", (event) => {
  event.waitUntil(self.skipWaiting());
});

self.addEventListener("activate", (event) => {
  event.waitUntil(self.clients.claim());
});

// A navigation names a live transport, then its resulting client owns the
// binding. Requests never fall back to another (even the only) open tab.
const controllers = new Map();
const bindings = new Map();
const appClients = new Map();
const pending = new Map();
const marker = "__orqella_transport";

// Briefly carry only the WASM node across a document change. No durable
// store, URL, fetch route or broadcast. A fresh top-level controller must
// present the one-use return ticket on its initial private reply channel.
const parkedNodes = new Map();
const returnWindow = 120_000;
function parkNode(event) {
  const { ticket, node } = event.data;
  if (!/^[a-f0-9-]{36}$/.test(ticket) || parkedNodes.has(ticket) ||
      !(node?.state instanceof Map) || !node.state.size || node.state.size > 128 ||
      !/^orqella-gateway-[a-z0-9]{6}$/.test(node.hostname)) return;
  if (parkedNodes.size >= 16) parkedNodes.values().next().value.finish();
  // Release the worker as soon as the next page claims the node. Browsers
  // may evict it sooner; a missing record always means normal sign-in.
  event.waitUntil(new Promise(resolve => {
    const timer = setTimeout(finish, returnWindow);
    function finish() {
      clearTimeout(timer);
      parkedNodes.delete(ticket);
      resolve();
    }
    parkedNodes.set(ticket, { node, expires: Date.now() + returnWindow, finish });
  }));
}

function takeNode(ticket) {
  const record = parkedNodes.get(ticket);
  if (!record) return;
  record.finish();
  if (Date.now() < record.expires) return record.node;
}

function forget(transportId) {
  controllers.delete(transportId);
  const flights = pending.get(transportId);
  pending.delete(transportId);
  if (flights) {
    clearInterval(flights.timer);
    for (const cancel of flights.calls) cancel();
  }
  for (const [client, owner] of bindings) {
    if (owner !== transportId) continue;
    bindings.delete(client);
    appClients.delete(client);
  }
}

// A tab can vanish while a long poll or response body is in flight. Release
// its ports immediately on disconnect, also if pagehide never reached us.
function track(controller, request, cancel) {
  const { transportId, client } = controller;
  let flights = pending.get(transportId);
  if (!flights) {
    flights = { calls: new Set(), timer: setInterval(async () => {
      const owner = await self.clients.get(client.id);
      if (pending.get(transportId) === flights &&
          (!isController(owner) || controllers.get(transportId) !== client.id)) forget(transportId);
    }, 1000) };
    pending.set(transportId, flights);
  }
  flights.calls.add(cancel);
  request.signal.addEventListener("abort", cancel, { once: true });
  if (request.signal.aborted || controllers.get(transportId) !== client.id) cancel();
  return () => {
    request.signal.removeEventListener("abort", cancel);
    flights.calls.delete(cancel);
    if (!flights.calls.size) {
      clearInterval(flights.timer);
      if (pending.get(transportId) === flights) pending.delete(transportId);
    }
  };
}
function isController(client) {
  if (!client?.id || client.frameType !== "top-level") return false;
  const url = new URL(client.url);
  return url.origin === self.location.origin && ["/connect", "/connect/", "/connect/index.html"].includes(url.pathname);
}
self.addEventListener("message", (event) => {
  if (["orqella.controller.ready", "orqella.controller.check"].includes(event.data?.type)) {
    const { transportId } = event.data;
    if (!isController(event.source) || !/^[a-f0-9-]{36}$/.test(transportId)) return;
    // A resumed tab can verify, never recreate, the original lease.
    let node;
    if (event.data.type === "orqella.controller.ready" && !controllers.has(transportId)) {
      if (event.ports[0] && !Array.from(controllers.values()).includes(event.source.id)) {
        node = takeNode(event.data.ticket);
      }
      controllers.set(transportId, event.source.id);
    }
    event.ports[0]?.postMessage({ transportId, bound: controllers.get(transportId) === event.source.id, node });
    return;
  }
  if (event.data?.type === "orqella.controller.park" && isController(event.source)) {
    // A stopped worker may have forgotten all transports. Accept the
    // departing controller's own state without recreating any binding.
    const owner = controllers.get(event.data.transportId);
    if (!owner || owner === event.source.id) parkNode(event);
    return;
  }
  if (event.data?.type === "orqella.controller.closed" &&
      controllers.get(event.data.transportId) === event.source?.id) {
    forget(event.data.transportId);
  }
});

function isGatewayPath(pathname) {
  return pathname === "/__orqella_shell"
    || pathname.startsWith("/__orqella_shell/")
    || pathname.startsWith("/__orqella/")
    || pathname.startsWith("/api/v1/")
    || pathname.startsWith("/m/")
    || (pathname.startsWith("/n/") && pathname.includes("/m/"));
}

const APP_PREFIX = "/__orqella_app/";

function appRouteForAppId(appId) {
  if (!appId || !/^[a-z0-9_-]+(?:\.[a-z0-9_-]+)*$/i.test(appId)) return null;
  const [mount, ...nodeParts] = appId.split(".");
  if (!mount) return null;
  const node = nodeParts.join(".");
  return {
    appId,
    mount,
    node,
    appOrigin: `http://${appId}.orqella.localhost`,
    prefix: `${APP_PREFIX}${encodeURIComponent(appId)}/`,
  };
}

function appRouteFromUrl(url) {
  const marker = url.searchParams.get("__orqella_app");
  if (marker) {
    const node = url.searchParams.get("__orqella_node") || "";
    const route = appRouteForAppId(`${marker}${node ? `.${node}` : ""}`);
    if (route) return route;
  }
  return parseAppPath(url.pathname);
}

function parseAppPath(pathname) {
  if (!pathname.startsWith(APP_PREFIX)) return null;
  const rest = pathname.slice(APP_PREFIX.length);
  const slash = rest.indexOf("/");
  let appId = slash === -1 ? rest : rest.slice(0, slash);
  try { appId = decodeURIComponent(appId); } catch { return null; }
  return appRouteForAppId(appId);
}

function appRequestPath(url, route) {
  if (!url.pathname.startsWith(APP_PREFIX)) {
    return `${url.pathname}${url.search}`;
  }
  const withoutSlash = route.prefix.slice(0, -1);
  if (url.pathname === withoutSlash) return `/${url.search}`;
  const rest = url.pathname.startsWith(route.prefix)
    ? url.pathname.slice(route.prefix.length)
    : "";
  return `${rest ? `/${rest.replace(/^\/+/, "")}` : "/"}${url.search}`;
}

async function isGatewayRequest(event) {
  let url;
  try {
    url = new URL(event.request.url);
  } catch {
    return false;
  }
  if (url.origin !== self.location.origin) return false;
  if (url.pathname === "/connect-sw.js" || url.pathname === "/connect" || url.pathname.startsWith("/connect/")) {
    return false;
  }
  if (isGatewayPath(url.pathname) || url.searchParams.has(marker) || bindings.has(event.clientId)) return true;
  if (appRouteFromUrl(url) || bindings.has(event.replacesClientId)) return true;
  if (!event.clientId) return false;
  const client = await self.clients.get(event.clientId);
  if (!client) return false;
  try {
    return isGatewayPath(new URL(client.url).pathname);
  } catch {
    return false;
  }
}

function proxyPath(url) {
  let path = `${url.pathname}${url.search}`;
  if (path === "/__orqella_shell" || path.startsWith("/__orqella_shell/")) {
    path = path.slice("/__orqella_shell".length) || "/";
  }
  return path;
}

function upstreamPath(request, app) {
  const url = new URL(request.url);
  // Preserve original encoding, including signed login queries.
  url.search = url.search.slice(1).split("&").filter(pair =>
    ![marker, "__orqella_app", "__orqella_node"].some(name => new URLSearchParams(pair).has(name))
  ).join("&");
  return app ? appRequestPath(url, app) : proxyPath(url);
}

async function controllerClient(event) {
  const url = new URL(event.request.url);
  const ids = url.searchParams.getAll(marker);
  const previous = bindings.get(event.replacesClientId);
  const owner = bindings.get(event.clientId) || previous;
  if (previous && previous !== owner) return null;
  if (ids.length > 1 || (owner && ids.length && owner !== ids[0])) return null;
  const navigation = event.request.mode === "navigate" && event.request.destination === "iframe";
  const transportId = owner || (navigation && ids[0]);
  const inherited = appClients.get(event.clientId) || appClients.get(event.replacesClientId);
  const explicit = appRouteFromUrl(url);
  if (url.searchParams.has("__orqella_app") || url.searchParams.has("__orqella_node") ||
      url.pathname.startsWith(APP_PREFIX)) {
    if (!navigation || !explicit || url.searchParams.getAll("__orqella_app").length > 1 ||
        url.searchParams.getAll("__orqella_node").length > 1) return null;
  }
  const appRoute = explicit || inherited;
  const id = controllers.get(transportId);
  if (!id) return null;
  const client = await self.clients.get(id);
  if (!isController(client) || controllers.get(transportId) !== id) {
    if (controllers.get(transportId) === id) forget(transportId);
    return null;
  }
  if (event.resultingClientId) {
    bindings.set(event.resultingClientId, transportId);
    if (appRoute) appClients.set(event.resultingClientId, appRoute);
    if (bindings.size > 1024) {
      const oldest = bindings.keys().next().value;
      bindings.delete(oldest);
      appClients.delete(oldest);
    }
  }
  return { client, transportId, appRoute };
}

async function disconnected(event) {
  if (event.clientId && !bindings.has(event.clientId)) {
    const client = await self.clients.get(event.clientId);
    client?.postMessage({ type: "orqella.connection.lost" });
  }
  return new Response(
    "<!doctype html><meta charset=\"utf-8\"><title>Orqella Connect</title><p>Connection lost. <a target=\"_top\" href=\"/connect/\">Reconnect to this hub</a>.</p>",
    { status: 503, headers: { "content-type": "text/html; charset=utf-8", "cache-control": "no-store" } },
  );
}

async function proxy(event) {
  if (!(await isGatewayRequest(event))) return null;
  const controller = await controllerClient(event);
  if (!controller) return disconnected(event);
  const request = event.request;
  const { appRoute } = controller;
  const headers = [];
  request.headers.forEach((value, name) => headers.push([name, value]));
  const body = request.method === "GET" || request.method === "HEAD"
    ? null
    : await request.arrayBuffer();
  const channel = new MessageChannel();
  let timer, untrack;
  const response = new Promise((resolve, reject) => {
    timer = setTimeout(() => reject(new Error("gateway request timed out")), 60_000);
    untrack = track(controller, request, () => reject(new Error("Connection lost")));
    if (request.signal.aborted || controllers.get(controller.transportId) !== controller.client.id) return;
    channel.port1.onmessage = (message) => {
      clearTimeout(timer);
      resolve(message.data);
    };
    controller.client.postMessage(
      {
        type: "orqella.request",
        transportId: controller.transportId,
        request: {
          path: upstreamPath(request, appRoute),
          method: request.method,
          headers,
          body,
        },
        appOrigin: appRoute?.appOrigin || "",
      },
      [channel.port2, body].filter(Boolean),
    );
  });
  try {
    const result = await response;
    if (!result?.reached) {
      return new Response(result?.error || "gateway request failed", { status: 502 });
    }
    const responseHeaders = new Headers(result.headers || []);
    responseHeaders.set("cache-control", "no-store");
    const responseBody = [101, 204, 205, 304].includes(result.status) ? null : result.body;
    return new Response(responseBody, {
      status: result.status,
      statusText: result.statusText,
      headers: responseHeaders,
    });
  } catch (error) {
    return new Response(String(error?.message || error), { status: 502 });
  } finally {
    clearTimeout(timer);
    untrack?.();
    channel.port1.close();
  }
}

async function streamProxy(event) {
  if (!(await isGatewayRequest(event))) return null;
  const controller = await controllerClient(event);
  if (!controller) return disconnected(event);
  const request = event.request;
  const { appRoute } = controller;
  const headers = [];
  request.headers.forEach((value, name) => headers.push([name, value]));
  const channel = new MessageChannel();
  let streamController;
  let openResolve;
  let openReject;
  let openTimer;
  let untrack;
  const cancel = () => {
    clearTimeout(openTimer);
    untrack?.();
    try { channel.port2.postMessage({ type: "cancel" }); } catch {}
    channel.port2.close();
    const error = new Error("Connection lost");
    openReject(error);
    try { streamController.error(error); } catch {}
  };
  const opened = new Promise((resolve, reject) => {
    openResolve = resolve;
    openReject = reject;
    openTimer = setTimeout(() => reject(new Error("stream open timed out")), 30_000);
  });
  const body = new ReadableStream({
    start(controller) {
      streamController = controller;
    },
    cancel,
  });
  channel.port2.onmessage = (message) => {
    const data = message.data || {};
    if (data.type === "open") {
      clearTimeout(openTimer);
      openResolve(data);
    } else if (data.type === "chunk") {
      try {
        streamController.enqueue(new TextEncoder().encode(data.data));
      } catch {}
    } else if (data.type === "done") {
      untrack?.();
      clearTimeout(openTimer);
      openReject(new Error("Stream ended before opening"));
      channel.port2.close();
      try {
        streamController.close();
      } catch {}
    } else if (data.type === "error") {
      untrack?.();
      channel.port2.close();
      clearTimeout(openTimer);
      openReject?.(new Error(data.error || "stream failed"));
      try {
        streamController.error(new Error(data.error || "stream failed"));
      } catch {}
    }
  };
  untrack = track(controller, request, cancel);
  try {
    if (!request.signal.aborted && controllers.get(controller.transportId) === controller.client.id) {
      controller.client.postMessage({
        type: "orqella.stream",
        transportId: controller.transportId,
        request: { path: upstreamPath(request, appRoute), method: request.method, headers },
        appOrigin: appRoute?.appOrigin || "",
      }, [channel.port1]);
    }
    const meta = await opened;
    const responseHeaders = new Headers(meta.headers || []);
    responseHeaders.set("cache-control", "no-store");
    return new Response(body, {
      status: meta.status,
      statusText: meta.statusText,
      headers: responseHeaders,
    });
  } catch (error) {
    cancel();
    return new Response(String(error?.message || error), { status: 502 });
  }
}

self.addEventListener("fetch", (event) => {
  if (event.request.method === "OPTIONS") return;
  let url;
  try {
    url = new URL(event.request.url);
  } catch {
    return;
  }
  if (url.origin !== self.location.origin) return;
  if (url.pathname === "/connect-sw.js" || url.pathname === "/connect" || url.pathname.startsWith("/connect/")) return;
  const accept = event.request.headers.get("accept") || "";
  if (accept.includes("text/event-stream")) {
    if (event.request.method !== "GET" && event.request.method !== "HEAD") {
      event.respondWith(new Response("streaming requests must be GET", { status: 405 }));
      return;
    }
    event.respondWith((async () => (await streamProxy(event)) || fetch(event.request))());
    return;
  }
  event.respondWith((async () => (await proxy(event)) || fetch(event.request))());
});
