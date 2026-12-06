import assert from "node:assert/strict";
import { readFile, stat } from "node:fs/promises";
import { createServer } from "node:http";
import { connect as netConnect } from "node:net";
import { extname, join, normalize } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { firefox } from "playwright";
import { WebSocketServer } from "ws";

const root = fileURLToPath(new URL("../..", import.meta.url)).replace(/\/+$/, "");
const types = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".wasm": "application/wasm",
};

function listen(server) {
  return new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
}

function closeServer(server) {
  return new Promise((resolve) => server.close(resolve));
}

function staticHandler(request, response) {
  void (async () => {
    try {
      const url = new URL(request.url || "/", `http://${request.headers.host || "localhost"}`);
      const appHost = url.hostname.endsWith(".orqella.localhost");
      let path = decodeURIComponent(url.pathname);
      if (appHost
        && !path.startsWith("/__orqella_app_")
        && !path.startsWith("/app-origin-")
        && path !== "/spike.css") {
        path = "/app-origin.html";
      } else if (path === "/") {
        path = "/gateway.html";
      }
      const target = normalize(join(root, path));
      if (!target.startsWith(`${root}/`)) {
        response.writeHead(403).end("forbidden");
        return;
      }
      const info = await stat(target);
      if (!info.isFile()) {
        response.writeHead(404).end("not found");
        return;
      }
      const body = await readFile(target);
      const headers = {
        "content-type": types[extname(target)] || "application/octet-stream",
        "cache-control": "no-store",
        "content-length": body.length,
      };
      if (path === "/gateway-sw.js" || path === "/__orqella_app_sw.js") {
        headers["service-worker-allowed"] = "/";
      }
      response.writeHead(200, headers);
      response.end(body);
    } catch (error) {
      response.writeHead(404).end(String(error?.code || error));
    }
  })();
}

function shellPage(gatewayPort) {
  return `<!doctype html>
<html><head><meta charset="utf-8"><title>E2E shell</title></head>
<body>
  <div id="info">info:pending</div>
  <div id="ws">ws:pending</div>
  <div id="sse">sse:pending</div>
  <div id="missing">missing:pending</div>
  <div id="resolver">resolver:pending</div>
  <iframe id="app" src="http://opencode.orqella.localhost:${gatewayPort}/app"></iframe>
  <script>
    (async () => {
      const info = await fetch("/api/v1/info").then((response) => response.json());
      document.getElementById("info").textContent = "info:" + info.name;
      const ws = new WebSocket("/ws");
      ws.onopen = () => ws.send("hello");
      ws.onmessage = (event) => {
        document.getElementById("ws").textContent = "ws:" + event.data;
      };
      const events = new EventSource("/events");
      events.onmessage = (event) => {
        document.getElementById("sse").textContent = "sse:" + event.data;
        // keep the stream open for this run
      };
      const missing = await fetch("/missing");
      document.getElementById("missing").textContent = "missing:" + missing.status;
      const resolved = window.__ORQELLA_APP_ORIGIN_RESOLVER?.({ mount: "opencode", node: "local" });
      document.getElementById("resolver").textContent = "resolver:" + resolved;
    })().catch((error) => {
      document.getElementById("info").textContent = "error:" + error;
    });
  </script>
</body></html>`;
}

