// Runs inside desktop-wayland.sh's disposable network with the native WebView.
import { createHash } from "node:crypto";
import { createServer } from "node:http";
import { readFile, writeFile } from "node:fs/promises";

if (process.env.ORQELLA_HOME !== "/tmp/hub" || process.cwd() !== "/tmp") throw Error("Run via desktop-wayland.sh");
const base = "http://127.0.0.1:9477";
const bootstrap = await fetch(base + "/__orqella/bootstrap", {
  method: "POST", headers: { "X-Orqella": "1", "X-Orqella-Bootstrap": (await readFile("hub/data/bootstrap.token", "utf8")).trim() },
});
if (!bootstrap.ok) throw Error("Test session unavailable");
const headers = { "X-Orqella": "1", cookie: bootstrap.headers.get("set-cookie").split(";")[0], "Content-Type": "application/json" };
const modules = base + "/api/v1/nodes/local/modules";
const [sample] = await (await fetch(modules, { headers })).json();
if (sample.id !== "sample" || !(await fetch(modules + "/sample/permissions/reviewed", {
  method: "POST", headers, body: JSON.stringify({ permissions: ["app.open"], permission_revision: sample.permission_revision }),
})).ok) throw Error("Test grant failed");

let plainVisits = 0;
let savedVisits = 0;
let signIns = 0;
const server = createServer((req, res) => {
  if (req.url === "/must-not-open") void writeFile("unexpected", "");
  if (req.url === "/plain") {
    if (req.headers.cookie) {
      res.writeHead(403).end("Unexpected cookie");
      return;
    }
    const revisit = plainVisits++ > 0;
    void writeFile("plain-visits", String(plainVisits));
    res.writeHead(200, { "Content-Type": "text/html" }).end(`<!doctype html><h1>Checking plain app</h1><script>
      if (!window.OrqellaClient && !document.cookie &&
          localStorage.getItem("owner") === ${revisit ? '"fresh"' : "null"}) {
        localStorage.setItem("owner", "fresh");
        document.querySelector("h1").textContent = "Isolated plain app";
      }
    </script>`);
    return;
  }
  if (req.url === "/pair") {
    if (++signIns > 5) void writeFile("unexpected", "");
    console.log("App received handoff");
    res.writeHead(200, {
      "Content-Type": "text/html",
      "Set-Cookie": "login=desktop; Path=/; Secure; HttpOnly; SameSite=None; Partitioned",
    }).end(`<!doctype html><h1>Signing in</h1><script>
      history.pushState(null, "", "#verifying");
      history.pushState(null, "", "#done");
    </script>`);
    return;
  }
  if (req.url === "/saved.txt" && req.headers.cookie === "login=desktop") {
    res.writeHead(200, { "Content-Type": "text/plain", "Content-Disposition": "attachment" }).end("app window download");
    return;
  }
  if (req.url !== "/panel" || req.headers.cookie !== "login=desktop") {
    res.writeHead(403).end("Login missing");
    return;
  }
  res.writeHead(200, { "Content-Type": "text/html" }).end(`<!doctype html><h1>Waiting for socket</h1>
    <a download href="/saved.txt">Save file</a><p></p><script>
    const width = innerWidth;
    onresize = () => { document.querySelector("p").textContent = innerWidth < width ? "App enlarged" : "App normal"; };
    const status = document.querySelector("h1");
    const refused = new WebSocket("ws://" + location.host + "/refused");
    let opened = false;
    refused.onopen = () => { opened = true; };
    refused.onclose = () => {
      if (opened || document.cookie || window.OrqellaClient || window.__TAURI_INTERNALS__ ||
          window.webkit?.messageHandlers?.notify ||
          localStorage.getItem("owner") !== ${savedVisits++ ? '"saved"' : "null"}) return;
      localStorage.setItem("owner", "saved");
      const reload = performance.getEntriesByType("navigation")[0]?.type === "reload";
      const ws = new WebSocket("ws://" + location.host + (reload ? "/finish" : "/events"), ["first", "second"]);
      let greeted = false;
      ws.onmessage = event => {
        greeted = ws.protocol === "second" && event.data === "ok";
        if (reload) ws.close(1000);
      };
      ws.onclose = event => {
        if (greeted && event.code === 1000 && event.wasClean) {
          const child = document.createElement("iframe");
          child.hidden = true;
          status.textContent = "Checking child messages";
          onmessage = event => {
            if (event.source === child.contentWindow && event.data === "child attempted notice") {
              status.textContent = reload ? "Reloaded app" : "Socket login verified";
            }
          };
          document.body.append(child);
          child.contentDocument.write('<script>parent.postMessage({type:"orqella:notify",title:"Forbidden notice"}, "*");parent.postMessage("child attempted notice", "*");<\\/script>');
          child.contentDocument.close();
          parent.postMessage({type:"orqella:notify",title:"Orqella native notice",body:"Test"}, "*");
          history.pushState(null, "", "#detail");
          onpopstate = () => { status.textContent = "Previous page"; };
        } else status.textContent = "Socket ended " + event.code + (greeted ? " after greeting" : " before greeting");
      };
    };
  </script>`);
});
server.on("upgrade", (req, socket) => {
  socket.on("error", () => {});
  const login = req.headers.cookie === "login=desktop";
  const origin = req.headers.origin === "http://saved.orqella.localhost:9477";
  console.log("App upgrade", { login, origin, refused: req.url === "/refused" });
  if (!login || !origin || !["/events", "/finish"].includes(req.url) ||
      req.headers["sec-websocket-protocol"] !== "first, second") {
    socket.end("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
    return;
  }
  const key = createHash("sha1").update(req.headers["sec-websocket-key"] +
    "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest("base64");
  socket.write("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n" +
    `Sec-WebSocket-Accept: ${key}\r\nSec-WebSocket-Protocol: second\r\n\r\n`);
  const greeting = Buffer.from([0x81, 2, 111, 107]);
  const close = Buffer.from([0x88, 2, 3, 232]);
  socket.once("data", frame => {
    if (frame[0] !== 0x88) void writeFile("unexpected", "");
    socket.end(req.url === "/finish" ? close : undefined);
  });
  socket.on("end", () => socket.end());
  socket.write(req.url === "/finish" ? greeting : Buffer.concat([greeting, close]));
});
server.listen(32101, "127.0.0.1", () => writeFile("app.ready", ""));
