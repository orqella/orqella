/* Orqella module SDK. Injected by the daemon into every module page. */
(() => {
  if (window.orqella) return;

  let sequence = 0;
  let initialized = false;
  let announced = false;
  let context = null;
  let contextPort = null;
  let currentWsToken = "";
  const frameNonce = (() => {
    const match = location.hash.match(/[#&]__orqella_frame=([^&]+)/);
    if (!match) return "";
    try { return decodeURIComponent(match[1]); } catch (_) { return ""; }
  })();
  const frameWsToken = (() => {
    const match = location.hash.match(/[#&]__orqella_ws=([^&]+)/);
    if (!match) return "";
    try { return decodeURIComponent(match[1]); } catch (_) { return ""; }
  })();

  // Browser WebSocket clients cannot set headers. Add the core module token to
  // same-host module WebSocket URLs so the daemon can distinguish this frame
  // from a different module (or a navigated third-party page). Isolated module
  // origins use module-bridge.js instead; Worker sockets are not brokered yet.
  const NativeWebSocket = window.WebSocket;
  // On an isolated module origin, module-bridge.js owns WebSockets and adds
  // the module token shell-side. Do not wrap the native constructor twice.
  if (NativeWebSocket && !window.__ORQELLA_MODULE_ORIGIN && !window.__ORQELLA_MODULE_NESTED) {
    const withWsToken = (value) => {
      const token = currentWsToken || frameWsToken;
      if (!token) return value;
      let target;
      try { target = new URL(String(value), location.href); } catch (_) { return value; }
      if (target.host !== location.host || !(target.protocol === "ws:" || target.protocol === "wss:")) {
        return value;
      }
      const modulePath = target.pathname.startsWith("/m/")
        || (target.pathname.startsWith("/n/") && target.pathname.includes("/m/"));
      if (!modulePath) return value;
      if (!target.searchParams.has("__orqella_ws")) {
        target.searchParams.set("__orqella_ws", token);
      }
      return target.toString();
    };
    const OrqellaWebSocket = function (url, protocols) {
      const target = withWsToken(url);
      return protocols === undefined
        ? new NativeWebSocket(target)
        : new NativeWebSocket(target, protocols);
    };
    OrqellaWebSocket.prototype = NativeWebSocket.prototype;
    for (const key of ["CONNECTING", "OPEN", "CLOSING", "CLOSED"]) {
      if (key in NativeWebSocket) OrqellaWebSocket[key] = NativeWebSocket[key];
    }
    window.WebSocket = OrqellaWebSocket;
  }
  const pending = new Map();
  const readyCallbacks = [];
  const contextListeners = new Set();
  const queued = [];

  const resolveReady = () => {
    while (readyCallbacks.length) {
      try { readyCallbacks.shift()(context); } catch (error) { console.error(error); }
    }
  };

  const pendingThemes = new WeakMap();
  const refreshThemeStylesheet = () => {
    for (const link of document.querySelectorAll('link[rel="stylesheet"]')) {
      let path = "";
      try { path = new URL(link.href, location.href).pathname; } catch (_) {}
      if (path !== "/assets/theme.css" || link.dataset.orqellaPending) continue;
      pendingThemes.get(link)?.remove();
      const next = link.cloneNode();
      pendingThemes.set(link, next);
      next.dataset.orqellaPending = "1";
      next.href = `/assets/theme.css?v=${Date.now()}`;
      next.onload = () => {
        if (!link.isConnected || pendingThemes.get(link) !== next) return next.remove();
        pendingThemes.delete(link);
        link.remove();
        delete next.dataset.orqellaPending;
        document.dispatchEvent(new CustomEvent("orqella:theme-loaded"));
      };
      next.onerror = () => next.remove();
      // Keep the theme ahead of module.css and the module's own stylesheet.
      // Appending it to the end of <head> would let the theme override module
      // rules on equal specificity after every live theme refresh.
      if (link.parentNode) link.parentNode.insertBefore(next, link);
      else document.head.appendChild(next);
    }
  };

  const send = (method, params) => new Promise((resolve, reject) => {
    const id = `m${++sequence}`;
    pending.set(id, { resolve, reject });
    const request = { type: "orqella:request", id, nonce: frameNonce, method, params: params || {} };
    if (contextPort) contextPort.postMessage(request);
    else parent.postMessage(request, "*");
  });

  const externalUrl = (value) => {
    let url;
    try { url = new URL(String(value), location.href); } catch (_) { return ""; }
    if (url.protocol !== "http:" && url.protocol !== "https:") return "";
    if (url.username || url.password) return "";
    return url.toString();
  };

  const openExternal = (value) => {
    const url = externalUrl(value);
    if (!url) return Promise.reject(new Error("invalid external URL"));
    return window.orqella.call("external.open", { url });
  };

  window.orqella = {
    get context() { return context; },
    call(method, params) {
      if (!initialized) {
        return new Promise((resolve, reject) => queued.push(() => send(method, params).then(resolve, reject)));
      }
      return send(method, params);
    },
    openExternal,
    hooks: {
      list() { return window.orqella.call("hooks.list", {}); },
      run(name, params) { return window.orqella.call("hooks.run", { name, params: params || {} }); },
    },
    download(params) {
      return window.orqella.call("download.prepare", params || {});
    },
    ready(callback) {
      if (typeof callback !== "function") return;
      if (initialized) callback(context);
      else readyCallbacks.push(callback);
    },
    onContext(callback) {
      if (typeof callback !== "function") return;
      contextListeners.add(callback);
      return () => contextListeners.delete(callback);
    },
  };

  // A module frame is sandboxed, so a popup it opens inherits the sandbox and
  // providers such as Google and YouTube refuse to render in it. Route
  // noopener/noreferrer links through the shell, which opens a normal tab.
  const interceptExternalLink = (event) => {
    if (event.defaultPrevented || event.button !== 0) return;
    const target = event.target;
    if (!target || target.nodeType !== 1 || typeof target.closest !== "function") return;
    const anchor = target.closest("a[href]");
    if (!anchor || anchor.hasAttribute("download")) return;
    if ((anchor.target || "").toLowerCase() !== "_blank") return;
    const rel = (anchor.getAttribute("rel") || "").toLowerCase().split(/\s+/);
    if (!rel.includes("noopener") && !rel.includes("noreferrer")) return;
    const url = externalUrl(anchor.href);
    if (!url) return;
    event.preventDefault();
    openExternal(url).catch(() => {
      // Older shells do not implement external.open; keep the previous
      // browser-managed popup behavior as a fallback.
      try { window.open(url, "_blank", "noopener"); } catch (_) {}
    });
  };
  document.addEventListener("click", interceptExternalLink, true);

  const finishInit = () => {
    if (initialized) return;
    initialized = true;
    resolveReady();
    while (queued.length) queued.shift()();
  };

  const acceptContext = (next) => {
    const previousTheme = context?.theme_id;
    context = next || context;
    currentWsToken = context?.ws_token || "";
    // A new document already requested the current no-store stylesheet.
    // Re-fetch only for a live switch, not every handshake/config refresh.
    if (initialized && previousTheme !== context?.theme_id) refreshThemeStylesheet();
    document.documentElement.dataset.orqellaTheme = context?.theme || "dark";
    for (const callback of [...contextListeners]) {
      try { callback(context); } catch (error) { console.error(error); }
    }
  };

  const acceptMessage = (message) => {
    if (!message || typeof message !== "object") return;
    if (message.type === "orqella:context") {
      acceptContext(message.context);
      finishInit();
      return;
    }
    if (message.type === "orqella:response") {
      const request = pending.get(message.id);
      if (!request) return;
      pending.delete(message.id);
      if (message.ok) request.resolve(message.result);
      else request.reject(new Error(message.error || "Orqella request failed"));
    }
  };

  window.addEventListener("message", (event) => {
    // Source identity is the security boundary. A parent can be cross-origin
    // and its document.referrer may be suppressed by Referrer-Policy, so do
    // not trust a computed parent origin here. The shell also validates the
    // module origin and the frame nonce before sending this message.
    if (event.source !== parent) return;
    const message = event.data;
    if (!message || typeof message !== "object") return;
    if (message.type === "orqella:ping") {
      if (message.nonce === frameNonce) announceReady();
      return;
    }
    if (message.type === "orqella:init") {
      const port = event.ports?.[0];
      if (port) {
        contextPort?.close();
        contextPort = port;
        contextPort.onmessage = (portEvent) => acceptMessage(portEvent.data);
        // The private context (including ws_token) follows on the port.
        return;
      }
      acceptContext(message.context || {});
      finishInit();
      return;
    }
    // Compatibility path for shells that predate the private port. New shells
    // never send context or responses this way.
    acceptMessage(message);
  });

  let readyFallback;
  const announceReady = () => {
    if (announced) return;
    announced = true;
    clearTimeout(readyFallback);
    parent.postMessage({ type: "orqella:frame-ready", nonce: frameNonce }, "*");
  };

  // The module document owns its scroll position, and the shell cannot read it
  // across the sandbox boundary. Report whether it is at the top so the native
  // shell can offer pull-to-refresh on module pages, not just the Overview.
  // Many modules (including Files/Chonky) scroll an inner container instead of
  // the document, so track the element that actually scrolled and check its
  // scrollable ancestors too. Scroll events do not bubble, but they are visible
  // to a capture-phase listener on the window.
  let lastReportedAtTop = null;
  let lastScroller = null;

  const scrollable = (element) => {
    if (!element || element.nodeType !== 1) return false;
    if (element.scrollHeight <= element.clientHeight + 1) return false;
    try {
      if (typeof window.getComputedStyle === "function") {
        const overflow = window.getComputedStyle(element).overflowY;
        return overflow === "auto" || overflow === "scroll" || overflow === "overlay";
      }
    } catch (_) {}
    return true;
  };

  const elementAtTop = (element) => {
    let node = element;
    while (node && node.nodeType === 1) {
      if (scrollable(node) && node.scrollTop > 1) return false;
      node = node.parentElement;
    }
    const scrolling = document.scrollingElement || document.documentElement;
    const pageOffset = typeof window.scrollY === "number"
      ? window.scrollY
      : (scrolling ? scrolling.scrollTop : 0);
    return pageOffset <= 1;
  };

  const reportScrollState = (target) => {
    let atTop = true;
    try {
      if (target && target.nodeType === 1) lastScroller = target;
      const scroller = lastScroller && lastScroller.isConnected !== false
        ? lastScroller
        : null;
      atTop = scroller
        ? elementAtTop(scroller)
        : (() => {
          const scrolling = document.scrollingElement || document.documentElement;
          const offset = typeof window.scrollY === "number"
            ? window.scrollY
            : (scrolling ? scrolling.scrollTop : 0);
          return offset <= 1;
        })();
    } catch (_) {}
    if (atTop === lastReportedAtTop) return;
    lastReportedAtTop = atTop;
    try {
      parent.postMessage({ type: "orqella:scroll", nonce: frameNonce, atTop }, "*");
    } catch (_) {}
  };
  const onScroll = (event) => {
    const target = event && event.target;
    if (target && target.nodeType === 1) lastScroller = target;
    reportScrollState(target);
  };
  window.addEventListener("scroll", onScroll, { capture: true, passive: true });
  window.addEventListener("resize", () => reportScrollState(lastScroller));
  document.addEventListener("visibilitychange", () => reportScrollState(lastScroller));
  setTimeout(() => reportScrollState(lastScroller), 0);
  setTimeout(() => reportScrollState(lastScroller), 500);
  // DOMContentLoaded is enough to hand over the context. Waiting for every
  // image and stylesheet makes host APIs arrive late on slow links.
  if (document.readyState !== "loading") {
    setTimeout(announceReady, 0);
  } else {
    document.addEventListener("DOMContentLoaded", () => setTimeout(announceReady, 0), { once: true });
    // Some module documents are written after their load event. Keep a
    // fallback so a missed DOMContentLoaded cannot deadlock the frame.
    readyFallback = setTimeout(announceReady, 3000);
  }
})();