function appPage() {
  return `<!doctype html>
<html><head><meta charset="utf-8"><title>E2E app</title></head>
<body>
  <div id="info">info:pending</div>
  <div id="ws">ws:pending</div>
  <div id="sse">sse:pending</div>
  <div id="missing">missing:pending</div>
  <div id="badws">badws:pending</div>
  <script>
    (async () => {
      const info = await fetch("/api/app/echo").then((response) => response.json());
      document.getElementById("info").textContent = "info:" + info.mount + ":" + info.host;
      const ws = new WebSocket("/app/ws");
      ws.onopen = () => ws.send("app-hello");
      ws.onmessage = (event) => {
        document.getElementById("ws").textContent = "ws:" + event.data;
      };
      const events = new EventSource("/app/events");
      events.onmessage = (event) => {
        document.getElementById("sse").textContent = "sse:" + event.data;
        // keep the stream open for this run
      };
      const missing = await fetch("/api/app/missing");
      document.getElementById("missing").textContent = "missing:" + missing.status;
      const bad = new WebSocket("/app/fail");
      bad.onclose = () => { document.getElementById("badws").textContent = "badws:closed"; };
      bad.onerror = () => { document.getElementById("badws").textContent = "badws:error"; };
    })().catch((error) => {
      document.getElementById("info").textContent = "error:" + error;
    });
  </script>
</body></html>`;
}

