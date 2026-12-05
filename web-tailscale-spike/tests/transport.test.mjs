import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import {
  TailnetTransport,
  decodeChunked,
  decodeWebSocketFrame,
  encodeWebSocketFrame,
  parseResponseHead,
} from "../transport.js";

const encoder = new TextEncoder();
const decoder = new TextDecoder();

function fakeIpn(responseText, { onRequest } = {}) {
  const writes = [];
  return {
    writes,
    dialTLS(host, port, callbacks) {
      let sent = false;
      const session = {
        write(bytes) {
          if (!bytes.length) return true;
          writes.push({ host, port, bytes });
          if (!sent) {
            sent = true;
            onRequest?.(decoder.decode(bytes), writes);
            queueMicrotask(() => {
              const response = encoder.encode(responseText);
              callbacks.onData(response);
              callbacks.onClose("");
            });
          }
          return true;
        },
        close() {
          callbacks.onClose("");
        },
      };
      return Promise.resolve(session);
    },
  };
}

test("HTTP request parses status, headers, body, and cookies", async () => {
  const ipn = fakeIpn(
    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nSet-Cookie: sid=abc; Path=/\r\n\r\nhi",
  );
  const transport = new TailnetTransport({ ipn, poolIdleMs: 0 });
  const response = await transport.request("https://hub.test/healthz");
  assert.equal(response.status, 200);
  assert.equal(response.ok, true);
  assert.equal(await response.text(), "hi");
  assert.equal(response.setCookie.length, 1);
  assert.match(decoder.decode(ipn.writes[0].bytes), /^GET \/healthz HTTP\/1\.1\r\n/);
  assert.match(decoder.decode(ipn.writes[0].bytes), /host: hub\.test/i);
  assert.match(decoder.decode(ipn.writes[0].bytes), /connection: keep-alive/i);
});

test("cookies are replayed on later requests to the same origin", async () => {
  const ipn = fakeIpn("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nSet-Cookie: sid=abc; Path=/\r\n\r\nok");
  const transport = new TailnetTransport({ ipn, poolIdleMs: 0 });
  await transport.request("https://hub.test/");
  await transport.request("https://hub.test/api/v1/info");
  const second = decoder.decode(ipn.writes.at(-1).bytes);
  assert.match(second, /cookie: sid=abc/i);
});

test("POST bodies and headers are sent", async () => {
  const ipn = fakeIpn("HTTP/1.1 204 No Content\r\n\r\n");
  const transport = new TailnetTransport({ ipn, poolIdleMs: 0 });
  const response = await transport.request("https://hub.test/api", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ ok: true }),
  });
  assert.equal(response.status, 204);
  const all = decoder.decode(Buffer.concat(ipn.writes.map((write) => Buffer.from(write.bytes))));
  assert.match(all, /^POST \/api HTTP\/1\.1/);
  assert.match(all, /content-type: application\/json/i);
  assert.match(all, /content-length: 11/i);
  assert.match(all, /\{"ok":true\}$/);
});

test("chunked bodies are decoded", async () => {
  const ipn = fakeIpn(
    "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n",
  );
  const transport = new TailnetTransport({ ipn, poolIdleMs: 0 });
  const response = await transport.request("https://hub.test/");
  assert.equal(await response.text(), "hello world");
});

test("redirects are followed and POST becomes GET on 303", async () => {
  const responses = [
    "HTTP/1.1 303 See Other\r\nLocation: /new\r\nContent-Length: 0\r\n\r\n",
    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
  ];
  const writes = [];
  let index = 0;
  const ipn = {
    dialTLS(host, port, callbacks) {
      const response = responses[index++];
      let sent = false;
      return Promise.resolve({
        write(bytes) {
          if (!bytes.length) return true;
          writes.push(decoder.decode(bytes));
          if (!sent) {
            sent = true;
            queueMicrotask(() => {
              callbacks.onData(encoder.encode(response));
              callbacks.onClose("");
            });
          }
          return true;
        },
        close() { callbacks.onClose(""); },
      });
    },
  };
  const transport = new TailnetTransport({ ipn, poolIdleMs: 0 });
  const response = await transport.request("https://hub.test/old", {
    method: "POST",
    body: "x",
  });
  assert.equal(await response.text(), "ok");
  assert.match(writes[0], /^POST \/old/);
  assert.ok(writes.some((value) => /^GET \/new/.test(value)), writes.join("|"));
});

test("aborted requests fail before opening a stream", async () => {
  const transport = new TailnetTransport({ ipn: fakeIpn("HTTP/1.1 200 OK\r\n\r\n") });
  const controller = new AbortController();
  controller.abort();
  await assert.rejects(
    transport.request("https://hub.test/", { signal: controller.signal }),
    /aborted/i,
  );
});

