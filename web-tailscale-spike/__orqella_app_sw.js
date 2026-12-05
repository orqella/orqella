// Per-app-origin service worker. It relays app requests to the app page,
// which forwards them to the gateway controller and its Tailscale transport.
self.addEventListener("install", (event) => event.waitUntil(self.skipWaiting()));
self.addEventListener("activate", (event) => event.waitUntil(self.clients.claim()));

async function appClient(event) {
  if (event?.clientId) {
    const client = await self.clients.get(event.clientId);
    if (client) return client;
  }
  const clients = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
  return clients[0] || null;
}

function bypass(path) {
  return path.startsWith("/__orqella_app_")
    || path.startsWith("/app-origin-")
    || path === "/app-origin.html"
    || path === "/spike.css";
}

async function streamProxy(event) {
  const client = await appClient(event);
  if (!client) return new Response("app relay is not ready", { status: 503 });
  const request = event.request;
  const url = new URL(request.url);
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
  client.postMessage(
    {
      type: "orqella.app.stream",
      request: {
        path: `${url.pathname}${url.search}`,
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
  const url = new URL(event.request.url);
  if (bypass(url.pathname)) return null;
  const client = await appClient(event);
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
    if (!result?.reached) return new Response(result?.error || "app request failed", { status: 502 });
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
  const accept = event.request.headers.get("accept") || "";
  if (accept.includes("text/event-stream")) {
    if (event.request.method !== "GET" && event.request.method !== "HEAD") {
      event.respondWith(new Response("streaming requests must be GET", { status: 405 }));
      return;
    }
    event.respondWith(streamProxy(event));
    return;
  }
  event.respondWith((async () => (await proxy(event)) || fetch(event.request))());
});
