// Browser-side HTTP/1.1 and WebSocket transport over Tailscale's netstack.
//
// The stock @tailscale/connect package only exposes GET/text fetch. The
// patched WASM bridge used by this spike adds:
//
//   ipn.dialTLS(host, port, { onData, onClose }) -> session
//
// This module turns that raw TLS stream into the browser primitives Orqella
// needs. It is deliberately browser-compatible and free of Node-only APIs.

const encoder = new TextEncoder();
const decoder = new TextDecoder();
const CRLFCRLF = new Uint8Array([13, 10, 13, 10]);
const MAX_WEBSOCKET_FRAME = 16 * 1024 * 1024;

export class ByteQueue {
  constructor() {
    this.chunks = [];
    this.length = 0;
    this.closed = false;
    this.error = null;
    this.waiters = [];
  }

  push(chunk) {
    if (this.closed) return;
    const bytes = chunk instanceof Uint8Array ? chunk : new Uint8Array(chunk);
    if (!bytes.length) return;
    this.chunks.push(bytes);
    this.length += bytes.length;
    this.wake();
  }

  close(error = null) {
    if (this.closed) return;
    this.closed = true;
    this.error = error || null;
    this.wake();
  }

  wake() {
    const waiters = this.waiters.splice(0);
    for (const resolve of waiters) resolve();
  }

  async waitForChange() {
    // Always wait for the next push/close. The caller has already checked the
    // condition it needs. Returning early when some unread bytes exist makes
    // readUntil spin in a tight loop while a response header is split across
    // tailnet packets.
    await new Promise((resolve) => this.waiters.push(resolve));
  }

  peek(max = this.length) {
    const size = Math.min(max, this.length);
    const out = new Uint8Array(size);
    let offset = 0;
    for (const chunk of this.chunks) {
      if (offset >= size) break;
      const take = Math.min(chunk.length, size - offset);
      out.set(chunk.subarray(0, take), offset);
      offset += take;
    }
    return out;
  }

  take(count) {
    const size = Math.min(count, this.length);
    const out = new Uint8Array(size);
    let offset = 0;
    while (offset < size) {
      const chunk = this.chunks[0];
      const take = Math.min(chunk.length, size - offset);
      out.set(chunk.subarray(0, take), offset);
      offset += take;
      if (take === chunk.length) this.chunks.shift();
      else this.chunks[0] = chunk.subarray(take);
    }
    this.length -= size;
    return out;
  }

  async readSome(max = 32 * 1024) {
    while (!this.length && !this.closed) await this.waitForChange();
    if (!this.length) {
      if (this.error) throw this.error instanceof Error ? this.error : new Error(String(this.error));
      return null;
    }
    return this.take(Math.min(max, this.length));
  }

  async readExactly(count) {
    while (this.length < count && !this.closed) await this.waitForChange();
    if (this.length < count) {
      throw new Error(
        this.error
          ? `connection closed: ${this.error}`
          : "connection closed before the response was complete",
      );
    }
    return this.take(count);
  }

  async readUntil(delimiter, limit = 256 * 1024) {
    const needle = delimiter instanceof Uint8Array ? delimiter : encoder.encode(delimiter);
    while (true) {
      const data = this.peek(Math.min(this.length, limit));
      const index = indexOfBytes(data, needle);
      if (index >= 0) return this.take(index + needle.length);
      if (this.length >= limit) throw new Error("response header is too large");
      if (this.closed) {
        if (this.length) return this.take(this.length);
        throw new Error(this.error ? `connection closed: ${this.error}` : "connection closed");
      }
      await this.waitForChange();
    }
  }

  async readAll() {
    while (!this.closed) await this.waitForChange();
    if (this.error) throw new Error(this.error);
    return this.take(this.length);
  }
}

function indexOfBytes(haystack, needle) {
  outer: for (let i = 0; i + needle.length <= haystack.length; i++) {
    for (let j = 0; j < needle.length; j++) {
      if (haystack[i + j] !== needle[j]) continue outer;
    }
    return i;
  }
  return -1;
}

function concatBytes(parts) {
  const length = parts.reduce((sum, part) => sum + part.length, 0);
  const out = new Uint8Array(length);
  let offset = 0;
  for (const part of parts) {
    out.set(part, offset);
    offset += part.length;
  }
  return out;
}

