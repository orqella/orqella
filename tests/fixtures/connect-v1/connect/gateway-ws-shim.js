(() => {
  "use strict";
  const NativeWebSocket = window.WebSocket;
  let nextId = 1;
  const sockets = new Map();
  // The shell and every module frame use this shim. A random prefix keeps
  // their socket ids from colliding in the controller's shared map.
  const idPrefix = crypto.randomUUID();
  // The same shim is injected into forwarded apps with ?app=<mount>&node=...
  // so their absolute-root WebSocket URLs can be routed to the app host.
  const scriptParams = (() => {
    try {
      return new URL(document.currentScript?.src || "").searchParams;
    } catch {
      return new URLSearchParams();
    }
  })();
  const appMount = scriptParams.get("app") || new URLSearchParams(location.search).get("__orqella_app") || "";
  const appNode = scriptParams.get("node") || new URLSearchParams(location.search).get("__orqella_node") || "";
  const appOrigin = appMount
    ? `http://${appMount}${appNode ? `.${appNode}` : ""}.orqella.localhost`
    : "";
  const appPrefix = appMount
    ? `/__orqella_app/${encodeURIComponent(`${appMount}${appNode ? `.${appNode}` : ""}`)}`
    : "";
  if (appMount) {
    // The transport follows the hub's 303 internally. Remove the already
    // consumed launch code from browser history without normalizing app data.
    if (location.search.startsWith("?__orqella_access=")) {
      const query = location.search.slice(1).split("&").slice(1).join("&");
      history.replaceState(history.state, "", location.pathname + (query ? "?" + query : "") + location.hash);
    }
    // The app is running on the gateway origin. It must not register its own
    // root-scoped worker or unregister the gateway worker that proxies it.
    try {
      if (navigator.serviceWorker) {
        navigator.serviceWorker.register = () => Promise.reject(
          new Error("service workers are disabled in forwarded apps"),
        );
        navigator.serviceWorker.getRegistrations = () => Promise.resolve([]);
      }
    } catch {}
  }

  function post(message) {
    // Modules live inside the shell iframe; the controller page is the top
    // window for both. It replies directly to the window that opened the
    // socket.
    window.top.postMessage(message, location.origin);
  }

  window.addEventListener("message", (event) => {
    if (event.origin !== location.origin || event.source !== window.top) return;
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
      const target = new URL(url, location.href);
      const scheme = location.protocol === "https:" ? "wss:" : "ws:";
      const proxied = (target.protocol === scheme || target.protocol === location.protocol) &&
        (target.host === location.host || (appOrigin && target.hostname === new URL(appOrigin).hostname));
      if (!proxied) {
        return new NativeWebSocket(url, protocols);
      }
      this.id = `${idPrefix}-${nextId++}`;
      this.url = target.toString();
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
      let path = `${target.pathname}${target.search}`;
      if (appOrigin && appPrefix && path.startsWith(`${appPrefix}/`)) {
        path = path.slice(appPrefix.length) || "/";
      }
      post({
        type: "orqella.ws.open",
        id: this.id,
        url: path,
        appOrigin,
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
        if (this.readyState !== TailnetWebSocket.CONNECTING) return;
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
  window.addEventListener("pagehide", () => {
    for (const socket of sockets.values()) socket.close();
    sockets.clear();
  });
})();
