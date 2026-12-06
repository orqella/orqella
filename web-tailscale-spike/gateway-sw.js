// Service-worker side of the Tailscale browser gateway.
//
// The controller page owns the WASM Tailscale node and transport. This worker
// intercepts gateway-origin requests, asks the controller to proxy them
// through the tailnet, and returns a normal browser Response.
import { shouldProxyRequest } from "./gateway-core.js";

self.addEventListener("install", (event) => {
  event.waitUntil(self.skipWaiting());
});

self.addEventListener("activate", (event) => {
  event.waitUntil(self.clients.claim());
});

async function controllerClient() {
  const clients = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
  const controllers = clients.filter((client) => {
    try {
      return new URL(client.url).pathname === "/gateway.html";
    } catch {
      return false;
    }
  });
  // One service worker serves every gateway tab on this origin. Refuse to
  // route when two hubs are open at once rather than silently sending one
  // tab's cookies and requests through the other tab's Tailscale node.
  return controllers.length === 1 ? controllers[0] : null;
}

async function streamProxy(event) {
  const request = event.request;
  const controller = await controllerClient();
  if (!controller) return new Response("open exactly one gateway controller tab", { status: 503 });
  const headers = [];
  request.headers.forEach((value, name) => headers.push([name, value]));
  const channel = new MessageChannel();
  let streamController;
  let openResolve;
  let openReject;
  let openTimer;
  const opened = new Promise((resolve, reject) => {
    openResolve = resolve;
    openReject = reject;
    openTimer = setTimeout(() => reject(new Error("stream open timed out")), 30_000);
  });
  const body = new ReadableStream({
    start(controller) {
      streamController = controller;
    },
    cancel() {
      try {
        channel.port2.postMessage({ type: "cancel" });
      } catch {}
    },
  });
  channel.port2.onmessage = (message) => {
    const data = message.data || {};
    if (data.type === "open") {
      clearTimeout(openTimer);
      openResolve(data);
    }
    else if (data.type === "chunk") {
      try {
        streamController.enqueue(new TextEncoder().encode(data.data));
      } catch {}
    } else if (data.type === "done") {
      try {
        streamController.close();
      } catch {}
    } else if (data.type === "error") {
      clearTimeout(openTimer);
      openReject?.(new Error(data.error || "stream failed"));
      try {
        streamController.error(new Error(data.error || "stream failed"));
      } catch {}
    }
  };
  controller.postMessage(
    {
      type: "orqella.stream",
      request: {
        path: `${new URL(request.url).pathname}${new URL(request.url).search}`,
        method: request.method,
        headers,
      },
    },
    [channel.port1],
  );
  try {
    const meta = await opened;
    const responseHeaders = new Headers(meta.headers || []);
    responseHeaders.set("cache-control", "no-store");
    return new Response(body, {
      status: meta.status,
      statusText: meta.statusText,
      headers: responseHeaders,
    });
  } catch (error) {
    try {
      streamController.error(error);
    } catch {}
    return new Response(String(error?.message || error), { status: 502 });
  }
}

async function proxy(event) {
  const request = event.request;
  if (!shouldProxyRequest(request.url, self.location.origin)) return null;
  const controller = await controllerClient();
  if (!controller) {
    return new Response(
      "<!doctype html><title>Orqella gateway</title><p>Start the Tailscale controller page first.</p>",
      { status: 503, headers: { "content-type": "text/html; charset=utf-8" } },
    );
  }
  const headers = [];
  request.headers.forEach((value, name) => headers.push([name, value]));
  const body = request.method === "GET" || request.method === "HEAD"
    ? null
    : await request.arrayBuffer();
  const channel = new MessageChannel();
  const response = new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("gateway request timed out")), 60_000);
    channel.port1.onmessage = (message) => {
      clearTimeout(timer);
      resolve(message.data);
    };
    controller.postMessage(
      {
        type: "orqella.request",
        request: {
          path: `${new URL(request.url).pathname}${new URL(request.url).search}`,
          method: request.method,
          headers,
          body,
        },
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
  }
}

self.addEventListener("fetch", (event) => {
  const accept = event.request.headers.get("accept") || "";
  if (accept.includes("text/event-stream")) {
    if (event.request.method !== "GET" && event.request.method !== "HEAD") {
      event.respondWith(new Response("streaming requests must be GET", { status: 405 }));
      return;
    }
    event.respondWith(streamProxy(event));
    return;
  }
  event.respondWith(
    (async () => (await proxy(event)) || fetch(event.request))(),
  );
});
