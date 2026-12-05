(() => {
  "use strict";
  const NativeWebSocket = window.WebSocket;
  let nextId = 1;
  const sockets = new Map();

  function post(message) {
    window.parent.postMessage(message, location.origin);
  }

  window.addEventListener("message", (event) => {
    if (event.origin !== location.origin) return;
    const data = event.data;
    if (!data || data.type !== "orqella.ws.event") return;
    const socket = sockets.get(data.id);
    if (!socket) return;
    socket._receive(data);
  });

  class TailnetWebSocket {
    static CONNECTING = 0;
    static OPEN = 1;
    static CLOSING = 2;
    static CLOSED = 3;

    constructor(url, protocols = []) {
      this.id = nextId++;
      this.url = new URL(url, location.href).toString();
      this.readyState = TailnetWebSocket.CONNECTING;
      this.binaryType = "arraybuffer";
      this.protocol = "";
      this.extensions = "";
      this.bufferedAmount = 0;
      this.onopen = null;
      this.onmessage = null;
      this.onerror = null;
      this.onclose = null;
      this._listeners = new Map();
      sockets.set(this.id, this);
      post({
        type: "orqella.ws.open",
        id: this.id,
        url: new URL(url, location.href).pathname + new URL(url, location.href).search,
        protocols: Array.isArray(protocols) ? protocols : [protocols],
      });
    }

    addEventListener(type, listener) {
      if (!this._listeners.has(type)) this._listeners.set(type, new Set());
      this._listeners.get(type).add(listener);
    }

    removeEventListener(type, listener) {
      this._listeners.get(type)?.delete(listener);
    }

    _dispatch(type, event) {
      const handler = this[`on${type}`];
      if (typeof handler === "function") handler.call(this, event);
      for (const listener of this._listeners.get(type) || []) {
        listener.call(this, event);
      }
    }

    _receive(message) {
      if (message.event === "open") {
        this.readyState = TailnetWebSocket.OPEN;
        this.protocol = message.protocol || "";
        this._dispatch("open", new Event("open"));
      } else if (message.event === "message") {
        this._dispatch("message", new MessageEvent("message", { data: message.data }));
      } else if (message.event === "error") {
        this._dispatch("error", new Event("error"));
      } else if (message.event === "close") {
        this.readyState = TailnetWebSocket.CLOSED;
        sockets.delete(this.id);
        this._dispatch(
          "close",
          new CloseEvent("close", {
            code: message.code || 1006,
            reason: message.reason || "",
            wasClean: Boolean(message.clean),
          }),
        );
      }
    }

    send(data) {
      if (this.readyState !== TailnetWebSocket.OPEN) {
        throw new DOMException("WebSocket is not open", "InvalidStateError");
      }
      post({ type: "orqella.ws.send", id: this.id, data });
    }

    close(code = 1000, reason = "") {
      if (this.readyState >= TailnetWebSocket.CLOSING) return;
      this.readyState = TailnetWebSocket.CLOSING;
      post({ type: "orqella.ws.close", id: this.id, code, reason });
    }
  }

  window.WebSocket = TailnetWebSocket;
  window.__ORQELLA_NATIVE_WEBSOCKET = NativeWebSocket;
})();
