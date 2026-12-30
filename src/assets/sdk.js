/* Orqella module SDK. Injected by the daemon into every module page. */
(() => {
  if (window.orqella) return;

  let sequence = 0;
  let initialized = false;
  let announced = false;
  let context = null;
  let contextPort = null;
  let recoveryShortcut = false;
  let recoveryFocus;
  let receivedContext = false;
  let nestedPages = false;
  let paused = false;
  const directSockets = new Set();
  const frameLoads = new WeakMap();
  // Different documents can reuse a frame nonce on reload. This optional
  // protocol-1 field lets a host ignore duplicate announcements safely.
  const documentId = window.crypto?.randomUUID?.();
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
  const resourcePattern = /^(\/(?:n\/[\w.-]+\/)?m\/[\w.-]+\/)(~oq-link-[0-9a-f]{32}\/(?:~oq-view-[0-9a-f]{32}\/)?|~oq-[0-9a-f]{64}\/~oq-view-[0-9a-f]{32}\/)/;
  const link = location.pathname.match(resourcePattern) || (location.pathname.includes("/~oq-view-") &&
    new URL(document.baseURI).pathname.match(resourcePattern));
  function linkedResource(path) {
    return link && path.startsWith(link[1]) && !path.startsWith(link[0]) ? link[0] + path.slice(link[1].length) : path;
  }
  const NativeWebSocket = window.WebSocket;
  // On an isolated module origin, module-bridge.js owns WebSockets and adds
  // the module token shell-side. Do not wrap the native constructor twice.
  if (NativeWebSocket && !window.__ORQELLA_MODULE_ORIGIN && !window.__ORQELLA_MODULE_NESTED) {
    const withWsToken = (value) => {
      const token = initialized || disconnected ? currentWsToken : frameWsToken;
      if (!token) return value;
      let target;
      try { target = new URL(String(value), location.href); } catch (_) { return value; }
      if (target.host !== location.host || !(target.protocol === "ws:" || target.protocol === "wss:")) {
        return value;
      }
      const modulePath = target.pathname.startsWith("/m/")
        || (target.pathname.startsWith("/n/") && target.pathname.includes("/m/"));
      if (!modulePath) return value;
      target.pathname = linkedResource(target.pathname);
      if (!target.searchParams.has("__orqella_ws")) {
        target.searchParams.set("__orqella_ws", token);
      }
      return target.toString();
    };
    const OrqellaWebSocket = function (url, protocols) {
      if (paused || disconnected) throw new Error("Module disconnected.");
      const target = withWsToken(url);
      const socket = protocols === undefined
        ? new NativeWebSocket(target)
        : new NativeWebSocket(target, protocols);
      directSockets.add(socket);
      socket.addEventListener?.("close", () => directSockets.delete(socket), { once: true });
      return socket;
    };
    OrqellaWebSocket.prototype = NativeWebSocket.prototype;
    for (const key of ["CONNECTING", "OPEN", "CLOSING", "CLOSED"]) {
      if (key in NativeWebSocket) OrqellaWebSocket[key] = NativeWebSocket[key];
    }
    window.WebSocket = OrqellaWebSocket;
  }
  const pending = new Map();
  let disconnected = false;
  const readyCallbacks = [];
  const contextListeners = new Set();
  const queued = new Set();

  // Never forward key events or input contents. This one reserved chord
  // asks the dashboard to offer recovery, not to navigate.
  window.addEventListener("keydown", event => {
    if (!recoveryShortcut || disconnected || !event.isTrusted || event.isComposing ||
        event.altKey || !event.shiftKey || !(event.ctrlKey || event.metaKey) || event.code !== "Period") return;
    event.preventDefault();
    event.stopImmediatePropagation();
    if (!event.repeat) {
      recoveryFocus = { element: document.activeElement };
      contextPort.postMessage({ type: "orqella:recovery", nonce: frameNonce });
    }
  }, true);
  // The port can deliver Cancel before a cross-process frame receives
  // focus. Never pull focus back from another view or a newer edit.
  function restoreRecoveryFocus() {
    if (!recoveryFocus?.until || !document.hasFocus()) return;
    const { element, until } = recoveryFocus;
    recoveryFocus = null;
    if (performance.now() <= until && element?.isConnected &&
        (document.activeElement === document.body || document.activeElement === document.documentElement)) {
      element.focus({ preventScroll: true });
    }
  }
  for (const type of ["focus", "blur"]) {
    window.addEventListener(type, () => {
      if (!receivedContext || disconnected) return;
      if (type === "focus") restoreRecoveryFocus();
      contextPort?.postMessage({ type: "orqella:focus", focused: type === "focus", nonce: frameNonce });
    });
  }

  // A failed observer must not strand the other listeners or queued calls.
  // Exceptions may contain credentials from a module's own backend.
  const callbackFailed = () => console.error("Orqella module context callback failed");
  const notify = callback => {
    try { Promise.resolve(callback(context)).catch(callbackFailed); }
    catch { callbackFailed(); }
  };

  const pendingThemes = new WeakMap();
  const refreshThemeLinks = (doc) => {
    for (const link of doc.querySelectorAll('link[rel="stylesheet"]')) {
      let path = "";
      try { path = new URL(link.href, location.href).pathname; } catch (_) {}
      if (!["/assets/theme.css", "/assets/themes/current.css"].includes(path) || link.dataset.orqellaPending) continue;
      pendingThemes.get(link)?.remove();
      const next = link.cloneNode();
      pendingThemes.set(link, next);
      next.dataset.orqellaPending = "1";
      next.href = `${path}?v=${Date.now()}`;
      next.onload = () => {
        if (!link.isConnected || pendingThemes.get(link) !== next) return next.remove();
        pendingThemes.delete(link);
        link.remove();
        delete next.dataset.orqellaPending;
        doc.dispatchEvent(new CustomEvent("orqella:theme-loaded"));
      };
      next.onerror = () => next.remove();
      // Keep the theme ahead of module.css and the module's own stylesheet.
      // Appending it to the end of <head> would let the theme override module
      // rules on equal specificity after every live theme refresh.
      if (link.parentNode) link.parentNode.insertBefore(next, link);
      else doc.head.appendChild(next);
    }
  };

  let themeChange = 0;
  const refreshThemeStylesheet = () => {
    const change = ++themeChange;
    refreshThemeLinks(document);
    if (!window.__ORQELLA_MODULE_ORIGIN) return;
    // Only module-owned same-origin children are accessible. Leave external
    // providers and cross-origin sandboxed children entirely alone.
    const documents = [document];
    for (const child of document.querySelectorAll("iframe")) {
      const doc = child.contentDocument;
      if (!doc) continue;
      documents.push(doc);
      refreshThemeLinks(doc);
    }
    // Inline transport replaces <link> with <style>. Use the bound broker,
    // since this origin has no worker to serve a replacement stylesheet.
    const styles = documents.flatMap(doc => [...doc.querySelectorAll("style[data-orqella-theme-base]")]);
    if (!styles.length) return;
    window.__orqellaModuleBroker?.theme?.().then(css => {
      if (themeChange !== change) return;
      const updated = new Set();
      for (const style of styles) {
        if (!style.isConnected) continue;
        style.textContent = css;
        updated.add(style.ownerDocument);
      }
      for (const doc of updated) doc.dispatchEvent(new CustomEvent("orqella:theme-loaded"));
    }).catch(() => { /* Keep the previous stylesheet on transport failure. */ });
  };

  const send = (method, params, nested) => new Promise((resolve, reject) => {
    if (paused) return reject(new Error("Hub connection paused."));
    if (disconnected) return reject(new Error("Module disconnected."));
    if (pending.size >= 64) return reject(new Error("Too many pending requests"));
    const id = `m${++sequence}`;
    // Outlive the kit's 310s bound, but never retain a request forever if
    // the parent disappears or a custom shell never answers.
    const cancel = () => {
      if (!pending.delete(id)) return;
      clearTimeout(timer);
      contextPort?.postMessage({ type: "orqella:nested-cancel", id, nonce: frameNonce });
      reject(new Error("Nested module page cancelled."));
    };
    const timer = setTimeout(() => {
      if (nested) return cancel();
      if (pending.delete(id)) reject(new Error("Host did not respond. Check the result before retrying."));
    }, nested ? 20000 : 320000);
    nested?.signal.addEventListener("abort", cancel, { once: true });
    pending.set(id, { resolve, reject, timer, method });
    const request = nested ? { type: "orqella:nested", id, nonce: frameNonce, path: nested.path }
      : { type: "orqella:request", id, nonce: frameNonce, method, params: params || {} };
    try {
      if (contextPort) contextPort.postMessage(request);
      else parent.postMessage(request, "*");
    } catch (error) {
      clearTimeout(timer);
      pending.delete(id);
      reject(error);
    }
  });

  function flushQueue() {
    for (const start of queued) start();
    queued.clear();
  }

  function childPath(value) {
    if (typeof value !== "string" || !value || value.length > 8192 || /[#\\\x00-\x1f]/.test(value)) return "";
    let url;
    try { url = new URL(value, document.baseURI); } catch { return ""; }
    if (url.origin !== location.origin || url.username || url.password || !/\.html?$/i.test(url.pathname)) return "";
    const { id, remote_node } = context.module;
    const base = `/m/${encodeURIComponent(id)}/`;
    const prefix = remote_node && !window.__ORQELLA_MODULE_ORIGIN ? `/n/${encodeURIComponent(remote_node)}${base}` : base;
    if (!url.pathname.startsWith(prefix) || [...url.searchParams.keys()].some(k => k.startsWith("__orqella"))) return "";
    let inner;
    try { inner = decodeURIComponent(url.pathname.slice(prefix.length)); } catch { return ""; }
    if (/^(media|ws)\//i.test(inner) || /[%\\\x00-\x1f]/.test(inner) || /%2f/i.test(url.pathname)) return "";
    return linkedResource(url.pathname) + url.search;
  }

  async function loadFrame(frame, value, { signal } = {}) {
    signal?.throwIfAborted();
    if (disconnected || paused || !receivedContext || !contextPort || !(frame instanceof HTMLIFrameElement) ||
        frame.ownerDocument !== document || !frame.isConnected) throw new Error("Module frame unavailable.");
    const path = childPath(value);
    if (!path) throw new Error("Invalid nested module path.");
    frameLoads.get(frame)?.abort();
    const control = new AbortController();
    const cancel = () => control.abort();
    const port = contextPort;
    frameLoads.set(frame, control);
    signal?.addEventListener("abort", cancel, { once: true });
    try {
      frame.removeAttribute("src");
      frame.removeAttribute("srcdoc");
      let html;
      if (nestedPages) html = await send(null, null, { path, signal: control.signal });
      else if (window.__ORQELLA_MODULE_INLINE) html = await window.__orqellaModuleBroker.bundle(path);
      else if (!window.__ORQELLA_MODULE_ORIGIN && window.origin === "null") throw new Error("Update the dashboard to load nested pages.");
      control.signal.throwIfAborted();
      if (disconnected || paused || port !== contextPort || !frame.isConnected || frame.ownerDocument !== document ||
          frame.hasAttribute("src") || frame.hasAttribute("srcdoc")) throw new Error("Module frame changed.");
      if (html === undefined) frame.src = path;
      else if (typeof html === "string" && html) frame.srcdoc = html;
      else throw new Error("Nested module page unavailable.");
    } finally {
      signal?.removeEventListener("abort", cancel);
      if (frameLoads.get(frame) === control) frameLoads.delete(frame);
    }
  }

  async function loadStaticFrames() {
    // data-orqella-src avoids an initial unauthenticated navigation. Also
    // recover ordinary same-module iframe[src] in existing opaque pages.
    const selector = nestedPages ? "iframe[data-orqella-src], iframe[src]" : "iframe[data-orqella-src]";
    for (const frame of document.querySelectorAll(selector)) {
      if (disconnected || !contextPort) return;
      if (frame.hasAttribute("srcdoc") || frameLoads.has(frame)) continue;
      const value = frame.getAttribute("data-orqella-src") ?? frame.getAttribute("src");
      if (!childPath(value)) continue;
      try { await loadFrame(frame, value); }
      catch {
        if (!disconnected && frame.isConnected && !frame.hasAttribute("src") && !frame.hasAttribute("srcdoc") &&
            !frameLoads.has(frame)) frame.srcdoc = "<p>Nested module page unavailable.</p>";
      }
    }
  }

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

  let viewStatePort;
  async function viewState({ schema, version = 1, restore }) {
    if (context?.view_state !== 1) throw new Error("This host does not support draft recovery.");
    if (viewStatePort || typeof schema !== "string" || !/^[a-zA-Z0-9_.-]{1,96}$/.test(schema) ||
        !Number.isSafeInteger(version) || version < 1 || typeof restore !== "function") {
      throw new Error("Invalid or duplicate view-state registration.");
    }
    const { port1, port2 } = new MessageChannel();
    viewStatePort = port1;
    let sequence = 0, ended = false, ready = false;
    const requests = new Map();
    function request(type, state, dirty) {
      if (ended || !ready) return Promise.reject(new Error("Draft recovery is not ready."));
      if (requests.size) return Promise.reject(new Error("A checkpoint is already being saved."));
      const id = ++sequence;
      return new Promise((resolve, reject) => {
        const timer = setTimeout(() => { requests.delete(id); reject(new Error("Draft save was not confirmed.")); }, 15000);
        requests.set(id, { resolve, reject, timer });
        try { port1.postMessage({ type, id, ...(type === "save" && { state, dirty }) }); }
        catch (error) { clearTimeout(timer); requests.delete(id); reject(error); }
      });
    }
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => stop("Draft recovery did not connect."), 15000);
      function stop(error) {
        ended = true; clearTimeout(timer); port1.close();
        for (const item of requests.values()) { clearTimeout(item.timer); item.reject(new Error(error)); }
        requests.clear(); reject(new Error(error));
      }
      port1.onmessage = async ({ data }) => {
        if (ended || !data) return;
        if (data.type === "error" || data.type === "revoked") return stop(data.error || "Draft access was withdrawn.");
        if (data.type === "restore" && !ready) {
          clearTimeout(timer);
          try {
            const ok = await restore(data.state, { dirty: data.dirty });
            if (ended) return;
            if (ok !== true) throw new Error("The app did not accept its saved state.");
            ready = true;
            port1.postMessage({ type: "restored", ok: true });
            resolve(Object.freeze({
              save: (state, { dirty = true } = {}) => request("save", state, dirty),
              discard: () => request("discard"),
              maxBytes: data.maxBytes,
            }));
          } catch (error) {
            port1.postMessage({ type: "restored", ok: false });
            stop(error.message || "Could not restore draft.");
          }
          return;
        }
        const pending = requests.get(data.id);
        if (!pending) return;
        clearTimeout(pending.timer); requests.delete(data.id);
        if (data.ok === true) pending.resolve();
        else pending.reject(new Error(data.error || "Could not save draft."));
      };
      parent.postMessage({ type: "orqella:view-state", nonce: frameNonce, schema, version }, context.origin, [port2]);
    });
  }

  window.orqella = {
    get context() { return context; },
    call(method, params) {
      if (paused) return Promise.reject(new Error("Hub connection paused."));
      if (disconnected) return Promise.reject(new Error("Module disconnected."));
      if (typeof method !== "string" || !method) return Promise.reject(new Error("Expected a host method."));
      if (!initialized || (contextPort && !receivedContext)) {
        if (queued.size >= 64) return Promise.reject(new Error("Too many pending requests"));
        return new Promise((resolve, reject) => {
          const start = () => {
            clearTimeout(timer);
            send(method, params).then(resolve, reject);
          };
          const timer = setTimeout(() => {
            if (queued.delete(start)) reject(new Error("Module did not connect."));
          }, 30000);
          queued.add(start);
        });
      }
      return send(method, params);
    },
    openExternal,
    loadFrame,
    viewState,
    hooks: {
      list() { return window.orqella.call("hooks.list", {}); },
      run(name, params) { return window.orqella.call("hooks.run", { name, params: params || {} }); },
    },
    download(params) {
      return window.orqella.call("download.prepare", params || {});
    },
    ready(callback) {
      if (typeof callback !== "function") return;
      if (initialized && (!contextPort || receivedContext)) notify(callback);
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
    // The trusted shell offers a manual action if opening was blocked.
    // Never replay an uncertain or denied launch from a sandboxed frame.
    openExternal(url).catch(() => {});
  };
  document.addEventListener("click", interceptExternalLink, true);

  const finishInit = () => {
    initialized = true;
    while (readyCallbacks.length) notify(readyCallbacks.shift());
    flushQueue();
  };

  const acceptContext = (next) => {
    const previousTheme = context?.theme_id;
    const previousStamp = context?.theme_stamp;
    context = next || context;
    currentWsToken = context?.ws_token || "";
    // A new document already requested the current no-store stylesheet.
    // Re-fetch only for a live switch, not every handshake/config refresh.
    if (initialized && (previousTheme !== context?.theme_id || previousStamp !== context?.theme_stamp)) refreshThemeStylesheet();
    document.documentElement.dataset.orqellaTheme = context?.theme || "dark";
    for (const callback of [...contextListeners]) notify(callback);
  };

  function cancelPending() {
    for (const request of pending.values()) {
      clearTimeout(request.timer);
      request.reject(new Error("Module disconnected."));
    }
    pending.clear();
  }

  const acceptMessage = (message) => {
    if (disconnected || !message || typeof message !== "object") return;
    if (message.type === "orqella:recovery-cancel") {
      if (recoveryFocus && !recoveryFocus.until) {
        recoveryFocus.until = performance.now() + 1000;
        restoreRecoveryFocus();
      }
      return;
    }
    if (message.type === "orqella:disconnected" || message.type === "orqella:paused") {
      paused = message.type === "orqella:paused";
      disconnected = !paused;
      recoveryFocus = null;
      currentWsToken = "";
      for (const socket of directSockets) {
        try { socket.close(); } catch {}
      }
      directSockets.clear();
      cancelPending();
      if (paused) {
        if (context) acceptContext({ ...context, paused: true, ws_token: "" });
        flushQueue();
        return;
      }
      readyCallbacks.length = 0;
      contextListeners.clear();
      flushQueue();
      contextPort?.close();
      return;
    }
    if (message.type === "orqella:context") {
      const next = message.context;
      if (!next || typeof next !== "object" || Array.isArray(next)) return;
      if (contextPort && (!next.module?.id || next.node?.id !== "local" ||
          !["page", "overview", "settings"].includes(next.surface) ||
          (context && (next.module.id !== context.module.id || next.surface !== context.surface ||
            next.module.remote_node !== context.module.remote_node)))) return;
      const first = !receivedContext;
      paused = false;
      receivedContext = true;
      recoveryShortcut = !!contextPort && message.recoveryShortcut === true;
      nestedPages = !!contextPort && message.nestedPages === true;
      const initial = !initialized;
      acceptContext(message.context);
      finishInit();
      if (first && documentId) contextPort?.postMessage({ type: "orqella:context-ready", nonce: frameNonce });
      if (initial && contextPort && typeof HTMLIFrameElement !== "undefined") {
        if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", loadStaticFrames, { once: true });
        else void loadStaticFrames();
      }
      return;
    }
    if (message.type === "orqella:response") {
      const request = pending.get(message.id);
      if (!request) return;
      pending.delete(message.id);
      clearTimeout(request.timer);
      if (message.ok && link && request.method === "media.capability" && typeof message.result?.prefix === "string") {
        request.resolve({ ...message.result, prefix: linkedResource(message.result.prefix) });
      } else if (message.ok) request.resolve(message.result);
      else request.reject(new Error(message.error || "Orqella request failed"));
    }
  };

  window.addEventListener("message", (event) => {
    // Source identity is the security boundary. A parent can be cross-origin
    // and its document.referrer may be suppressed by Referrer-Policy, so do
    // not trust a computed parent origin here. The shell also validates the
    // module origin and the frame nonce before sending this message.
    if (event.source !== parent || disconnected) return;
    const message = event.data;
    if (!message || typeof message !== "object") return;
    if (message.type === "orqella:ping") {
      if (message.nonce === frameNonce && !contextPort && !initialized) {
        announced = false;
        announceReady();
      }
      return;
    }
    if (message.type === "orqella:init") {
      const port = event.ports?.[0];
      if (port) {
        if (contextPort) cancelPending();
        contextPort?.close();
        recoveryShortcut = false;
        recoveryFocus = null;
        receivedContext = false;
        currentWsToken = "";
        contextPort = port;
        contextPort.onmessage = (portEvent) => {
          if (port === contextPort) acceptMessage(portEvent.data);
        };
        // The private context (including ws_token) follows on the port.
        return;
      }
      if (contextPort) return;
      if (message.context?.paused === true) return acceptMessage({ type: "orqella:paused" });
      paused = false;
      acceptContext(message.context || {});
      finishInit();
      return;
    }
    // Compatibility path for shells that predate the private port. New shells
    // never send context or responses this way.
    if (!contextPort) acceptMessage(message);
  });

  let readyFallback;
  const announceReady = () => {
    if (announced) return;
    announced = true;
    clearTimeout(readyFallback);
    parent.postMessage({ type: "orqella:frame-ready", nonce: frameNonce, documentId }, "*");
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
