// Browser acceptance run against a real Tailscale tailnet.
//
// Usage:
//   TS_AUTHKEY=tskey-auth-... ORQELLA_HUB=https://hub.tailnet.ts.net:9443 \
//     npm run test:live
//
// Optional:
//   ORQELLA_CONTROL_URL=https://controlplane.tailscale.com
//   ORQELLA_ALLOW_HTTP=1                    # local Headscale / Serve HTTP
//   ORQELLA_APP_ORIGIN=http://opencode.orqella.localhost:9096/app
//   ORQELLA_APP_TEST_ORIGIN=http://opencode.orqella.localhost:{port}
//   ORQELLA_WS_PATH=/ws
//   ORQELLA_SSE_PATH=/events
//   ORQELLA_DOWNLOAD_PATH=/api/v1/info
//   ORQELLA_TAILNET_SESSION=1            # require a privileged Serve session
//
// The run starts a local static gateway, joins the tailnet as an ephemeral
// browser node, and measures end-to-end HTTP latency/throughput. It writes
// live-acceptance.json next to this script's package directory.
import { readFile, stat, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { extname, join, normalize } from "node:path";
import { fileURLToPath } from "node:url";
import { firefox } from "playwright";

const root = fileURLToPath(new URL("..", import.meta.url)).replace(/\/+$/, "");
const types = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".wasm": "application/wasm",
};

const authKey = process.env.TS_AUTHKEY || "";
const hub = process.env.ORQELLA_HUB || "";
if (!authKey) {
  console.error("TS_AUTHKEY is required (a Tailscale auth key or Headscale pre-auth key)");
  process.exit(2);
}
if (!hub) {
  console.error("ORQELLA_HUB is required, for example https://hub.tailnet.ts.net:9443");
  process.exit(2);
}

