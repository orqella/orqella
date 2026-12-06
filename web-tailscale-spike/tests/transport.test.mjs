import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import {
  ByteQueue,
  TailnetTransport,
  TailnetWebSocket,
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

test("chunked trailers are consumed before a keep-alive reuse", async () => {
  const responses = [
    "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\nX-Trace: one\r\n\r\n",
    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
  ];
  let index = 0;
  const ipn = {
    dialTLS(host, port, callbacks) {
      return Promise.resolve({
        write(bytes) {
          if (!bytes.length) return true;
          const response = responses[index++];
          if (response) {
            queueMicrotask(() => callbacks.onData(encoder.encode(response)));
          }
          return true;
        },
        close() {},
      });
    },
  };
  const transport = new TailnetTransport({ ipn, poolIdleMs: 1_000 });
  try {
    assert.equal(await (await transport.request("https://hub.test/a")).text(), "hello");
    assert.equal(await (await transport.request("https://hub.test/b")).text(), "ok");
  } finally {
    transport.close();
  }
});

test("malformed chunked trailers fail instead of poisoning keep-alive", async () => {
  const ipn = fakeIpn(
    "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nX-Trace: missing-crlf",
  );
  const transport = new TailnetTransport({ ipn, poolIdleMs: 1_000 });
  await assert.rejects(transport.request("https://hub.test/"), /connection closed/i);
  transport.close();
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

test("streaming bodies are dropped on 303 and rejected on 307", async () => {
  const run = async (redirectStatus) => {
    const responses = [
      `HTTP/1.1 ${redirectStatus} Redirect\r\nLocation: /new\r\nContent-Length: 0\r\n\r\n`,
      "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
    ];
    let index = 0;
    const writes = [];
    const ipn = {
      dialTLS(host, port, callbacks) {
        return Promise.resolve({
          write(bytes) {
            if (!bytes.length) return true;
            const text = decoder.decode(bytes);
            writes.push(text);
            if (/^(GET|POST) \//.test(text)) {
              const response = responses[index++];
              if (response) queueMicrotask(() => callbacks.onData(encoder.encode(response)));
            }
            return true;
          },
          close() {},
        });
      },
    };
    const transport = new TailnetTransport({ ipn, poolIdleMs: 0 });
    const body = (async function* () { yield "hello"; })();
    return { transport, writes, request: transport.request("https://hub.test/old", { method: "POST", bodyStream: body }) };
  };

  const redirected = await run(303);
  assert.equal(await (await redirected.request).text(), "ok");
  assert.ok(redirected.writes.some((write) => /^POST \/old/.test(write)));
  assert.ok(redirected.writes.some((write) => /^GET \/new/.test(write)));
  assert.ok(!redirected.writes.some((write) => /^GET \/new[\s\S]*transfer-encoding: chunked/i.test(write)));
  redirected.transport.close();

  const replay = await run(307);
  await assert.rejects(replay.request, /cannot replay/i);
  replay.transport.close();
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

test("streaming requests replay cookies from the transport jar", async () => {
  const ipn = fakeIpn("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello");
  const transport = new TailnetTransport({ ipn, poolIdleMs: 0 });
  transport.cookies.set("https://hub.test", new Map([["sid", "abc"]]));
  const response = await transport.stream("https://hub.test/events");
  const chunks = [];
  for await (const chunk of response.body) chunks.push(decoder.decode(chunk));
  response.close();
  assert.equal(chunks.join(""), "hello");
  assert.match(decoder.decode(ipn.writes[0].bytes), /Cookie: sid=abc/i);
});

test("aborting while the tailnet dial is pending rejects after it resolves", async () => {
  let resolveDial;
  const ipn = {
    dialTLS() {
      return new Promise((resolve) => {
        resolveDial = resolve;
      });
    },
  };
  const transport = new TailnetTransport({ ipn, poolIdleMs: 0 });
  const controller = new AbortController();
  const pending = transport.request("https://hub.test/", { signal: controller.signal });
  controller.abort();
  resolveDial({ write() { return true; }, close() {} });
  await assert.rejects(pending, /abort/i);
});

test("WebSocket handshake times out instead of hanging", async () => {
  const ipn = {
    dialTLS() {
      return Promise.resolve({ write() { return true; }, close() {} });
    },
  };
  const transport = new TailnetTransport({ ipn, timeoutMs: 20, poolIdleMs: 0 });
  await assert.rejects(
    transport.connectWebSocket("wss://hub.test/ws"),
    /handshake timed out/i,
  );
});

test("streamed response headers time out instead of hanging", async () => {
  const ipn = {
    dialTLS() {
      return Promise.resolve({ write() { return true; }, close() {} });
    },
  };
  const transport = new TailnetTransport({ ipn, timeoutMs: 20, poolIdleMs: 0 });
  await assert.rejects(transport.stream("https://hub.test/events"), /timed out/i);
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

test("truncated streamed downloads reject instead of ending silently", async () => {
  const ipn = {
    dialTLS(host, port, callbacks) {
      return Promise.resolve({
        write(bytes) {
          if (decoder.decode(bytes).startsWith("GET ")) {
            queueMicrotask(() => {
              callbacks.onData(
                encoder.encode("HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\npartial"),
              );
              callbacks.onClose("");
            });
          }
          return true;
        },
        close() {},
      });
    },
  };
  const transport = new TailnetTransport({ ipn, poolIdleMs: 0 });
  const response = await transport.stream("https://hub.test/file");
  await assert.rejects(async () => {
    for await (const _chunk of response.body) {
      // consume until the expected failure
    }
  }, /before the response was complete/i);
  response.close();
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
  await assert.rejects(iterator.next(), /abort/i);
  response.close();
});

test("IPv6 literal hosts are passed to dial without brackets", async () => {
  const seen = [];
  const ipn = {
    dialTLS(host, port, callbacks) {
      seen.push(host);
      callbacks.onData(encoder.encode("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok"));
      return Promise.resolve({ write() { return true; }, close() {} });
    },
  };
  const transport = new TailnetTransport({ ipn, poolIdleMs: 0 });
  await transport.request("https://[::1]/");
  assert.deepEqual(seen, ["::1"]);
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

test("ByteQueue.readUntil waits for a delimiter split across packets", async () => {
  const queue = new ByteQueue();
  queue.push(encoder.encode("HTTP/1.1 200"));
  const header = queue.readUntil("\r\n\r\n");
  await nextTask();
  queue.push(encoder.encode(" OK\r\nContent-Length: 2\r\n\r\n"));
  assert.equal(
    decoder.decode(await header),
    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n",
  );
});

test("invalid content-length is rejected before body parsing", async () => {
  const ipn = fakeIpn("HTTP/1.1 200 OK\r\nContent-Length: nope\r\n\r\n");
  const transport = new TailnetTransport({ ipn, poolIdleMs: 0 });
  await assert.rejects(transport.request("https://hub.test/"), /content-length/i);
});

test("response headers and chunk decoder reject malformed input", () => {
  const head = parseResponseHead(
    encoder.encode("HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nX-A: one\r\nX-A: two\r\n\r\n"),
  );
  assert.equal(head.status, 404);
  assert.equal(head.statusText, "Not Found");
  assert.equal(head.headers.get("x-a"), "one, two");
  assert.throws(() => decodeChunked(encoder.encode("zz\r\nhello\r\n0\r\n\r\n")), /chunk size/);
  assert.throws(() => decodeChunked(encoder.encode("5\r\nhello\r\n")), /missing zero chunk/);
});

function websocketHarness() {
  const queue = new ByteQueue();
  const writes = [];
  const connection = {
    queue,
    write(bytes) {
      writes.push(bytes);
      return true;
    },
    close() {
      queue.close();
    },
  };
  const socket = new TailnetWebSocket(connection);
  return { socket, queue, writes };
}

const nextTask = () => new Promise((resolve) => setTimeout(resolve, 0));

test("WebSocket reassembles fragmented text and binary messages", async () => {
  const { socket, queue } = websocketHarness();
  const messages = [];
  socket.addEventListener("message", (event) => messages.push(event.data));
  queue.push(encodeWebSocketFrame(0x1, "hel", { fin: false, mask: false }));
  queue.push(encodeWebSocketFrame(0x0, "lo", { fin: true, mask: false }));
  queue.push(encodeWebSocketFrame(0x2, new Uint8Array([1, 2]), { fin: false, mask: false }));
  queue.push(encodeWebSocketFrame(0x0, new Uint8Array([3]), { fin: true, mask: false }));
  await nextTask();
  assert.equal(messages[0], "hello");
  assert.deepEqual([...new Uint8Array(messages[1])], [1, 2, 3]);
});

test("WebSocket reads extended-length server frames", async () => {
  const { socket, queue } = websocketHarness();
  const messages = [];
  socket.addEventListener("message", (event) => messages.push(event.data));
  const payload = new Uint8Array(300).fill(7);
  queue.push(encodeWebSocketFrame(0x2, payload, { mask: false }));
  await nextTask();
  assert.equal(messages.length, 1);
  assert.equal(messages[0].byteLength, 300);
  assert.equal(new Uint8Array(messages[0])[0], 7);
});

test("WebSocket sends ArrayBuffer and typed-array payloads as binary", () => {
  const { socket, writes } = websocketHarness();
  socket.send(new Uint8Array([1, 2, 3]).buffer);
  const first = decodeWebSocketFrame(writes.at(-1));
  assert.equal(first.opcode, 0x2);
  assert.deepEqual([...first.payload], [1, 2, 3]);
  socket.send(new Uint8Array([4, 5]));
  const second = decodeWebSocketFrame(writes.at(-1));
  assert.equal(second.opcode, 0x2);
  assert.deepEqual([...second.payload], [4, 5]);
});

test("WebSocket rejects invalid close codes and oversized frames", async () => {
  const { socket, queue } = websocketHarness();
  assert.throws(() => socket.close(999), /close code/i);
  assert.throws(() => socket.close(1000, "x".repeat(124)), /123 bytes/i);
  const errors = [];
  socket.addEventListener("error", () => errors.push("error"), { once: true });
  const length = new Uint8Array(8);
  new DataView(length.buffer).setBigUint64(0, BigInt(17 * 1024 * 1024));
  queue.push(new Uint8Array([0x82, 127, ...length]));
  await nextTask();
  assert.deepEqual(errors, ["error"]);
});

test("WebSocket answers ping and reports peer close code", async () => {
  const { socket, queue, writes } = websocketHarness();
  const closed = new Promise((resolve) => socket.addEventListener("close", resolve, { once: true }));
  queue.push(encodeWebSocketFrame(0x9, "ping", { mask: false }));
  await nextTask();
  const pong = decodeWebSocketFrame(writes.at(-1));
  assert.equal(pong.opcode, 0xa);
  assert.equal(decoder.decode(pong.payload), "ping");

  const payload = new Uint8Array([0x03, 0xe9, ...encoder.encode("bye")]);
  queue.push(encodeWebSocketFrame(0x8, payload, { mask: false }));
  const event = await closed;
  assert.equal(event.code, 1001);
  assert.equal(event.reason, "bye");
  assert.equal(event.wasClean, true);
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

test("app WebSocket keeps hub cookies while using the app Host", async () => {
  let request = "";
  const ipn = {
    dialTLS(host, port, callbacks) {
      return Promise.resolve({
        write(bytes) {
          request += decoder.decode(bytes);
          if (request.includes("\r\n\r\n") && !request.includes("101 Switching")) {
            const key = /Sec-WebSocket-Key: (.+)/i.exec(request)?.[1]?.trim();
            const accept = createHash("sha1")
              .update(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`)
              .digest("base64");
            callbacks.onData(
              encoder.encode(
                `HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`,
              ),
            );
          }
          return true;
        },
        close() { callbacks.onClose(""); },
      });
    },
  };
  const transport = new TailnetTransport({ ipn, poolIdleMs: 0 });
  transport.cookies.set("https://hub.test", new Map([["sid", "abc"]]));
  const socket = await transport.connectWebSocket(
    "wss://hub.test/app/ws",
    [],
    {},
    { hostHeader: "opencode.orqella.localhost" },
  );
  socket.close();
  assert.match(request, /Host: opencode\.orqella\.localhost/);
  assert.match(request, /Cookie: sid=abc/);
  assert.match(request, /Origin: https:\/\/opencode\.orqella\.localhost/);
});