test("streaming bodies yield chunks without buffering the full response", async () => {
  const ipn = fakeIpn(
    "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n",
  );
  const transport = new TailnetTransport({ ipn, poolIdleMs: 0 });
  const response = await transport.stream("https://hub.test/events");
  const chunks = [];
  for await (const chunk of response.body) chunks.push(decoder.decode(chunk));
  assert.equal(response.status, 200);
  assert.equal(chunks.join(""), "hello world");
});

test("aborting a streamed response closes the body iterator", async () => {
  const ipn = {
    dialTLS(host, port, callbacks) {
      return Promise.resolve({
        write(bytes) {
          if (decoder.decode(bytes).startsWith("GET ")) {
            queueMicrotask(() => {
              callbacks.onData(
                encoder.encode("HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\npartial"),
              );
            });
          }
          return true;
        },
        close() {},
      });
    },
  };
  const transport = new TailnetTransport({ ipn, poolIdleMs: 0 });
  const controller = new AbortController();
  const response = await transport.stream("https://hub.test/events", {
    signal: controller.signal,
  });
  const iterator = response.body[Symbol.asyncIterator]();
  const first = await iterator.next();
  assert.equal(decoder.decode(first.value), "partial");
  controller.abort();
  const next = await iterator.next();
  assert.equal(next.done, true);
  response.close();
});

test("plain HTTP is rejected unless the transport explicitly allows it", async () => {
  const ipn = {
    dialTCP(host, port, callbacks) {
      callbacks.onData(encoder.encode("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok"));
      return Promise.resolve({ write() { return true; }, close() {} });
    },
  };
  const strict = new TailnetTransport({ ipn, poolIdleMs: 0 });
  await assert.rejects(strict.request("http://hub.test/healthz"), /requires https/);
  const allowed = new TailnetTransport({ ipn, allowHttp: true, poolIdleMs: 0 });
  const response = await allowed.request("http://hub.test/healthz");
  assert.equal(response.status, 200);
  assert.equal(await response.text(), "ok");
});

test("response headers and chunk decoder reject malformed input", () => {
  const head = parseResponseHead(
    encoder.encode("HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nX-A: one\r\nX-A: two\r\n\r\n"),
  );
  assert.equal(head.status, 404);
  assert.equal(head.statusText, "Not Found");
  assert.equal(head.headers.get("x-a"), "one, two");
  assert.throws(() => decodeChunked(encoder.encode("zz\r\nhello\r\n0\r\n\r\n")), /chunk size/);
});

test("WebSocket frames round-trip with masking", () => {
  const frame = encodeWebSocketFrame(0x1, "hello");
  const decoded = decodeWebSocketFrame(frame);
  assert.equal(decoded.opcode, 0x1);
  assert.equal(decoded.fin, true);
  assert.equal(decoded.masked, true);
  assert.equal(decoder.decode(decoded.payload), "hello");
});

test("large WebSocket frames use extended length", () => {
  const payload = new Uint8Array(200).fill(7);
  const frame = encodeWebSocketFrame(0x2, payload);
  const decoded = decodeWebSocketFrame(frame);
  assert.equal(decoded.payload.length, 200);
  assert.deepEqual(decoded.payload, payload);
});

test("WebSocket handshake includes Hub Origin and cookies", async () => {
  let request = "";
  const ipn = {
    dialTLS(host, port, callbacks) {
      return Promise.resolve({
        write(bytes) {
          request += decoder.decode(bytes);
          if (request.includes("\r\n\r\n") && !request.includes("HTTP/1.1 101")) {
            const key = /Sec-WebSocket-Key: (.+)/i.exec(request)?.[1]?.trim();
            const accept = createHash("sha1")
              .update(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`)
              .digest("base64");
            const response = `HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`;
            callbacks.onData(encoder.encode(response));
          }
          return true;
        },
        close() {
          callbacks.onClose("");
        },
      });
    },
  };
  const transport = new TailnetTransport({ ipn, poolIdleMs: 0 });
  transport.cookies.set("https://hub.test", new Map([["sid", "abc"]]));
  const socket = await transport.connectWebSocket("wss://hub.test/ws");
  const opened = new Promise((resolve) => socket.addEventListener("open", resolve, { once: true }));
  await opened;
  assert.equal(socket.readyState, 1);
  assert.match(request, /Origin: https:\/\/hub\.test/);
  assert.match(request, /Cookie: sid=abc/);
  socket.close();
});