function base64(bytes) {
  let text = "";
  for (const byte of bytes) text += String.fromCharCode(byte);
  return btoa(text);
}

function randomKey() {
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  return base64(bytes);
}

export function decodeChunked(body) {
  const parts = [];
  let offset = 0;
  let terminated = false;
  while (offset < body.length) {
    const end = indexOfBytes(body.subarray(offset), encoder.encode("\r\n"));
    if (end < 0) throw new Error("malformed chunked body: missing size line");
    const line = decoder.decode(body.subarray(offset, offset + end)).trim();
    const sizeText = line.split(";", 1)[0].trim();
    const size = Number.parseInt(sizeText, 16);
    if (!Number.isFinite(size) || size < 0) {
      throw new Error(`malformed chunk size: ${sizeText}`);
    }
    offset += end + 2;
    if (size === 0) {
      terminated = true;
      // Consume optional trailers and the final CRLF if present.
      const trailerEnd = indexOfBytes(body.subarray(offset), CRLFCRLF);
      if (trailerEnd >= 0) offset += trailerEnd + 4;
      else if (body.length >= offset + 2) offset += 2;
      break;
    }
    if (offset + size > body.length) {
      throw new Error("malformed chunked body: truncated chunk");
    }
    parts.push(body.subarray(offset, offset + size));
    offset += size;
    if (body.length < offset + 2) throw new Error("malformed chunked body: missing CRLF");
    offset += 2;
  }
  if (!terminated) throw new Error("malformed chunked body: missing zero chunk");
  return concatBytes(parts);
}

export function parseResponseHead(headBytes) {
  const text = decoder.decode(headBytes).replace(/\r\n\r\n$/, "");
  const lines = text.split("\r\n");
  const match = /^HTTP\/1\.[01]\s+(\d{3})(?:\s+(.*))?$/.exec(lines.shift() || "");
  if (!match) throw new Error("invalid HTTP response status line");
  const headers = new Map();
  const setCookie = [];
  for (const line of lines) {
    const index = line.indexOf(":");
    if (index <= 0) continue;
    const name = line.slice(0, index).trim().toLowerCase();
    const value = line.slice(index + 1).trim();
    if (name === "set-cookie") setCookie.push(value);
    const previous = headers.get(name);
    headers.set(name, previous ? `${previous}, ${value}` : value);
  }
  return {
    status: Number(match[1]),
    statusText: match[2] || "",
    headers,
    setCookie,
  };
}

function cookieHeaderFor(cookies, origin) {
  const values = cookies.get(origin);
  if (!values || !values.size) return "";
  return [...values.entries()].map(([name, value]) => `${name}=${value}`).join("; ");
}

function rememberCookies(cookies, origin, setCookie) {
  if (!setCookie.length) return;
  const jar = cookies.get(origin) || new Map();
  for (const line of setCookie) {
    const [pair, ...attributes] = line.split(";");
    const index = pair.indexOf("=");
    if (index <= 0) continue;
    const name = pair.slice(0, index).trim();
    const value = pair.slice(index + 1).trim();
    let expired = false;
    for (const attribute of attributes) {
      const lower = attribute.trim().toLowerCase();
      if (lower === "max-age=0") expired = true;
    }
    if (expired) jar.delete(name);
    else jar.set(name, value);
  }
  cookies.set(origin, jar);
}

function abortError() {
  return new DOMException("request aborted", "AbortError");
}

async function* emptyBody() {}

async function collect(iterable) {
  const parts = [];
  for await (const part of iterable) parts.push(part);
  return concatBytes(parts);
}

async function* readRaw(queue, length = null) {
  let remaining = length;
  while (remaining === null || remaining > 0) {
    const chunk = await queue.readSome(remaining === null ? 32 * 1024 : remaining);
    if (!chunk) {
      if (remaining !== null && remaining > 0) {
        throw new Error("connection closed before the response was complete");
      }
      return;
    }
    remaining = remaining === null ? null : remaining - chunk.length;
    yield chunk;
  }
}

