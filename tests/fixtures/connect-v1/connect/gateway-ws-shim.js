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
    // Present this frame as a browser without worker support. Advertising
    // support and then rejecting register() breaks optional PWA startup.
    // This changes the app realm only; Connect still controls its requests.
    if (!Reflect.deleteProperty(Navigator.prototype, "serviceWorker") && navigator.serviceWorker) {
      navigator.serviceWorker.register = () => Promise.reject(new Error("App workers unavailable"));
      navigator.serviceWorker.getRegistrations = () => Promise.resolve([]);
      navigator.serviceWorker.getRegistration = () => Promise.resolve(undefined);
    }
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

  class TailnetWebSocket extends EventTarget {
    static CONNECTING = 0;
    static OPEN = 1;
    static CLOSING = 2;
    static CLOSED = 3;

    constructor(url, protocols = []) {
      super();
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
      for (const type of ["open", "message", "error", "close"]) {
        this.addEventListener(type, event => this[`on${type}`]?.(event));
      }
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

    _receive(message) {
      if (message.event === "open") {
        if (this.readyState !== TailnetWebSocket.CONNECTING) return;
        this.readyState = TailnetWebSocket.OPEN;
        this.protocol = message.protocol || "";
        this.dispatchEvent(new Event("open"));
      } else if (message.event === "message") {
        this.dispatchEvent(new MessageEvent("message", { data: message.data }));
      } else if (message.event === "error") {
        this.dispatchEvent(new Event("error"));
      } else if (message.event === "close") {
        this.readyState = TailnetWebSocket.CLOSED;
        sockets.delete(this.id);
        this.dispatchEvent(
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

  // Web IDL exposes the constants on instances as well as the constructor.
  // Home Assistant checks socket.readyState === socket.OPEN after login.
  for (const name of ["CONNECTING", "OPEN", "CLOSING", "CLOSED"]) {
    Object.defineProperty(TailnetWebSocket.prototype, name, {
      value: TailnetWebSocket[name], enumerable: true,
    });
  }
  window.WebSocket = TailnetWebSocket;
  window.addEventListener("pagehide", () => {
    for (const socket of sockets.values()) socket.close();
    sockets.clear();
  });
})();