test("real browser gateway serves shell, app origin, SSE, and WebSockets", async (t) => {
  const seen = [];
  let hubServer;
  let gatewayServer;
  let browser;

  t.after(async () => {
    await browser?.close().catch(() => {});
    gatewayServer?.closeAllConnections?.();
    hubServer?.closeAllConnections?.();
    if (gatewayServer) await closeServer(gatewayServer);
    if (hubServer) await closeServer(hubServer);
  });

  gatewayServer = createServer(staticHandler);
  await listen(gatewayServer);
  const gatewayPort = gatewayServer.address().port;

  const hubSockets = new WebSocketServer({ noServer: true });
  hubSockets.on("connection", (socket, request) => {
    const path = new URL(request.url, "http://hub.test").pathname;
    const prefix = path.startsWith("/app/") ? "app:" : "shell:";
    socket.on("message", (data, isBinary) => {
      socket.send(isBinary ? data : `${prefix}${data.toString()}`);
    });
  });

  hubServer = createServer((request, response) => {
    const url = new URL(request.url || "/", "http://hub.test");
    seen.push({
      path: url.pathname + url.search,
      host: request.headers.host || "",
      accept: request.headers.accept || "",
      method: request.method || "GET",
    });
    if (url.pathname === "/healthz") {
      const body = JSON.stringify({ ok: true, name: "Orqella", version: "test" });
      response.writeHead(200, { "content-type": "application/json", "content-length": body.length });
      response.end(body);
      return;
    }
    if (url.pathname === "/api/v1/info") {
      const body = JSON.stringify({ name: "Orqella E2E", version: "test" });
      response.writeHead(200, { "content-type": "application/json", "content-length": body.length });
      response.end(body);
      return;
    }
    if (url.pathname === "/api/v1/tailnet/identity") {
      if (!(request.headers.cookie || "").includes("sid=abc")) {
        response.writeHead(401, { "content-type": "text/plain", "content-length": "35" });
        response.end("a local Orqella session is required");
        return;
      }
      const body = JSON.stringify({
        identity: {
          hostname: "e2e-browser",
          login_name: "e2e@example.test",
          display_name: "E2E Browser",
        },
      });
      response.writeHead(200, { "content-type": "application/json", "content-length": body.length });
      response.end(body);
      return;
    }
    if (url.pathname === "/") {
      const body = shellPage(gatewayPort);
      response.writeHead(200, {
        "content-type": "text/html",
        "content-length": Buffer.byteLength(body),
        "set-cookie": "sid=abc; Path=/; HttpOnly; SameSite=Strict",
      });
      response.end(body);
      return;
    }
    if (url.pathname === "/app") {
      if (!(request.headers.cookie || "").includes("sid=abc")) {
        response.writeHead(401, { "content-type": "text/plain", "content-length": "35" });
        response.end("a local Orqella session is required");
        return;
      }
      const body = appPage();
      response.writeHead(200, {
        "content-type": "text/html",
        "content-length": Buffer.byteLength(body),
        // A hub proxy mount with frame=true produces this policy for the
        // loopback shell; the gateway must preserve it, not rewrite it.
        "content-security-policy": "frame-ancestors http://127.0.0.1:*",
      });
      response.end(body);
      return;
    }
    if (url.pathname === "/missing" || url.pathname === "/api/app/missing") {
      response.writeHead(404, { "content-type": "text/plain", "content-length": "9" });
      response.end("not found");
      return;
    }
    if (url.pathname === "/api/app/echo") {
      if (!(request.headers.cookie || "").includes("sid=abc")) {
        response.writeHead(401, { "content-type": "text/plain", "content-length": "35" });
        response.end("a local Orqella session is required");
        return;
      }
      const body = JSON.stringify({ mount: "opencode", host: request.headers.host || "" });
      response.writeHead(200, { "content-type": "application/json", "content-length": body.length });
      response.end(body);
      return;
    }
    if (url.pathname === "/events" || url.pathname === "/app/events") {
      if (!(request.headers.cookie || "").includes("sid=abc")) {
        response.writeHead(401, { "content-type": "text/plain", "content-length": "35" });
        response.end("a local Orqella session is required");
        return;
      }
      const label = url.pathname === "/events" ? "shell" : "app";
      response.writeHead(200, {
        "content-type": "text/event-stream",
        "cache-control": "no-cache",
        connection: "keep-alive",
      });
      response.write(`data: ${label}\n\n`);
      return;
    }
    response.writeHead(404, { "content-type": "text/plain" });
    response.end("not found");
  });
  hubServer.on("upgrade", (request, socket, head) => {
    const path = new URL(request.url, "http://hub.test").pathname;
    if (!path.endsWith("/ws")) {
      socket.destroy();
      return;
    }
    hubSockets.handleUpgrade(request, socket, head, (client) => {
      hubSockets.emit("connection", client, request);
    });
  });
  await listen(hubServer);
  const hubPort = hubServer.address().port;

  // The test dialer bridges the browser's raw stream to the mock hub over a
  // normal WebSocket, so no WASM login or real tailnet is needed.
  const bridge = new WebSocketServer({ noServer: true });
  gatewayServer.on("upgrade", (request, socket, head) => {
    const url = new URL(request.url || "/", "http://gateway.test");
    if (url.pathname !== "/__dial") {
      socket.destroy();
      return;
    }
    bridge.handleUpgrade(request, socket, head, (client) => {
      const target = netConnect(hubPort, "127.0.0.1");
      client.on("message", (data) => target.write(data));
      target.on("data", (data) => {
        if (client.readyState === client.OPEN) client.send(data);
      });
      target.on("close", () => client.close());
      target.on("error", () => client.close());
      client.on("close", () => target.destroy());
      client.on("error", () => target.destroy());
    });
  });

  browser = await firefox.launch({ headless: true });
  const page = await browser.newPage();
  const pageErrors = [];
  page.on("pageerror", (error) => pageErrors.push(error.message));
  page.on("console", (message) => {
    if (message.type() === "error") pageErrors.push(message.text());
  });

  await page.addInitScript(({ hubPort: targetPort }) => {
    window.__ORQELLA_TEST_NETMAP__ = {
      selfAddress: "100.64.0.1/32",
      peers: [{ name: "hub.test.", online: true, addresses: [] }],
    };
    window.__ORQELLA_TEST_DIAL__ = (host, port, callbacks) => {
      const socket = new WebSocket(
        `ws://localhost:${location.port}/__dial?target=${targetPort}`,
      );
      socket.binaryType = "arraybuffer";
      const opened = new Promise((resolve, reject) => {
        socket.onopen = () => resolve();
        socket.onerror = () => reject(new Error("test dial bridge failed"));
      });
      socket.onmessage = (event) => callbacks.onData(new Uint8Array(event.data));
      socket.onclose = () => callbacks.onClose("");
      return opened.then(() => ({
        write(bytes) {
          socket.send(bytes);
          return true;
        },
        close() {
          socket.close();
        },
      }));
    };
  }, { hubPort });

  await page.goto(`http://127.0.0.1:${gatewayPort}/gateway.html`);
  await page.click("#start");

  await page.waitForFunction(() => document.querySelector("#start")?.textContent === "Connected");
  await page.waitForFunction(() => document.querySelector("#identity")?.textContent?.includes("E2E Browser"));
  assert.equal(await page.textContent("#hub"), "https://hub.test:9443");

  const shell = page.frameLocator("#shell");
  await shell.locator("#info").filter({ hasText: "info:Orqella E2E" }).waitFor();
  await shell.locator("#sse").filter({ hasText: "sse:shell" }).waitFor();
  await shell.locator("#missing").filter({ hasText: "missing:404" }).waitFor();
  await shell.locator("#ws").filter({ hasText: "ws:shell:hello" }).waitFor();
  await shell
    .locator("#resolver")
    .filter({ hasText: `resolver:http://opencode.orqella.localhost:${gatewayPort}/` })
    .waitFor();

  const app = shell.frameLocator("#app");
  await app.locator("#info").filter({ hasText: "info:opencode:opencode.orqella.localhost" }).waitFor();
  await app.locator("#ws").filter({ hasText: "ws:app:app-hello" }).waitFor();
  await app.locator("#sse").filter({ hasText: "sse:app" }).waitFor();
  await app.locator("#missing").filter({ hasText: "missing:404" }).waitFor();
  await app.locator("#badws").filter({ hasText: /badws:(error|closed)/ }).waitFor();

  const appRequest = seen.find((entry) => entry.path === "/api/app/echo");
  assert.equal(appRequest.host, "opencode.orqella.localhost");
  assert.ok(seen.some((entry) => entry.path === "/events" && entry.accept.includes("text/event-stream")));
  assert.ok(seen.some((entry) => entry.path === "/app/events" && entry.accept.includes("text/event-stream")));
  assert.ok(seen.some((entry) => entry.path === "/api/v1/info" && entry.host === "hub.test:9443"));
  assert.ok(seen.some((entry) => entry.path.startsWith("/api/v1/tailnet/identity?ip=100.64.0.1")));
  assert.ok(
    seen.some(
      (entry) => entry.path === "/app" && entry.host === "opencode.orqella.localhost",
    ),
    "the app navigation should be proxied through the service worker",
  );
  assert.deepEqual(pageErrors, []);
});