async function* readChunked(queue) {
  while (true) {
    const lineBytes = await queue.readUntil("\r\n");
    const line = decoder.decode(lineBytes).replace(/\r\n$/, "").trim();
    const size = Number.parseInt(line.split(";", 1)[0], 16);
    if (!Number.isFinite(size) || size < 0) throw new Error("invalid chunked stream size");
    if (size === 0) {
      // Consume the optional trailer section until the final blank line. A
      // single readUntil would leave trailer bytes in the queue and corrupt
      // the next keep-alive response. A malformed trailer fails the request
      // rather than releasing a poisoned connection.
      while (true) {
        const trailer = decoder.decode(await queue.readUntil("\r\n")).replace(/\r\n$/, "");
        if (!trailer.length) break;
      }
      return;
    }
    yield await queue.readExactly(size);
    await queue.readExactly(2);
  }
}

async function* bodyChunks(stream) {
  if (stream && typeof stream[Symbol.asyncIterator] === "function") {
    for await (const chunk of stream) yield chunk;
    return;
  }
  if (stream && typeof stream.getReader === "function") {
    const reader = stream.getReader();
    try {
      while (true) {
        const { done, value } = await reader.read();
        if (done) return;
        yield value;
      }
    } finally {
      reader.releaseLock?.();
    }
  }
  throw new Error("bodyStream must be an AsyncIterable or ReadableStream");
}

async function writeChunkedUpload(connection, stream) {
  for await (const chunk of bodyChunks(stream)) {
    const bytes = chunk instanceof Uint8Array ? chunk : encoder.encode(String(chunk));
    if (!bytes.length) continue;
    connection.write(encoder.encode(`${bytes.length.toString(16)}\r\n`));
    connection.write(bytes);
    connection.write(encoder.encode("\r\n"));
  }
  connection.write(encoder.encode("0\r\n\r\n"));
}

export class TailnetTransport {
  constructor({ ipn, dialTLS, dialTCP, timeoutMs = 30_000, poolIdleMs = 30_000, allowHttp = false }) {
    if (!ipn && !dialTLS && !dialTCP) throw new Error("TailnetTransport needs an IPN or dial functions");
    this.ipn = ipn;
    this.dialTLS = dialTLS || (ipn?.dialTLS ? (host, port, callbacks) => ipn.dialTLS(host, port, callbacks) : null);
    this.dialTCP = dialTCP || (ipn?.dialTCP ? (host, port, callbacks) => ipn.dialTCP(host, port, callbacks) : null);
    this.allowHttp = allowHttp;
    this.timeoutMs = timeoutMs;
    this.cookies = new Map();
    this.pool = new Map();
    this.poolIdleMs = poolIdleMs;
  }

  async connect(url, options = {}) {
    if (options.signal?.aborted) throw abortError();
    const parsed = new URL(url);
    const secure = parsed.protocol === "https:";
    if (!secure && !(parsed.protocol === "http:" && this.allowHttp)) {
      throw new Error(
        this.allowHttp
          ? "the Tailnet transport requires http or https"
          : "the Tailnet transport requires https",
      );
    }
    const dial = secure ? this.dialTLS : this.dialTCP;
    if (!dial) throw new Error("the Tailnet transport has no dialer for this protocol");
    const key = `${parsed.origin}|${options.hostHeader || parsed.host}`;
    if (options.pool) {
      const idle = this.pool.get(key);
      while (idle?.length) {
        const cached = idle.pop();
        if (!cached.closed && !cached.queue.closed) {
          clearTimeout(cached.idleTimer);
          cached.reusable = false;
          return cached;
        }
        cached.close();
      }
    }
    const queue = new ByteQueue();
    const hostname = parsed.hostname.replace(/^\[|\]$/g, "");
    const session = await dial(hostname, parsed.port || (secure ? "443" : "80"), {
      onData(chunk) {
        queue.push(new Uint8Array(chunk));
      },
      onClose(error) {
        queue.close(error || null);
      },
    });
    if (options.signal?.aborted) {
      session.close();
      throw abortError();
    }
    const connection = {
      url: parsed,
      key,
      queue,
      reusable: false,
      closed: false,
      idleTimer: null,
      write(bytes) {
        if (connection.closed) throw new Error("connection is closed");
        if (!session.write(bytes)) throw new Error("Tailscale stream write failed");
      },
      close(error = null) {
        if (connection.closed) return;
        connection.closed = true;
        clearTimeout(connection.idleTimer);
        // Wake any pending body read. The peer may not send onClose for a
        // locally aborted stream, and an aborted SSE read must not hang.
        queue.close(error);
        session.close();
      },
    };
    return connection;
  }

