import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createServer } from "node:http";
import { connect as netConnect } from "node:net";
import { Readable } from "node:stream";
import test from "node:test";
import {
  TailnetTransport,
  decodeWebSocketFrame,
  encodeWebSocketFrame,
} from "../transport.js";

const decoder = new TextDecoder();

function fakeIpn(port) {
  return {
    dialTLS(host, portNumber, callbacks) {
      const socket = new netConnect(port, "127.0.0.1");
      let connected = false;
      const pending = [];
      socket.on("connect", () => {
        connected = true;
        for (const chunk of pending.splice(0)) socket.write(chunk);
      });
      socket.on("data", (chunk) => callbacks.onData(new Uint8Array(chunk)));
      socket.on("close", () => callbacks.onClose(""));
      socket.on("error", (error) => callbacks.onClose(String(error)));
      return Promise.resolve({
        write(bytes) {
          const value = Buffer.from(bytes);
          if (connected) socket.write(value);
          else pending.push(value);
          return true;
        },
        close() {
          socket.end();
        },
      });
    },
  };
}


function takeFrame(buffer) {
  if (buffer.length < 2) return null;
  let length = buffer[1] & 0x7f;
  let offset = 2;
  if (length === 126) {
    if (buffer.length < 4) return null;
    length = buffer.readUInt16BE(2);
    offset = 4;
  } else if (length === 127) {
    if (buffer.length < 10) return null;
    length = Number(buffer.readBigUInt64BE(2));
    offset = 10;
  }
  const masked = Boolean(buffer[1] & 0x80);
  if (masked) offset += 4;
  const total = offset + length;
  if (buffer.length < total) return null;
  return { frame: buffer.subarray(0, total), rest: buffer.subarray(total) };
}

test("transport talks HTTP, cookies, POST, and WebSocket over a real stream", async () => {
  let infoCookie = "";
  let postBody = "";
  let wsOrigin = "";
  let wsCookie = "";
  const server = createServer((request, response) => {
    if (request.url === "/") {
      response.setHeader("set-cookie", "sid=abc; Path=/");
      response.setHeader("content-type", "text/html");
      response.end("<html><head></head><body>shell</body></html>");
    } else if (request.url === "/healthz") {
      response.end("ok");
    } else if (request.url === "/api/v1/info") {
      infoCookie = request.headers.cookie || "";
      response.setHeader("content-type", "application/json");
      response.end(JSON.stringify({ version: "0.11.3" }));
    } else if (request.url === "/api/echo" && request.method === "POST") {
      const chunks = [];
      request.on("data", (chunk) => chunks.push(chunk));
      request.on("end", () => {
        postBody = Buffer.concat(chunks).toString();
        response.end("posted");
      });
    } else {
      response.statusCode = 404;
      response.end("missing");
    }
  });
  const sockets = new Set();
  server.on("connection", (socket) => {
    sockets.add(socket);
    socket.on("close", () => sockets.delete(socket));
  });
  server.on("upgrade", (request, socket) => {
    wsOrigin = request.headers.origin || "";
    wsCookie = request.headers.cookie || "";
    const key = request.headers["sec-websocket-key"];
    const accept = createHash("sha1")
      .update(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`)
      .digest("base64");
    socket.write(
      `HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`,
    );
    let buffer = Buffer.alloc(0);
    socket.on("data", (chunk) => {
      buffer = Buffer.concat([buffer, chunk]);
      while (true) {
        const parsed = takeFrame(buffer);
        if (!parsed) break;
        buffer = parsed.rest;
        const frame = decodeWebSocketFrame(new Uint8Array(parsed.frame));
        if (frame.opcode === 0x1) {
          socket.write(
            Buffer.from(encodeWebSocketFrame(0x1, decoder.decode(frame.payload), { mask: false })),
          );
        } else if (frame.opcode === 0x2) {
          socket.write(
            Buffer.from(encodeWebSocketFrame(0x2, frame.payload, { mask: false })),
          );
        }
        if (frame.opcode === 0x8) {
          socket.end();
          break;
        }
      }
    });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = server.address().port;
  server.unref();

  try {
    const transport = new TailnetTransport({ ipn: fakeIpn(port) });
    const shell = await transport.request("https://hub.test/");
    assert.equal(shell.status, 200);
    assert.match(await shell.text(), /shell/);

    const info = await transport.request("https://hub.test/api/v1/info");
    assert.deepEqual(await info.json(), { version: "0.11.3" });
    assert.match(infoCookie, /sid=abc/);

    const post = await transport.request("https://hub.test/api/echo", {
      method: "POST",
      body: "hello",
    });
    assert.equal(await post.text(), "posted");
    assert.equal(postBody, "hello");

    const streamed = await transport.request("https://hub.test/api/echo", {
      method: "POST",
      bodyStream: Readable.from(["hello", " ", "world"]),
    });
    assert.equal(await streamed.text(), "posted");
    assert.equal(postBody, "hello world");

    const socket = await transport.connectWebSocket("wss://hub.test/ws");
    const message = new Promise((resolve) => {
      socket.addEventListener("message", (event) => resolve(event.data));
    });
    socket.send("echo");
    assert.equal(await message, "echo");
    assert.match(wsOrigin, /https:\/\/hub\.test/);
    assert.match(wsCookie, /sid=abc/);
    const binary = new Promise((resolve) => {
      socket.addEventListener("message", (event) => resolve(event.data), { once: true });
    });
    socket.send(new Uint8Array([1, 2, 3]));
    const returned = new Uint8Array(await binary);
    assert.deepEqual([...returned], [1, 2, 3]);
    socket.close();
  } finally {
    for (const socket of sockets) socket.destroy();
    server.closeAllConnections?.();
    server.close();
  }
});

test("HTTP keep-alive reuses a tailnet stream", async () => {
  let dials = 0;
  const server = createServer((request, response) => {
    response.setHeader("content-length", "2");
    response.end("ok");
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = server.address().port;
  server.unref();
  const sockets = new Set();
  server.on("connection", (socket) => {
    sockets.add(socket);
    socket.on("close", () => sockets.delete(socket));
  });
  const ipn = {
    dialTLS(host, portNumber, callbacks) {
      dials += 1;
      const socket = netConnect(port, "127.0.0.1");
      socket.on("data", (chunk) => callbacks.onData(new Uint8Array(chunk)));
      socket.on("close", () => callbacks.onClose(""));
      socket.on("error", (error) => callbacks.onClose(String(error)));
      return Promise.resolve({
        write(bytes) {
          socket.write(Buffer.from(bytes));
          return true;
        },
        close() {
          socket.end();
        },
      });
    },
  };
  const transport = new TailnetTransport({ ipn });
  try {
    assert.equal(await (await transport.request("https://hub.test/")).text(), "ok");
    assert.equal(await (await transport.request("https://hub.test/")).text(), "ok");
    assert.equal(dials, 1);
  } finally {
    transport.close();
    for (const socket of sockets) socket.destroy();
    server.closeAllConnections?.();
    server.close();
  }
});
