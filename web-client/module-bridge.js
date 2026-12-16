/* Module-origin bridge. Runs inside the module document and talks only to the
   Orqella shell broker. It owns module asset/HTTP relay and WebSockets. */
(() => {
  "use strict";

  if (window.__orqellaModuleBridge) return;
  window.__orqellaModuleBridge = true;

  const match = /^\/m\/([^/]+)/.exec(location.pathname);
  let moduleId = String(window.__ORQELLA_MODULE_ID || "");
  if (!moduleId) {
    try { moduleId = match ? decodeURIComponent(match[1]) : ""; } catch (_) { moduleId = match ? match[1] : ""; }
  }
  const nonceMatch = location.hash.match(/[#&]__orqella_frame=([^&]+)/);
  const nonce = nonceMatch ? decodeURIComponent(nonceMatch[1]) : "";

  const nestedPage = window.__ORQELLA_MODULE_NESTED === true;
  if (!moduleId || (!nonce && !nestedPage)) return;

  const surface = ["page", "overview", "settings"].includes(window.__ORQELLA_MODULE_SURFACE)
    ? window.__ORQELLA_MODULE_SURFACE
    : location.pathname.endsWith("/overview")
      ? "overview"
      : location.pathname.endsWith("/settings") ? "settings" : "page";

  const NativeWebSocket = window.WebSocket;
  const sockets = new Map();
  const nestedSockets = new Map();
  const pending = new Map();
  let nextId = 1;
  let port = null;
  let disconnected = false;

  // Modules can use the peer-relative SDK prefix or the explicit machine
  // path from context.module.remote_node. The parent independently enforces
  // the exact machine, module and /ws route, including for nested documents.
  function brokerSocket(url) {
    if (!url || !["ws:", "wss:"].includes(url.protocol)) return false;
    const path = url.pathname.replace(/^\/n\/[^/]+(?=\/m\/)/, "");
    const prefix = `/m/${encodeURIComponent(moduleId)}/ws`;
    return path === prefix || path.startsWith(`${prefix}/`);
  }

  function base64(bytes) {
    let text = "";
    for (let i = 0; i < bytes.length; i += 0x8000) {
      text += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
    }
    return btoa(text);
  }

  function bytes(value) {
    const text = atob(value || "");
    const out = new Uint8Array(text.length);
    for (let i = 0; i < text.length; i += 1) out[i] = text.charCodeAt(i);
    return out;
  }

  // Blob conversion is asynchronous. Snapshot mutable views and queue later
  // sends (including text and close) behind it, just like a native socket.
  function queueSend(socket, data, send) {
    if (socket.readyState !== 1) throw new DOMException("WebSocket is not open", "InvalidStateError");
    const text = typeof data === "string";
    const blob = data instanceof Blob;
    if (!text && !blob && !(data instanceof ArrayBuffer) && !ArrayBuffer.isView(data)) {
      throw new TypeError("Unsupported WebSocket payload");
    }
    const size = text ? new TextEncoder().encode(data).length : blob ? data.size : data.byteLength;
    if (size + socket.bufferedAmount > 32 * 1024 * 1024) {
      socket.close(4009, "Send limit reached");
      return;
    }
    const payload = text || blob ? data : data instanceof ArrayBuffer ? new Uint8Array(data).slice()
      : new Uint8Array(data.buffer, data.byteOffset, data.byteLength).slice();
    socket.bufferedAmount += size;
    socket._writes = socket._writes.then(async () => {
      if (socket.readyState === 3) return;
      const value = blob ? new Uint8Array(await payload.arrayBuffer()) : payload;
      if (socket.readyState !== 3) send(text ? "text" : "binary", value);
    }).catch(() => { socket.close(4007, "Invalid socket message"); })
      .finally(() => { socket.bufferedAmount -= size; });
  }

  if (window.__ORQELLA_MODULE_NESTED === true) {
    installNestedBridge();
    return;
  }

  function installNestedBridge() {
    const parentWindow = window.parent;
    let broker;
    try { broker = parentWindow?.__orqellaModuleBroker; } catch (_) { broker = null; }
    if (!broker) return;

    function emit(socket, type, event) {
      if (typeof socket[`on${type}`] === "function") socket[`on${type}`](event);
      try { socket.dispatchEvent(event); } catch (_) {}
    }

    class NestedWebSocket extends EventTarget {
      bufferedAmount = 0;
      _writes = Promise.resolve();
      static CONNECTING = 0;
      static OPEN = 1;
      static CLOSING = 2;
      static CLOSED = 3;

      constructor(url, protocols) {
        super();
        this.url = String(url);
        this.protocol = "";
        this.extensions = "";
        this.binaryType = "blob";
        this.readyState = NestedWebSocket.CONNECTING;
        this.onopen = null;
        this.onmessage = null;
        this.onerror = null;
        this.onclose = null;
        let parsed;
        try { parsed = new URL(this.url, location.href); } catch (_) { parsed = null; }
        if (!brokerSocket(parsed)) {
          this._native = new NativeWebSocket(url, protocols);
          this._native.binaryType = this.binaryType;
          this._native.onopen = (event) => emit(this, "open", event);
          this._native.onmessage = (event) => emit(this, "message", event);
          this._native.onerror = (event) => emit(this, "error", event);
          this._native.onclose = (event) => emit(this, "close", event);
          return;
        }
        const list = protocols == null ? [] : Array.isArray(protocols) ? protocols : [protocols];
        this._id = broker.open(`${parsed.pathname}${parsed.search}`, list, {
          open: protocol => {
            if (this.readyState !== NestedWebSocket.CONNECTING) return;
            this.protocol = protocol || "";
            this.readyState = NestedWebSocket.OPEN;
            emit(this, "open", new Event("open"));
          },
          message: (kind, data) => {
            let payload;
            if (kind === "text") payload = data;
            else payload = this.binaryType === "arraybuffer" ? data.buffer : new Blob([data]);
            emit(this, "message", messageEvent(payload));
          },
          error: () => emit(this, "error", new Event("error")),
          close: (code, reason, clean) => {
            this.readyState = NestedWebSocket.CLOSED;
            emit(this, "close", closeEvent(code || 1000, reason || "", clean !== false));
          },
        });
      }

      send(data) {
        if (this._native) return this._native.send(data);
        queueSend(this, data, (kind, value) => broker.send(this._id, kind, value));
      }

      close(code = 1000, reason = "") {
        if (this._native) return this._native.close(code, reason);
        if (this.readyState >= NestedWebSocket.CLOSING) return;
        this.readyState = NestedWebSocket.CLOSING;
        this._writes.then(() => broker.close(this._id, code, reason));
      }
    }
    try { window.WebSocket = NestedWebSocket; } catch (_) {}
  }

  function request(type, payload, reply) {
    if (disconnected) return Promise.reject(new Error("Module disconnected."));
    if (pending.size >= 32) return Promise.reject(new Error("Module broker busy"));
    const id = String(nextId++);
    return new Promise((resolve, reject) => {
      function cancel() {
        if (!pending.delete(id)) return;
        clearTimeout(timer);
        notify("request.cancel", { id });
        reject(new Error("Module broker request interrupted"));
      }
      const timer = setTimeout(cancel, 30000);
      if (reply) reply.onmessage = cancel;
      pending.set(id, {
        resolve(value) {
          clearTimeout(timer);
          resolve(value);
        },
        reject(error) {
          clearTimeout(timer);
          reject(error);
        },
      });
      try { port.postMessage({ ...payload, type, id }); } catch (error) {
        clearTimeout(timer);
        pending.delete(id);
        reject(error);
      }
    });
  }

  function notify(type, payload) {
    if (disconnected) return;
    try { port.postMessage({ type, ...payload }); } catch (_) {}
  }

  function emit(socket, type, event) {
    try { socket[`on${type}`]?.(event); } catch { console.error("Module socket callback failed"); }
    try { socket.dispatchEvent(event); } catch (_) {}
  }

  function messageEvent(data) {
    try { return new MessageEvent("message", { data, origin: location.origin }); } catch (_) {
      const event = new Event("message");
      Object.defineProperty(event, "data", { value: data });
      return event;
    }
  }

  function closeEvent(code, reason, clean) {
    try { return new CloseEvent("close", { code, reason, wasClean: clean }); } catch (_) {
      const event = new Event("close");
      Object.defineProperties(event, {
        code: { value: code },
        reason: { value: reason },
        wasClean: { value: clean },
      });
      return event;
    }
  }

  class BrokerWebSocket extends EventTarget {
    bufferedAmount = 0;
    _writes = Promise.resolve();
    static CONNECTING = 0;
    static OPEN = 1;
    static CLOSING = 2;
    static CLOSED = 3;

    constructor(url, protocols) {
      super();
      if (disconnected) throw new DOMException("Module disconnected.", "InvalidStateError");
      this.url = String(url);
      this.protocol = "";
      this.extensions = "";
      this.binaryType = "blob";
      this.readyState = BrokerWebSocket.CONNECTING;
      this.onopen = null;
      this.onmessage = null;
      this.onerror = null;
      this.onclose = null;
      let parsed;
      try { parsed = new URL(this.url, location.href); } catch (_) { parsed = null; }
      if (!brokerSocket(parsed)) {
        // There is no direct socket path from a module origin. Keep the native
        // constructor for compatibility; CSP and the shell broker reject it.
        this._native = new NativeWebSocket(url, protocols);
        this._native.binaryType = this.binaryType;
        this._native.onopen = (event) => emit(this, "open", event);
        this._native.onmessage = (event) => emit(this, "message", event);
        this._native.onerror = (event) => emit(this, "error", event);
        this._native.onclose = (event) => emit(this, "close", event);
        return;
      }
      this._id = `ws-${nextId++}`;
      sockets.set(this._id, this);
      const list = protocols == null ? [] : Array.isArray(protocols) ? protocols : [protocols];
      notify("ws.open", {
        id: this._id,
        path: `${parsed.pathname}${parsed.search}`,
        protocols: list,
      });
    }

    send(data) {
      if (this._native) return this._native.send(data);
      queueSend(this, data, (kind, value) => notify("ws.send", {
        id: this._id, kind, data: kind === "binary" ? base64(value) : value,
      }));
    }

    close(code = 1000, reason = "") {
      if (this._native) return this._native.close(code, reason);
      if (this.readyState >= BrokerWebSocket.CLOSING) return;
      this.readyState = BrokerWebSocket.CLOSING;
      this._writes.then(() => notify("ws.close", { id: this._id, code, reason }));
    }
  }

  function applySocketEvent(message) {
    const socket = sockets.get(message.id);
    if (!socket) return;
    if (message.event === "open") {
      if (socket.readyState !== BrokerWebSocket.CONNECTING) return;
      socket.protocol = message.protocol || "";
      socket.readyState = BrokerWebSocket.OPEN;
      emit(socket, "open", new Event("open"));
      return;
    }
    if (message.event === "message") {
      let data;
      if (message.kind === "text") data = message.data;
      else {
        const view = bytes(message.data);
        data = socket.binaryType === "arraybuffer" ? view.buffer : new Blob([view]);
      }
      emit(socket, "message", messageEvent(data));
      return;
    }
    if (message.event === "error") {
      emit(socket, "error", new Event("error"));
      return;
    }
    if (message.event === "close") {
      socket.readyState = BrokerWebSocket.CLOSED;
      sockets.delete(message.id);
      emit(socket, "close", closeEvent(message.code || 1000, message.reason || "", message.clean !== false));
    }
  }

  function dispatch(event) {
    const message = event.data;
    if (disconnected || !message || typeof message !== "object") return;
    if (message.type === "http.response" || message.type === "bundle.response") {
      const waiter = pending.get(message.id);
      if (!waiter) return;
      pending.delete(message.id);
      waiter.resolve(message);
      return;
    }
    if (message.type === "ws.event") {
      const nested = nestedSockets.get(message.id);
      if (nested) {
        if (message.event === "open") nested.open?.(message.protocol);
        else if (message.event === "message") {
          nested.message?.(message.kind, message.kind === "binary" ? bytes(message.data) : message.data);
        } else if (message.event === "error") nested.error?.();
        else if (message.event === "close") {
          nestedSockets.delete(message.id);
          nested.close?.(message.code, message.reason, message.clean);
        }
        return;
      }
      applySocketEvent(message);
      return;
    }
    if (message.type === "orqella:module-broker-error") {
      disconnected = true;
      port.close();
      for (const waiter of pending.values()) waiter.reject(new Error("Module disconnected."));
      pending.clear();
      for (const id of sockets.keys()) {
        applySocketEvent({ id, event: "close", code: 1006, clean: false });
      }
      for (const nested of nestedSockets.values()) {
        try { nested.close?.(1006, "", false); } catch { console.error("Nested socket callback failed"); }
      }
      nestedSockets.clear();
    }
  }

  const channel = new MessageChannel();
  port = channel.port1;
  port.onmessage = dispatch;
  port.start?.();
  parent.postMessage(
    { type: "orqella:module-broker", module: moduleId, nonce },
    "*",
    [channel.port2],
  );

  window.__orqellaModuleBroker = {
    async theme() {
      const result = await request("http.request", { method: "GET", path: "/assets/themes/current.css" });
      if (result.status !== 200 || !result.body?.byteLength) throw new Error("Theme unavailable");
      return new TextDecoder().decode(result.body);
    },
    open(path, protocols, handlers) {
      if (disconnected) throw new DOMException("Module disconnected.", "InvalidStateError");
      const id = `nested-${nextId++}`;
      nestedSockets.set(id, handlers || {});
      notify("ws.open", {
        id,
        path: String(path || ""),
        protocols: Array.isArray(protocols) ? protocols : [],
      });
      return id;
    },
    send(id, kind, data) {
      if (kind === "binary") {
        notify("ws.send", { id, kind, data: base64(new Uint8Array(data)) });
      } else {
        notify("ws.send", { id, kind: "text", data: String(data ?? "") });
      }
    },
    close(id, code, reason) {
      notify("ws.close", { id, code: code || 1000, reason: reason || "" });
    },
    bundle(path) {
      return request("bundle.request", { path: String(path || "") })
        .then((message) => {
          if (message?.error) throw new Error(message.error);
          if (!message?.html) throw new Error("nested module document is empty");
          return message.html;
        });
    },
  };

  const announce = (worker) => {
    if (!worker) return false;
    worker.postMessage({
      type: "orqella-module-register",
      module: moduleId,
      node: window.__ORQELLA_MODULE_NODE || "",
      nonce,
      surface,
      path: "",
    });
    return true;
  };
  if (!announce(navigator.serviceWorker?.controller)) {
    navigator.serviceWorker?.ready
      .then((registration) => {
        announce(navigator.serviceWorker.controller || registration.active);
      })
      .catch(() => {});
  }
  navigator.serviceWorker?.addEventListener("controllerchange", () => {
    announce(navigator.serviceWorker.controller);
  });

  window.addEventListener("pagehide", event => {
    if (event.persisted) return;
    navigator.serviceWorker?.controller?.postMessage({ type: "orqella-module-retire", nonce });
  });
  window.addEventListener("pageshow", event => {
    if (event.persisted) announce(navigator.serviceWorker?.controller);
  });

  navigator.serviceWorker?.addEventListener("message", (event) => {
    if (!event.source || event.source !== navigator.serviceWorker.controller) return;
    const message = event.data;
    if (!message) return;
    if (message.type === "orqella-module-bridge-ping") {
      announce(navigator.serviceWorker.controller);
      return;
    }
    if (message.type !== "orqella-module-fetch" || message.nonce !== nonce) return;
    const reply = event.ports?.[0];
    if (!reply) return;
    request("http.request", message.request || {}, reply)
      .then((result) => reply.postMessage(result))
      .catch(() => reply.postMessage({ error: "Module request failed" }))
      .finally(() => reply.close());
  });

  // Make the broker shim the module's WebSocket implementation. The SDK
  // skips its same-origin token wrapper when __ORQELLA_MODULE_ORIGIN is set.
  try {
    window.WebSocket = BrokerWebSocket;
  } catch (_) {}
})();