  release(connection) {
    if (this.poolIdleMs <= 0 || connection.closed || connection.queue.closed) {
      connection.close();
      return;
    }
    connection.reusable = true;
    const idle = this.pool.get(connection.key) || [];
    idle.push(connection);
    this.pool.set(connection.key, idle);
    connection.idleTimer = setTimeout(() => {
      const entries = this.pool.get(connection.key);
      if (entries) {
        const index = entries.indexOf(connection);
        if (index >= 0) entries.splice(index, 1);
      }
      connection.close();
    }, this.poolIdleMs);
  }

  close() {
    for (const entries of this.pool.values()) {
      for (const connection of entries) connection.close();
    }
    this.pool.clear();
  }

  async request(url, init = {}) {
    let current = new URL(url);
    let request = { ...init };
    for (let redirects = 0; redirects <= 5; redirects++) {
      const response = await this.requestOnce(current, request);
      const location = response.headers.get("location");
      if (!location || ![301, 302, 303, 307, 308].includes(response.status)) {
        return response;
      }
      const next = new URL(location, current);
      if (next.origin !== current.origin) {
        // Do not forward credentials across origins.
        request = { ...request };
        const headers = new Headers(request.headers || {});
        headers.delete("authorization");
        headers.delete("cookie");
        request.headers = headers;
      }
      if (response.status === 303 || ((response.status === 301 || response.status === 302) && (request.method || "GET").toUpperCase() === "POST")) {
        const headers = new Headers(request.headers || {});
        headers.delete("content-length");
        headers.delete("content-type");
        headers.delete("transfer-encoding");
        request = { ...request, method: "GET", body: undefined, bodyStream: undefined, headers };
      } else if (request.bodyStream !== undefined && request.bodyStream !== null) {
        // A stream cannot be replayed after the first request consumed it.
        throw new Error("cannot replay a streaming request body across a redirect");
      }
      current = next;
    }
    throw new Error("too many redirects");
  }

