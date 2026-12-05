import { createServer } from "node:http";
import { readFile, stat } from "node:fs/promises";
import { extname, join, normalize, relative } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("..", import.meta.url)).replace(/\/+$/, "");
const port = Number(process.env.PORT || 9095);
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

const server = createServer(async (request, response) => {
  try {
    const url = new URL(request.url || "/", `http://${request.headers.host || "localhost"}`);
    const path = decodeURIComponent(url.pathname === "/" ? "/index.html" : url.pathname);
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
    response.writeHead(200, {
      "content-type": types[extname(target)] || "application/octet-stream",
      "cache-control": "no-store",
      "content-length": body.length,
    });
    response.end(body);
  } catch (error) {
    response.writeHead(404).end(String(error?.code || error));
  }
});

server.listen(port, "127.0.0.1", () => {
  console.log(`Orqella Tailscale browser spike: http://127.0.0.1:${port}/`);
  console.log(`Serving ${relative(process.cwd(), root) || "."}`);
});
