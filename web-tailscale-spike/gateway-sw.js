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
  return clients.find((client) => {
    try {
      return new URL(client.url).pathname === "/gateway.html";
    } catch {
      return false;
    }
  });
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
    if (!result?.ok) {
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
  event.respondWith(
    (async () => (await proxy(event)) || fetch(event.request))(),
  );
});