  async requestOnce(url, init = {}) {
    const parsed = new URL(url);
    const origin = parsed.origin;
    if (init.signal?.aborted) throw new DOMException("request aborted", "AbortError");
    const connection = await this.connect(parsed, {
      pool: true,
      hostHeader: init.hostHeader,
      signal: init.signal,
    });
    const abort = () => connection.close(abortError());
    init.signal?.addEventListener("abort", abort, { once: true });
    const method = (init.method || "GET").toUpperCase();
    const headers = new Headers(init.headers || {});
    headers.set("Host", init.hostHeader || parsed.host);
    headers.set("Connection", "keep-alive");
    headers.set("Accept-Encoding", "identity");
    if (!headers.has("Cookie")) {
      const cookie = cookieHeaderFor(this.cookies, origin);
      if (cookie) headers.set("Cookie", cookie);
    }

    const streamBody = init.bodyStream !== undefined && init.bodyStream !== null;
    let body = new Uint8Array();
    if (streamBody) {
      headers.set("Transfer-Encoding", "chunked");
      headers.delete("Content-Length");
    } else if (init.body !== undefined && init.body !== null) {
      if (typeof init.body === "string") body = encoder.encode(init.body);
      else if (init.body instanceof Uint8Array) body = init.body;
      else if (init.body instanceof ArrayBuffer) body = new Uint8Array(init.body);
      else throw new Error("unsupported request body");
      headers.set("Content-Length", String(body.length));
    }

    const head = `${method} ${parsed.pathname}${parsed.search} HTTP/1.1\r\n${[
      ...headers.entries(),
    ]
      .map(([name, value]) => `${name}: ${value}`)
      .join("\r\n")}\r\n\r\n`;

    let timer = null;
    const timeout = new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error("Tailscale HTTP request timed out")), this.timeoutMs);
    });
    let response;
    try {
      connection.write(encoder.encode(head));
      if (streamBody) await writeChunkedUpload(connection, init.bodyStream);
      else connection.write(body);
      response = await Promise.race([this.readResponse(connection, method), timeout]);
      rememberCookies(this.cookies, origin, response.setCookie);
      return response;
    } finally {
      clearTimeout(timer);
      init.signal?.removeEventListener("abort", abort);
      if (response && !response.connectionClose && !init.signal?.aborted) {
        this.release(connection);
      } else {
        connection.close();
      }
    }
  }

  async stream(url, init = {}) {
    const parsed = new URL(url);
    if (init.signal?.aborted) throw new DOMException("request aborted", "AbortError");
    const connection = await this.connect(parsed, { signal: init.signal });
    const abort = () => connection.close(abortError());
    init.signal?.addEventListener("abort", abort, { once: true });
    const method = (init.method || "GET").toUpperCase();
    const headers = new Headers(init.headers || {});
    headers.set("Host", init.hostHeader || parsed.host);
    headers.set("Connection", "close");
    headers.set("Accept-Encoding", "identity");
    if (!headers.has("Cookie")) {
      const cookie = cookieHeaderFor(this.cookies, parsed.origin);
      if (cookie) headers.set("Cookie", cookie);
    }
    const head = `${method} ${parsed.pathname}${parsed.search} HTTP/1.1\r\n${[
      ...headers.entries(),
    ]
      .map(([name, value]) => `${name}: ${value}`)
      .join("\r\n")}\r\n\r\n`;
    connection.write(encoder.encode(head));
    let timer = null;
    const timeout = new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error("Tailscale stream response timed out")), this.timeoutMs);
    });
    let headBytes;
    try {
      headBytes = await Promise.race([connection.queue.readUntil(CRLFCRLF), timeout]);
    } catch (error) {
      connection.close();
      init.signal?.removeEventListener("abort", abort);
      throw error;
    } finally {
      clearTimeout(timer);
    }
    const parsedHead = parseResponseHead(headBytes);
    rememberCookies(this.cookies, parsed.origin, parsedHead.setCookie);
    const transfer = parsedHead.headers.get("transfer-encoding") || "";
    const hasLength = parsedHead.headers.has("content-length");
    const length = hasLength ? Number(parsedHead.headers.get("content-length") || "0") : 0;
    if (hasLength && (!Number.isFinite(length) || length < 0)) {
      throw new Error("invalid content-length");
    }
    let body;
    if (method === "HEAD" || parsedHead.status === 204 || parsedHead.status === 304) {
      body = emptyBody();
    } else if (transfer.toLowerCase().includes("chunked")) {
      body = readChunked(connection.queue);
    } else if (hasLength && Number.isFinite(length) && length >= 0) {
      body = length > 0 ? readRaw(connection.queue, length) : emptyBody();
    } else {
      body = readRaw(connection.queue);
    }
    return {
      ok: parsedHead.status >= 200 && parsedHead.status < 300,
      status: parsedHead.status,
      statusText: parsedHead.statusText,
      headers: parsedHead.headers,
      setCookie: parsedHead.setCookie,
      body,
      close: () => {
        init.signal?.removeEventListener("abort", abort);
        connection.close();
      },
    };
  }

  async readResponse(connection, method) {
    const headBytes = await connection.queue.readUntil(CRLFCRLF);
    const head = parseResponseHead(headBytes);
    let bytes = new Uint8Array();
    const transfer = head.headers.get("transfer-encoding") || "";
    const hasLength = head.headers.has("content-length");
    const length = hasLength ? Number(head.headers.get("content-length") || "0") : 0;
    if (hasLength && (!Number.isFinite(length) || length < 0)) {
      throw new Error("invalid content-length");
    }
    const noBody = method === "HEAD" || head.status === 204 || head.status === 304;
    const chunked = transfer.toLowerCase().includes("chunked");
    if (!noBody) {
      if (chunked) {
        bytes = await collect(readChunked(connection.queue));
      } else if (hasLength && Number.isFinite(length) && length >= 0) {
        bytes = length > 0 ? await connection.queue.readExactly(length) : new Uint8Array();
      } else {
        bytes = await connection.queue.readAll();
      }
    }
    const connectionHeader = (head.headers.get("connection") || "").toLowerCase();
    const connectionClose = connectionHeader.includes("close")
      || (!noBody && !chunked && !hasLength);
    return {
      ok: head.status >= 200 && head.status < 300,
      status: head.status,
      statusText: head.statusText,
      headers: head.headers,
      setCookie: head.setCookie,
      connectionClose,
      url: connection.url.toString(),
      body: bytes,
      text: async () => decoder.decode(bytes),
      json: async () => JSON.parse(decoder.decode(bytes)),
      arrayBuffer: async () => bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength),
    };
  }

  download(url, init = {}) {
    return this.stream(url, init);
  }

  upload(url, chunks, init = {}) {
    return this.request(url, { ...init, bodyStream: chunks });
  }

  async connectWebSocket(url, protocols = [], extraHeaders = {}, options = {}) {
    const parsed = new URL(url);
    const secure = parsed.protocol === "wss:";
    if (!secure && !(parsed.protocol === "ws:" && this.allowHttp)) {
      throw new Error(this.allowHttp ? "the Tailscale transport requires ws or wss" : "the Tailscale transport requires wss");
    }
    const connection = await this.connect(
      parsed.toString().replace(/^wss:/, "https:").replace(/^ws:/, "http:"),
      { signal: options.signal },
    );
    const abort = () => connection.close(abortError());
    options.signal?.addEventListener("abort", abort, { once: true });
    if (options.signal?.aborted) {
      connection.close(abortError());
      throw abortError();
    }
    const key = randomKey();
    const hostHeader = options.hostHeader || parsed.host;
    const origin = `${secure ? "https" : "http"}://${hostHeader}`;
    const headers = [
      `GET ${parsed.pathname}${parsed.search} HTTP/1.1`,
      `Host: ${hostHeader}`,
      "Upgrade: websocket",
      "Connection: Upgrade",
      `Sec-WebSocket-Key: ${key}`,
      "Sec-WebSocket-Version: 13",
      "Accept-Encoding: identity",
      `Origin: ${origin}`,
    ];
    const cookieOrigin = `${secure ? "https" : "http"}://${parsed.host}`;
    const cookie = cookieHeaderFor(this.cookies, cookieOrigin);
    if (cookie) headers.push(`Cookie: ${cookie}`);
    for (const [name, value] of Object.entries(extraHeaders)) {
      headers.push(`${name}: ${value}`);
    }
    if (protocols.length) headers.push(`Sec-WebSocket-Protocol: ${protocols.join(", ")}`);
    connection.write(encoder.encode(`${headers.join("\r\n")}\r\n\r\n`));
    let timer = null;
    const timeout = new Promise((_, reject) => {
      timer = setTimeout(
        () => reject(new Error("Tailscale WebSocket handshake timed out")),
        this.timeoutMs,
      );
    });
    let headBytes;
    try {
      headBytes = await Promise.race([connection.queue.readUntil(CRLFCRLF), timeout]);
    } catch (error) {
      options.signal?.removeEventListener("abort", abort);
      connection.close();
      throw error;
    } finally {
      clearTimeout(timer);
    }
    const head = parseResponseHead(headBytes);
    options.signal?.removeEventListener("abort", abort);
    if (head.status !== 101) {
      connection.close();
      throw new Error(`WebSocket upgrade failed: HTTP ${head.status} ${head.statusText}`);
    }
    if (head.headers.get("sec-websocket-accept") !== await acceptKey(key)) {
      connection.close();
      throw new Error("WebSocket upgrade returned an invalid accept key");
    }
    return new TailnetWebSocket(connection, head.headers.get("sec-websocket-protocol") || "");
  }
}

