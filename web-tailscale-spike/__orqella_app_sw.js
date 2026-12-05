// Per-app-origin service worker. It relays app requests to the app page,
// which forwards them to the gateway controller and its Tailscale transport.
self.addEventListener("install", (event) => event.waitUntil(self.skipWaiting()));
self.addEventListener("activate", (event) => event.waitUntil(self.clients.claim()));

async function appClient() {
  const clients = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
  return clients[0] || null;
}

function bypass(path) {
  return path.startsWith("/__orqella_app_") || path.startsWith("/app-origin-") || path === "/spike.css";
}

async function proxy(event) {
  const url = new URL(event.request.url);
  if (bypass(url.pathname)) return null;
  const client = await appClient();
  if (!client) {
    return new Response("app relay is not ready", { status: 503 });
  }
  const headers = [];
  event.request.headers.forEach((value, name) => headers.push([name, value]));
  const body = event.request.method === "GET" || event.request.method === "HEAD"
    ? null
    : await event.request.arrayBuffer();
  const channel = new MessageChannel();
  const response = new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("app request timed out")), 60_000);
    channel.port1.onmessage = (message) => {
      clearTimeout(timer);
      resolve(message.data);
    };
    client.postMessage(
      {
        type: "orqella.app.request",
        request: {
          path: `${url.pathname}${url.search}`,
          method: event.request.method,
          headers,
          body,
        },
      },
      [channel.port2, body].filter(Boolean),
    );
  });
  try {
    const result = await response;
    if (!result?.ok) return new Response(result?.error || "app request failed", { status: 502 });
    const responseHeaders = new Headers(result.headers || []);
    responseHeaders.set("cache-control", "no-store");
    const body = [101, 204, 205, 304].includes(result.status) ? null : result.body;
    return new Response(body, {
      status: result.status,
      statusText: result.statusText,
      headers: responseHeaders,
    });
  } catch (error) {
    return new Response(String(error?.message || error), { status: 502 });
  }
}

self.addEventListener("fetch", (event) => {
  event.respondWith((async () => (await proxy(event)) || fetch(event.request))());
});
