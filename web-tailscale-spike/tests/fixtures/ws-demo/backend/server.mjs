import { createHash } from "node:crypto";
import { createServer } from "node:http";
import { decodeWebSocketFrame, encodeWebSocketFrame } from "./transport.js";

const port = Number(process.env.ORQELLA_MODULE_PORT);
const token = process.env.ORQELLA_MODULE_TOKEN || "";

const server = createServer((request, response) => {
  if (request.url === "/health") {
    response.writeHead(200, { "content-type": "application/json" });
    response.end('{"ok":true}');
    return;
  }
  response.writeHead(404);
  response.end();
});

server.on("upgrade", (request, socket) => {
  if (request.headers["x-orqella-module-token"] !== token) {
    socket.destroy();
    return;
  }
  const key = request.headers["sec-websocket-key"] || "";
  const accept = createHash("sha1")
    .update(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`)
    .digest("base64");
  socket.write(
    "HTTP/1.1 101 Switching Protocols\r\n" +
      "Upgrade: websocket\r\n" +
      "Connection: Upgrade\r\n" +
      `Sec-WebSocket-Accept: ${accept}\r\n\r\n`,
  );
  socket.on("data", (data) => {
    try {
      const frame = decodeWebSocketFrame(new Uint8Array(data));
      if (frame.opcode === 0x1) {
        const payload = `echo:${Buffer.from(frame.payload).toString("utf8")}`;
        socket.write(Buffer.from(encodeWebSocketFrame(0x1, payload, { mask: false })));
      } else if (frame.opcode === 0x8) {
        socket.end(Buffer.from(encodeWebSocketFrame(0x8, frame.payload, { mask: false })));
      }
    } catch {
      socket.destroy();
    }
  });
});

server.listen(port, "127.0.0.1");
