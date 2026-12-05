import { createServer } from "node:http";
import { readFile, stat } from "node:fs/promises";
import { extname, join, normalize, relative } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("..", import.meta.url)).replace(/\/+$/, "");
const spikePort = Number(process.env.PORT || 9095);
const gatewayPort = Number(process.env.GATEWAY_PORT || 9096);
const types = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".wasm": "application/wasm",
  ".map": "application/json; charset=utf-8",
  ".md": "text/markdown; charset=utf-8",
};

function handler(label, port) {
  return async (request, response) => {
    try {
      const url = new URL(request.url || "/", `http://${request.headers.host || "localhost"}`);
      const host = (url.hostname || "").toLowerCase();
      const appHost = port === gatewayPort && host.endsWith(".orqella.localhost");
      let path = decodeURIComponent(url.pathname === "/" ? "/index.html" : url.pathname);
      if (appHost
        && !path.startsWith("/__orqella_app_")
        && !path.startsWith("/app-origin-")
        && path !== "/spike.css") {
        path = "/app-origin.html";
      }
      const target = normalize(join(root, path));
      if (!target.startsWith(root + "/")) {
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
  };
}

for (const [port, label, files] of [
  [spikePort, "spike", "/"],
  [gatewayPort, "gateway", "/gateway.html"],
]) {
  createServer(handler(label, port)).listen(port, "127.0.0.1", () => {
    console.log(`Orqella Tailscale ${label}: http://127.0.0.1:${port}${files}`);
  });
}
console.log(`Serving ${relative(process.cwd(), root) || "."}`);
