(() => {
  "use strict";
  let nextId = 1;
  const pending = new Map();
  const sockets = new Map();
  const top = window.top;
  let controllerOrigin = "";
  let markControllerReady;
  const controllerReady = new Promise((resolve) => {
    markControllerReady = resolve;
  });

  function post(message, transfer = []) {
    // The hello message is the only wildcard send. Everything that can carry
    // app data waits for the controller's exact origin.
    top.postMessage(message, controllerOrigin || "*", transfer);
  }

  function ask(message) {
    const id = nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new Error("app relay timed out"));
      }, 60_000);
      pending.set(id, (value) => {
        clearTimeout(timer);
        pending.delete(id);
        if (value?.error) reject(new Error(value.error));
        else resolve(value);
      });
      controllerReady.then(() => {
        post({ ...message, id, origin: location.origin });
      });
    });
  }

  post({ type: "orqella.app.hello" });

  window.addEventListener("message", (event) => {
    if (event.source !== top) return;
    const data = event.data;
    if (!data) return;
    if (data.type === "orqella.app.hello" && event.origin !== location.origin) {
      if (!controllerOrigin) {
        controllerOrigin = event.origin;
        markControllerReady(controllerOrigin);
      }
      return;
    }
    if (!controllerOrigin || event.origin !== controllerOrigin) return;
    if (data.type === "orqella.app.response") {
      pending.get(data.id)?.(data);
      return;
    }
    if (data.type === "orqella.app.ws.event") {
      sockets.get(data.id)?._receive(data);
    }
  });

  navigator.serviceWorker.addEventListener("message", (event) => {
    const data = event.data;
    if (data?.type === "orqella.app.stream") {
      const port = event.ports[0];
      if (!port) return;
      post(
        { type: "orqella.app.stream", origin: location.origin, request: data.request },
        [port],
      );
      return;
    }
    if (data?.type !== "orqella.app.request") return;
    const port = event.ports[0];
    if (!port) return;
    ask({
      type: "orqella.app.request",
      request: data.request,
    }).then(
      (result) => port.postMessage({ ok: true, ...result }),
      (error) => port.postMessage({ ok: false, error: String(error?.message || error) }),
    );
  });

  class AppWebSocket {
    static CONNECTING = 0;
    static OPEN = 1;
    static CLOSING = 2;
    static CLOSED = 3;

    constructor(url, protocols = []) {
      this.id = nextId++;
      this.url = new URL(url, location.href).toString();
      this.readyState = AppWebSocket.CONNECTING;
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
      const target = new URL(url, location.href);
      controllerReady.then(() => {
        post({
          type: "orqella.app.ws.open",
          id: this.id,
          origin: location.origin,
          url: `${target.pathname}${target.search}`,
          protocols: Array.isArray(protocols) ? protocols : [protocols],
        });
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
      for (const listener of this._listeners.get(type) || []) listener.call(this, event);
    }

    _receive(message) {
      if (message.event === "open") {
        this.readyState = AppWebSocket.OPEN;
        this.protocol = message.protocol || "";
        this._dispatch("open", new Event("open"));
      } else if (message.event === "message") {
        this._dispatch("message", new MessageEvent("message", { data: message.data }));
      } else if (message.event === "error") {
        this._dispatch("error", new Event("error"));
      } else if (message.event === "close") {
        this.readyState = AppWebSocket.CLOSED;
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
      if (this.readyState !== AppWebSocket.OPEN) {
        throw new DOMException("WebSocket is not open", "InvalidStateError");
      }
      post({ type: "orqella.app.ws.send", id: this.id, data });
    }

    close(code = 1000, reason = "") {
      if (this.readyState >= AppWebSocket.CLOSING) return;
      this.readyState = AppWebSocket.CLOSING;
      post({ type: "orqella.app.ws.close", id: this.id, code, reason });
    }
  }

  window.WebSocket = AppWebSocket;
})();