test("gateway surfaces and opens the interactive Tailscale login", async (t) => {
  let gatewayServer;
  let browser;
  t.after(async () => {
    await browser?.close().catch(() => {});
    gatewayServer?.closeAllConnections?.();
    if (gatewayServer) await closeServer(gatewayServer);
  });

  gatewayServer = createServer(staticHandler);
  await listen(gatewayServer);
  const gatewayPort = gatewayServer.address().port;

  browser = await firefox.launch({ headless: true });
  const page = await browser.newPage();
  await page.addInitScript(() => {
    window.__ORQELLA_TEST_LOGIN__ = { url: "https://login.tailscale.com/a/e2e" };
  });
  await page.goto(`http://127.0.0.1:${gatewayPort}/gateway.html`);
  await page.click("#start");

  await page.locator("#login").waitFor({ state: "visible" });
  await page.waitForFunction(
    () => window.__orqellaGateway?.loginUrl === "https://login.tailscale.com/a/e2e",
  );
  assert.match(await page.textContent("#state"), /needs Tailscale login/);
  assert.equal(
    await page.evaluate(() => document.querySelector("#loginLink")?.getAttribute("href")),
    "https://login.tailscale.com/a/e2e",
  );
  assert.ok((await page.evaluate(() => window.__ORQELLA_TEST_LOGIN_CALLS)) >= 1);

  await page.evaluate(() => {
    window.__ORQELLA_OPENED = [];
    window.open = (url) => {
      window.__ORQELLA_OPENED.push(String(url));
      return null;
    };
  });
  await page.click("#login");
  assert.deepEqual(
    await page.evaluate(() => window.__ORQELLA_OPENED),
    ["https://login.tailscale.com/a/e2e"],
  );
});