function handler(request, response) {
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

const server = createServer(handler);
await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
const port = server.address().port;
const base = `http://127.0.0.1:${port}`;
console.log(`gateway: ${base}/gateway.html`);

const browser = await firefox.launch({ headless: true });
const page = await browser.newPage();
const consoleErrors = [];
page.on("console", (message) => {
  if (message.type() === "error") consoleErrors.push(message.text());
});
page.on("pageerror", (error) => consoleErrors.push(error.message));

await page.addInitScript(({ allowHttp }) => {
  if (allowHttp) globalThis.__ORQELLA_ALLOW_HTTP__ = true;
}, { allowHttp: process.env.ORQELLA_ALLOW_HTTP === "1" });

const result = { hub, startedAt: new Date().toISOString(), checks: {}, measurements: {} };
try {
  await page.goto(`${base}/gateway.html`);
  await page.fill("#hubUrl", hub);
  await page.fill("#authKey", authKey);
  if (process.env.ORQELLA_CONTROL_URL) {
    await page.fill("#controlUrl", process.env.ORQELLA_CONTROL_URL);
  }
  await page.click("#start");

  await page.waitForFunction(
    () => document.querySelector("#start")?.textContent === "Connected",
    null,
    { timeout: 180_000 },
  );
  result.checks.state = await page.textContent("#state");
  result.checks.hub = await page.textContent("#hub");
  result.checks.identity = await page.textContent("#identity");

  const latency = await page.evaluate(async () => {
    const samples = [];
    for (let index = 0; index < 5; index += 1) {
      const started = performance.now();
      const response = await fetch("/healthz");
      await response.text();
      samples.push(performance.now() - started);
    }
    return samples;
  });
  result.measurements.healthzMs = latency;
  result.measurements.healthzAvgMs = latency.reduce((sum, value) => sum + value, 0) / latency.length;

  const info = await page.evaluate(async () => {
    const response = await fetch("/api/v1/info");
    return { status: response.status, body: await response.text() };
  });
  result.checks.infoStatus = info.status;
  result.checks.infoBody = info.body.slice(0, 500);

  const downloadPath = process.env.ORQELLA_DOWNLOAD_PATH || "/api/v1/info";
  const download = await page.evaluate(async (path) => {
    const started = performance.now();
    const response = await fetch(path);
    const body = await response.arrayBuffer();
    return { status: response.status, bytes: body.byteLength, ms: performance.now() - started };
  }, downloadPath);
  result.measurements.download = { path: downloadPath, ...download };
  if (download.ms > 0) {
    result.measurements.download.bytesPerSecond = Math.round((download.bytes * 1000) / download.ms);
  }

  const shellFrame = page
    .frames()
    .find((frame) => frame.url() === `${base}/`);
  if (!shellFrame) throw new Error("the Orqella shell iframe did not load");
  await shellFrame.waitForLoadState("domcontentloaded").catch(() => {});
  result.checks.shellUrl = shellFrame.url();
  result.checks.shellTitle = await shellFrame.title().catch(() => "");
  result.checks.shellText = (await shellFrame.locator("body").innerText().catch(() => "")).slice(0, 500);

  const appFrame = page.frames().find((frame) => frame.url().includes(".orqella.localhost"));
  if (appFrame) {
    result.checks.appOrigin = appFrame.url();
    result.checks.appText = (await appFrame.locator("body").innerText().catch(() => "")).slice(0, 500);
  } else if (process.env.ORQELLA_APP_ORIGIN) {
    throw new Error("ORQELLA_APP_ORIGIN was set but no app origin iframe appeared in the shell");
  }

  const appTestOrigin = (process.env.ORQELLA_APP_TEST_ORIGIN || "")
    .replaceAll("{port}", String(port))
    .replace(/\/+$/, "");
  if (appTestOrigin) {
    await page.evaluate((origin) => {
      const frame = document.createElement("iframe");
      frame.id = "orqella-live-app";
      frame.src = `${origin}/`;
      frame.style.width = "100%";
      frame.style.height = "600px";
      document.body.appendChild(frame);
    }, appTestOrigin);
    await page.waitForTimeout(6000);
    const liveApp = page.frames().find((frame) => frame.url().startsWith(`${appTestOrigin}/`));
    if (!liveApp) throw new Error("the live app-origin iframe did not load");
    result.checks.appTest = {
      url: liveApp.url(),
      title: await liveApp.title().catch(() => ""),
      text: (await liveApp.locator("body").innerText().catch(() => "")).slice(0, 500),
    };
    if (/Could not load the app|app relay is not ready|app request timed out/i.test(result.checks.appTest.text)) {
      throw new Error(`live app origin failed: ${result.checks.appTest.text}`);
    }
  }

  if (process.env.ORQELLA_TAILNET_SESSION === "1") {
    result.checks.tailnet = await shellFrame.evaluate(async () => {
      const read = async (response) => ({
        status: response.status,
        body: (await response.text()).slice(0, 1000),
      });
      const identity = await read(await fetch("/api/v1/tailnet/identity"));
      const session = await read(await fetch("/__orqella/tailnet-session", {
        method: "POST",
        headers: { "x-orqella": "1" },
      }));
      return { identity, session };
    });
    if (result.checks.tailnet.session.status !== 200) {
      throw new Error(`tailnet session exchange failed: ${result.checks.tailnet.session.body}`);
    }
  }

  if (process.env.ORQELLA_WS_PATH) {
    result.checks.websocket = await shellFrame.evaluate(async (path) => {
      return await new Promise((resolve, reject) => {
        const socket = new WebSocket(path);
        const timer = setTimeout(() => reject(new Error("WebSocket timed out")), 15_000);
        socket.onopen = () => socket.send("orqella-live-check");
        socket.onmessage = (event) => {
          clearTimeout(timer);
          socket.close();
          resolve(String(event.data).slice(0, 200));
        };
        socket.onerror = () => {
          clearTimeout(timer);
          reject(new Error("WebSocket failed"));
        };
      });
    }, process.env.ORQELLA_WS_PATH);
  }

  if (process.env.ORQELLA_SSE_PATH) {
    result.checks.sse = await shellFrame.evaluate(async (path) => {
      return await new Promise((resolve, reject) => {
        const events = new EventSource(path);
        const timer = setTimeout(() => reject(new Error("EventSource timed out")), 15_000);
        events.onmessage = (event) => {
          clearTimeout(timer);
          events.close();
          resolve(String(event.data).slice(0, 200));
        };
        events.onerror = () => {
          clearTimeout(timer);
          events.close();
          reject(new Error("EventSource failed"));
        };
      });
    }, process.env.ORQELLA_SSE_PATH);
  }

  result.consoleErrors = consoleErrors;
  result.ok = consoleErrors.length === 0;
} catch (error) {
  result.ok = false;
  result.error = String(error?.stack || error);
  result.consoleErrors = consoleErrors;
} finally {
  await browser.close();
  server.close();
}

await writeFile(join(root, "live-acceptance.json"), `${JSON.stringify(result, null, 2)}\n`);
console.log(JSON.stringify(result, null, 2));
process.exit(result.ok ? 0 : 1);