async function acceptKey(key) {
  const digest = await crypto.subtle.digest("SHA-1", encoder.encode(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`));
  return base64(new Uint8Array(digest));
}

export function encodeWebSocketFrame(opcode, payload, { fin = true, mask = true } = {}) {
  const data = payload instanceof Uint8Array ? payload : encoder.encode(payload);
  const header = [];
  header.push((fin ? 0x80 : 0) | opcode);
  const maskBit = mask ? 0x80 : 0;
  if (data.length < 126) {
    header.push(maskBit | data.length);
  } else if (data.length < 65536) {
    header.push(maskBit | 126, (data.length >> 8) & 0xff, data.length & 0xff);
  } else {
    header.push(maskBit | 127);
    const view = new DataView(new ArrayBuffer(8));
    view.setBigUint64(0, BigInt(data.length));
    header.push(...new Uint8Array(view.buffer));
  }
  const maskKey = new Uint8Array(4);
  if (mask) {
    crypto.getRandomValues(maskKey);
    header.push(...maskKey);
  }
  const out = new Uint8Array(header.length + data.length);
  out.set(header);
  for (let i = 0; i < data.length; i++) {
    out[header.length + i] = mask ? data[i] ^ maskKey[i % 4] : data[i];
  }
  return out;
}

export function decodeWebSocketFrame(bytes) {
  if (bytes.length < 2) throw new Error("truncated WebSocket frame");
  const first = bytes[0];
  const second = bytes[1];
  const fin = Boolean(first & 0x80);
  const opcode = first & 0x0f;
  const masked = Boolean(second & 0x80);
  let length = second & 0x7f;
  let offset = 2;
  if (length === 126) {
    if (bytes.length < 4) throw new Error("truncated WebSocket length");
    length = (bytes[2] << 8) | bytes[3];
    offset = 4;
  } else if (length === 127) {
    if (bytes.length < 10) throw new Error("truncated WebSocket length");
    const view = new DataView(bytes.buffer, bytes.byteOffset + 2, 8);
    const big = view.getBigUint64(0);
    if (big > BigInt(Number.MAX_SAFE_INTEGER)) throw new Error("WebSocket frame is too large");
    length = Number(big);
    offset = 10;
  }
  const maskKey = masked ? bytes.subarray(offset, offset + 4) : null;
  if (masked) offset += 4;
  if (bytes.length < offset + length) throw new Error("truncated WebSocket payload");
  const payload = bytes.slice(offset, offset + length);
  if (maskKey) for (let i = 0; i < payload.length; i++) payload[i] ^= maskKey[i % 4];
  return { fin, opcode, masked, payload };
}

export class TailnetWebSocket extends EventTarget {
  static CONNECTING = 0;
  static OPEN = 1;
  static CLOSING = 2;
  static CLOSED = 3;

  constructor(connection, protocol = "") {
    super();
    this.connection = connection;
    this.protocol = protocol;
    this.readyState = TailnetWebSocket.OPEN;
    this.onopen = null;
    this.onmessage = null;
    this.onerror = null;
    this.onclose = null;
    this.buffer = new Uint8Array();
    this.fragmentOpcode = 0;
    this.fragments = [];
    this.closeSent = false;
    this.closeCode = 1000;
    this.closeReason = "";
    void this.readLoop();
    // A caller attaches listeners after awaiting connectWebSocket(); deliver
    // open on the next task so it cannot miss the event.
    setTimeout(() => {
      if (this.readyState === TailnetWebSocket.OPEN) {
        this.dispatch("open", new Event("open"));
      }
    }, 0);
  }

  dispatch(type, event) {
    const handler = this[`on${type}`];
    if (typeof handler === "function") handler.call(this, event);
    this.dispatchEvent(event);
  }

  send(data) {
    if (this.readyState !== TailnetWebSocket.OPEN) throw new Error("WebSocket is not open");
    if (typeof data === "string") {
      this.connection.write(encodeWebSocketFrame(0x1, data));
      return;
    }
    if (data instanceof ArrayBuffer) {
      this.connection.write(encodeWebSocketFrame(0x2, new Uint8Array(data)));
      return;
    }
    if (ArrayBuffer.isView(data)) {
      this.connection.write(
        encodeWebSocketFrame(
          0x2,
          new Uint8Array(data.buffer, data.byteOffset, data.byteLength),
        ),
      );
      return;
    }
    throw new TypeError("WebSocket send needs a string, ArrayBuffer, or ArrayBufferView");
  }

  close(code = 1000, reason = "") {
    if (this.readyState >= TailnetWebSocket.CLOSING) return;
    const reasonBytes = encoder.encode(reason);
    if (!Number.isInteger(code) || code < 1000 || code > 4999) {
      throw new RangeError("invalid WebSocket close code");
    }
    if (reasonBytes.length > 123) {
      throw new RangeError("WebSocket close reason must be at most 123 bytes");
    }
    this.readyState = TailnetWebSocket.CLOSING;
    this.closeCode = code;
    this.closeReason = reason;
    const payload = new Uint8Array(2 + reasonBytes.length);
    payload[0] = (code >> 8) & 0xff;
    payload[1] = code & 0xff;
    payload.set(reasonBytes, 2);
    this.closeSent = true;
    try {
      this.connection.write(encodeWebSocketFrame(0x8, payload));
    } catch {}
    // Wait briefly for the peer's close frame; finish the close even if the
    // transport drops instead of completing the handshake.
    setTimeout(() => this.finishClose(code, reason, true), 1_000);
  }

  finishClose(code, reason, wasClean) {
    if (this.readyState === TailnetWebSocket.CLOSED) return;
    this.readyState = TailnetWebSocket.CLOSED;
    this.connection.close();
    this.dispatch(
      "close",
      new CloseEvent("close", { code: code || 1006, reason: reason || "", wasClean }),
    );
  }

  deliverMessage(opcode, payload) {
    const data = opcode === 0x1
      ? decoder.decode(payload)
      : payload.buffer.slice(payload.byteOffset, payload.byteOffset + payload.byteLength);
    this.dispatch("message", new MessageEvent("message", { data }));
  }

  async readLoop() {
    try {
      while (this.readyState < TailnetWebSocket.CLOSED) {
        const header = await this.connection.queue.readExactly(2);
        let length = header[1] & 0x7f;
        let extra = 0;
        if (length === 126) {
          const bytes = await this.connection.queue.readExactly(2);
          length = (bytes[0] << 8) | bytes[1];
          extra = 2;
        } else if (length === 127) {
          const bytes = await this.connection.queue.readExactly(8);
          const view = new DataView(bytes.buffer, bytes.byteOffset, 8);
          const big = view.getBigUint64(0);
          if (big > BigInt(Number.MAX_SAFE_INTEGER)) throw new Error("WebSocket frame is too large");
          length = Number(big);
          extra = 8;
        }
        if (length > MAX_WEBSOCKET_FRAME) throw new Error("WebSocket frame is too large");
        const payload = length ? await this.connection.queue.readExactly(length) : new Uint8Array();
        const frame = new Uint8Array(2 + extra + length);
        frame.set(header);
        if (extra === 2) {
          frame[2] = (length >> 8) & 0xff;
          frame[3] = length & 0xff;
        } else if (extra === 8) {
          new DataView(frame.buffer, 2, 8).setBigUint64(0, BigInt(length));
        }
        frame.set(payload, 2 + extra);
        const decoded = decodeWebSocketFrame(frame);
        if (decoded.opcode === 0x8) {
          const payload = decoded.payload;
          const code = payload.length >= 2 ? (payload[0] << 8) | payload[1] : 1005;
          const reason = payload.length > 2 ? decoder.decode(payload.subarray(2)) : "";
          if (!this.closeSent) {
            this.closeSent = true;
            try {
              this.connection.write(encodeWebSocketFrame(0x8, payload));
            } catch {}
          }
          this.finishClose(code, reason, true);
          return;
        }
        if (decoded.opcode === 0x9) {
          this.connection.write(encodeWebSocketFrame(0xa, decoded.payload));
          continue;
        }
        if (decoded.opcode === 0xa) continue;
        if (decoded.opcode === 0x1 || decoded.opcode === 0x2) {
          if (this.fragmentOpcode) throw new Error("new data frame during a fragmented message");
          if (decoded.fin) {
            this.deliverMessage(decoded.opcode, decoded.payload);
          } else {
            this.fragmentOpcode = decoded.opcode;
            this.fragments = [decoded.payload];
          }
          continue;
        }
        if (decoded.opcode === 0x0) {
          if (!this.fragmentOpcode) throw new Error("continuation without a fragmented message");
          this.fragments.push(decoded.payload);
          if (decoded.fin) {
            const opcode = this.fragmentOpcode;
            const payload = concatBytes(this.fragments);
            this.fragmentOpcode = 0;
            this.fragments = [];
            this.deliverMessage(opcode, payload);
          }
          continue;
        }
        throw new Error(`unsupported WebSocket opcode ${decoded.opcode}`);
      }
    } catch (error) {
      if (this.readyState === TailnetWebSocket.CLOSED) return;
      if (this.readyState === TailnetWebSocket.CLOSING) {
        this.finishClose(this.closeCode, this.closeReason, true);
        return;
      }
      this.readyState = TailnetWebSocket.CLOSED;
      this.dispatch("error", new Event("error"));
      this.dispatch("close", new CloseEvent("close", { code: 1006, reason: String(error), wasClean: false }));
    }
  }
}
