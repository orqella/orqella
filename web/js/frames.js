(function (global) {
  "use strict";

  let state;
  let $;
  let api;
  let render;
  let currentNode;
  const ModuleOrigins = global.OrqellaModuleOrigins;

  function install(ctx) {
    ({ state, $, api, render, currentNode } = ctx);
    if (!state.moduleBrokers) state.moduleBrokers = new Map();
  }

  function moduleById(id) {
    return state.modules.find((entry) => entry.id === id) || null;
  }

  function moduleOriginFor(module) {
    return ModuleOrigins ? ModuleOrigins.originFor(module) : "";
  }

  function moduleFrameSrc(module, surface, path, nonce) {
    return ModuleOrigins ? ModuleOrigins.frameSrc(module, surface, path, nonce) : "";
  }

  function moduleFrameSandbox(module) {
    return ModuleOrigins ? ModuleOrigins.sandbox(Boolean(moduleOriginFor(module))) : "allow-scripts allow-forms allow-popups";
  }

  function moduleUsable(module) {
    return ModuleOrigins ? ModuleOrigins.usable(module) : true;
  }

  function moduleMessageAllowed(module, origin) {
    return ModuleOrigins ? ModuleOrigins.messageOriginAllowed(module, origin) : origin === "null";
  }

  function frameTargetOrigin(frame, surface, id) {
    const module = moduleById(id || frame?.dataset.frameId || "");
    return moduleOriginFor(module) || "*";
  }

  function configureModuleFrame(frame, module) {
    if (!frame) return;
    frame.setAttribute("sandbox", moduleFrameSandbox(module));
  }

  function cleanModuleInnerPath(value) {
    if (typeof value !== "string" || !value) return "/";
    if (!value.startsWith("/") || value.startsWith("//")) return "";
    if (value.includes("\\") || value.includes("\0")) return "";
    if ([...value].some((character) => character.charCodeAt(0) < 0x20)) return "";
    const path = value.split("?", 1)[0];
    if (path.split("/").some((part) => part === ".." || part === ".")) return "";
    let decoded = value;
    for (let pass = 0; pass < 2; pass += 1) {
      let next;
      try { next = decodeURIComponent(decoded); } catch (_) { return ""; }
      if (next === decoded) break;
      decoded = next;
    }
    const decodedPath = decoded.split("?", 1)[0];
    if (decodedPath.startsWith("//")) return "";
    if (decodedPath.split("/").some((part) => part === ".." || part === ".")) return "";
    return value;
  }

  function moduleDocumentPath(module, surface, path) {
    const id = encodeURIComponent(module.id);
    const prefix = module.remote_node
      ? `/n/${encodeURIComponent(module.remote_node)}/m/${id}`
      : `/m/${id}`;
    if (surface === "overview") return `${prefix}/overview`;
    if (surface === "settings") return `${prefix}/settings`;
    const inner = cleanModuleInnerPath(path);
    if (!inner) throw new Error("invalid module path");
    return `${prefix}${inner}`;
  }

  async function fetchModuleDocument(module, surface, path) {
    const target = moduleDocumentPath(module, surface, path);
    const prefix = module.remote_node
      ? `/n/${encodeURIComponent(module.remote_node)}/m/${encodeURIComponent(module.id)}`
      : `/m/${encodeURIComponent(module.id)}`;
    let resolved;
    try { resolved = new URL(target, location.origin); } catch (_) {
      throw new Error("invalid module path");
    }
    if (resolved.pathname !== prefix && !resolved.pathname.startsWith(`${prefix}/`)) {
      throw new Error("module path left its origin scope");
    }
    const response = await fetch(target, {
      credentials: "same-origin",
      cache: "no-store",
      redirect: "error",
      headers: { "X-Orqella": "1" },
    });
    const contentType = response.headers.get("content-type") || "";
    const body = await response.text();
    if (!response.ok) {
      throw new Error(body || `module document failed with HTTP ${response.status}`);
    }
    if (!contentType.includes("text/html")) {
      throw new Error("module document was not HTML");
    }
    return body;
  }

  function moduleAssetTarget(module, baseHref, value) {
    const raw = String(value || "").trim();
    if (!raw || /^(data:|blob:|#|javascript:|mailto:)/i.test(raw)) return "";
    let base;
    try { base = new URL(baseHref || "/", location.origin); } catch (_) { base = new URL("/", location.origin); }
    let resolved;
    try { resolved = new URL(raw, base); } catch (_) { return ""; }
    if (resolved.origin !== location.origin) return "";
    return ModuleOrigins
      ? ModuleOrigins.brokerTargetPath(module, resolved.pathname + resolved.search)
      : "";
  }

  async function fetchBundleAsset(target) {
    const response = await fetch(target, {
      credentials: "same-origin",
      cache: "no-store",
      redirect: "error",
      headers: { "X-Orqella": "1" },
    });
    if (!response.ok) throw new Error(`asset ${target} failed with HTTP ${response.status}`);
    const bytes = new Uint8Array(await response.arrayBuffer());
    if (bytes.length > 16 * 1024 * 1024) throw new Error(`asset ${target} is too large`);
    return {
      bytes,
      type: response.headers.get("content-type") || "application/octet-stream",
    };
  }

  function assetDataUrl(asset) {
    let text = "";
    for (let index = 0; index < asset.bytes.length; index += 0x8000) {
      text += String.fromCharCode(...asset.bytes.subarray(index, index + 0x8000));
    }
    return `data:${asset.type.split(";")[0] || "application/octet-stream"};base64,${btoa(text)}`;
  }

  async function inlineCss(css, cssBase, module, depth = 0, seen = new Set()) {
    let out = String(css || "");
    if (depth > 4) return out;
    const imports = [...out.matchAll(/@import\s+(?:url\(\s*)?(["']?)([^"')\s]+)\1\s*\)?\s*;/gi)];
    for (const match of imports) {
      const target = moduleAssetTarget(module, cssBase, match[2]);
      if (!target || seen.has(target)) continue;
      try {
        seen.add(target);
        const asset = await fetchBundleAsset(target);
        const imported = await inlineCss(
          new TextDecoder().decode(asset.bytes),
          target,
          module,
          depth + 1,
          seen,
        );
        out = out.replace(match[0], imported);
      } catch (_) {}
    }
    const urls = [...out.matchAll(/url\(\s*(["']?)([^"')\s]+)\1\s*\)/gi)];
    for (const match of urls) {
      const target = moduleAssetTarget(module, cssBase, match[2]);
      if (!target) continue;
      try {
        const asset = await fetchBundleAsset(target);
        out = out.replace(match[0], `url("${assetDataUrl(asset)}")`);
      } catch (_) {}
    }
    return out;
  }

  async function bundleModuleDocument(module, surface, path, options = {}) {
    let html = await fetchModuleDocument(module, surface, path);
    const baseMatch = html.match(/<base\b[^>]*\bhref\s*=\s*(?:"([^"]*)"|'([^']*)')[^>]*>/i);
    const baseHref = baseMatch?.[1] || baseMatch?.[2]
      || (module.remote_node
        ? `/n/${encodeURIComponent(module.remote_node)}/m/${encodeURIComponent(module.id)}/`
        : `/m/${encodeURIComponent(module.id)}/`);
    // Remove the base before parsing so the shell's base-uri CSP does not
    // reject it in the temporary DOMParser document; re-add it to the bundle.
    html = html.replace(/<base\b[^>]*>/gi, "");
    const doc = new DOMParser().parseFromString(html, "text/html");

    // Preload/icon/manifest links cannot be served without a module service
    // worker, and their targets are inlined below when actually needed.
    for (const link of [...doc.querySelectorAll("link[rel]")]) {
      const rel = (link.getAttribute("rel") || "").toLowerCase().split(/\s+/);
      if (rel.some((value) => ["preload", "modulepreload", "prefetch", "icon", "manifest"].includes(value))) {
        link.remove();
      }
    }

    for (const link of [...doc.querySelectorAll('link[rel~="stylesheet"][href]')]) {
      const target = moduleAssetTarget(module, baseHref, link.getAttribute("href"));
      if (!target) continue;
      try {
        const asset = await fetchBundleAsset(target);
        const style = doc.createElement("style");
        const media = link.getAttribute("media");
        if (media) style.setAttribute("media", media);
        style.textContent = await inlineCss(
          new TextDecoder().decode(asset.bytes),
          target,
          module,
        );
        link.replaceWith(style);
      } catch (_) {}
    }

    for (const style of [...doc.querySelectorAll("style")]) {
      style.textContent = await inlineCss(style.textContent, baseHref, module);
    }
    for (const element of [...doc.querySelectorAll("[style]")]) {
      element.setAttribute(
        "style",
        await inlineCss(element.getAttribute("style"), baseHref, module),
      );
    }

    for (const script of [...doc.querySelectorAll("script[src]")]) {
      const target = moduleAssetTarget(module, baseHref, script.getAttribute("src"));
      if (!target) continue;
      try {
        const asset = await fetchBundleAsset(target);
        const replacement = doc.createElement("script");
        for (const attribute of [...script.attributes]) {
          if (["src", "integrity", "crossorigin"].includes(attribute.name.toLowerCase())) continue;
          replacement.setAttribute(attribute.name, attribute.value);
        }
        replacement.textContent = new TextDecoder()
          .decode(asset.bytes)
          .replace(/<\/(script)/gi, "<\\/$1");
        script.replaceWith(replacement);
      } catch (_) {}
    }

    const sources = [
      ["img", "src"],
      ["source", "src"],
      ["video", "poster"],
      ["input[type=image]", "src"],
    ];
    for (const [selector, attribute] of sources) {
      for (const element of [...doc.querySelectorAll(selector)]) {
        const value = element.getAttribute(attribute);
        if (!value) continue;
        const target = moduleAssetTarget(module, baseHref, value);
        if (!target) continue;
        try {
          const asset = await fetchBundleAsset(target);
          element.setAttribute(attribute, assetDataUrl(asset));
        } catch (_) {}
      }
    }

    for (const element of [...doc.querySelectorAll("[srcset]")]) {
      const entries = String(element.getAttribute("srcset") || "").split(",").map((entry) => entry.trim()).filter(Boolean);
      const rewritten = [];
      for (const entry of entries) {
        const [value, descriptor] = entry.split(/\s+/, 2);
        const target = moduleAssetTarget(module, baseHref, value);
        if (!target) { rewritten.push(entry); continue; }
        try {
          const asset = await fetchBundleAsset(target);
          rewritten.push(`${assetDataUrl(asset)}${descriptor ? ` ${descriptor}` : ""}`);
        } catch (_) {
          rewritten.push(entry);
        }
      }
      element.setAttribute("srcset", rewritten.join(", "));
    }

    const serialized = doc.documentElement.outerHTML;
    const escapedBase = baseHref
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
    const injectedBase = `<base href="${escapedBase}">`;
    let withBase = /<head(\s[^>]*)?>/i.test(serialized)
      ? serialized.replace(/<head(\s[^>]*)?>/i, (match) => `${match}${injectedBase}`)
      : `${injectedBase}${serialized}`;
    if (options.nested) {
      const moduleOrigin = moduleOriginFor(module);
      let host = location.host;
      let protocol = location.protocol;
      try {
        if (moduleOrigin) {
          const parsed = new URL(moduleOrigin);
          host = parsed.host;
          protocol = parsed.protocol;
        }
      } catch (_) {}
      const urlPath = options.urlPath || `/m/${encodeURIComponent(module.id)}${path.startsWith("/") ? path : `/${path}`}`;
      const value = (input) => JSON.stringify(String(input ?? "")).replace(/</g, "\\u003c");
      const marker = `<script>window.__ORQELLA_MODULE_NESTED=true;window.__ORQELLA_MODULE_ID=${value(module.id)};window.__ORQELLA_MODULE_URL=${value(urlPath)};window.__ORQELLA_MODULE_HOST=${value(host)};window.__ORQELLA_MODULE_PROTOCOL=${value(protocol)};</script><script src="/module-bridge.js"></script>`;
      withBase = /<head(\s[^>]*)?>/i.test(withBase)
        ? withBase.replace(/<head(\s[^>]*)?>/i, (match) => `${match}${marker}`)
        : `${marker}${withBase}`;
    }
    return `<!doctype html>\n${withBase}`;
  }

  function closeModuleBroker(surface, id) {
    const key = frameKey(surface, id);
    const entry = state.moduleBrokers?.get(key);
    if (!entry) return;
    entry.closed = true;
    for (const socket of entry.sockets?.values() || []) {
      try { socket.close(); } catch (_) {}
    }
    try { entry.port.close(); } catch (_) {}
    state.moduleBrokers.delete(key);
  }

  function frameKey(surface, id) {
    return `${surface}:${id}`;
  }

  function newFrameNonce() {
    const bytes = new Uint8Array(16);
    if (window.crypto?.getRandomValues) {
      window.crypto.getRandomValues(bytes);
    } else {
      for (let index = 0; index < bytes.length; index += 1) {
        bytes[index] = Math.floor(Math.random() * 256);
      }
    }
    return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
  }

  function frameHash(nonce, wsToken = "") {
    const frame = `#__orqella_frame=${encodeURIComponent(nonce)}`;
    return wsToken
      ? `${frame}&__orqella_ws=${encodeURIComponent(wsToken)}`
      : frame;
  }

  function setFrameNonce(frame, surface, id) {
    if (frame.dataset.frameId) {
      const previousSurface = frame.dataset.frameSurface || surface;
      const previousId = frame.dataset.frameId;
      closeModuleBroker(previousSurface, previousId);
      state.readyFrames.delete(frameKey(previousSurface, previousId));
    }
    closeModuleBroker(surface, id);
    const nonce = newFrameNonce();
    frame.dataset.frameNonce = nonce;
    frame.dataset.frameSurface = surface;
    frame.dataset.frameId = id;
    // A document change invalidates readiness and the private context port.
    // Ping the replacement document for a fresh frame-ready instead of
    // assuming the previous document still owns the iframe.
    if (!frame.dataset.frameGuard) {
      frame.dataset.frameGuard = "1";
      frame.addEventListener("load", () => {
        const surface = frame.dataset.frameSurface || "";
        const id = frame.dataset.frameId || "";
        try {
          frame.contentWindow?.postMessage(
            { type: "orqella:ping", nonce: frame.dataset.frameNonce || "" },
            frameTargetOrigin(frame, surface, id),
          );
        } catch (_) {}
      });
    }
    state.readyFrames.delete(frameKey(surface, id));
    return nonce;
  }

  function frameNonceMatches(frame, surface, id, nonce) {
    return Boolean(frame?.dataset.frameNonce) && frame.dataset.frameNonce === nonce;
  }

  function moduleContext(id, surface) {
    const module = state.modules.find((entry) => entry.id === id) || null;
    const remote = !!module?.remote_node;
    const isolated = Boolean(moduleOriginFor(module));
    const selectedTheme = state.info?.themes?.find((theme) => theme.id === state.info?.config?.theme)
      || state.info?.themes?.[0]
      || { id: "nocturne", color_scheme: "dark" };
    // Isolated module origins never receive the module WebSocket token in
    // context; the broker injects it shell-side. Legacy opaque frames still
    // need it for their native WebSocket wrapper.
    const moduleView = isolated && module
      ? { ...module, ws_token: undefined }
      : module;
    const desktopShell = Boolean(
      window.__ORQELLA_NATIVE_TOKEN
      || (typeof document !== "undefined"
        && typeof document.getElementById === "function"
        && document.getElementById("__orqella_native_marker")),
    );
    const client = desktopShell ? "desktop" : (window.OrqellaNative ? "mobile" : "browser");
    return {
      module: moduleView,
      node: remote ? { id: "local", name: currentNode().name, remote: true } : currentNode(),
      nodes: state.nodes,
      config: module?.config || {},
      ws_token: isolated ? "" : (module?.ws_token || ""),
      surface,
      client,
      theme: selectedTheme.color_scheme || "dark",
      theme_id: selectedTheme.id,
      origin: location.origin,
    };
  }

  function sendContextTo(frame, id, surface) {
    if (!frame?.contentWindow || !state.readyFrames.has(frameKey(surface, id))) return;
    const key = frameKey(surface, id);
    const nonce = frame.dataset.frameNonce || "";
    let entry = state.framePorts?.get(key);
    if (!entry || entry.nonce !== nonce) {
      if (entry) entry.port.close();
      const channel = new MessageChannel();
      entry = { nonce, port: channel.port1 };
      state.framePorts?.set(key, entry);
      entry.port.onmessage = (event) => {
        state.frameMessage?.(frame, surface, id, event.data, entry.port);
      };
      // The window message carries no token. The private context, including
      // ws_token, only travels over the transferred port so a document that
      // navigates the iframe after the handshake cannot receive it.
      const publicContext = { ...moduleContext(id, surface), ws_token: "" };
      frame.contentWindow.postMessage(
        { type: "orqella:init", context: publicContext },
        frameTargetOrigin(frame, surface, id),
        [channel.port2],
      );
    }
    entry.port.postMessage({ type: "orqella:context", context: moduleContext(id, surface) });
  }

  function sendContext() {
    const frame = $("moduleFrame");
    if (!frame.contentWindow || !state.module) return;
    sendContextTo(frame, state.module, "page");
  }

  function sendOverviewContext(id) {
    const frame = state.overviewFrames.get(id);
    if (!frame) return;
    sendContextTo(frame, id, "overview");
  }

  function sendSettingsContext(id) {
    const frame = state.settingsFrames.get(id);
    if (!frame) return;
    sendContextTo(frame, id, "settings");
  }

  function sendThemeContext() {
    if (state.module) sendContextTo($("moduleFrame"), state.module, "page");
    for (const [id, frame] of state.overviewFrames) sendContextTo(frame, id, "overview");
    for (const [id, frame] of state.settingsFrames) sendContextTo(frame, id, "settings");
  }

  function handleModuleBootstrap(target, message, port) {
    if (!port) return;
    const module = moduleById(target?.id || "");
    const nonce = target?.nonce || "";
    if (!module
      || !message
      || message.module !== target.id
      || message.surface !== target.surface
      || message.nonce !== nonce
      || !moduleOriginFor(module)) {
      try { port.postMessage({ type: "orqella:module-error", error: "module origin is not available" }); } catch (_) {}
      try { port.close(); } catch (_) {}
      return;
    }
    const load = message.inline === true
      ? bundleModuleDocument(module, target.surface, message.path || "")
      : fetchModuleDocument(module, target.surface, message.path || "");
    load
      .then((html) => {
        // Do not close immediately after postMessage. Firefox can discard a
        // queued message when the sending port closes in the same task.
        port.postMessage({ type: "orqella:module-document", html });
      })
      .catch((error) => {
        try {
          port.postMessage({ type: "orqella:module-error", error: String(error?.message || error) });
        } catch (_) {}
      });
  }

  function handleModuleBroker(target, message, port) {
    if (!port) return;
    const module = moduleById(target?.id || "");
    if (!module
      || !message
      || message.module !== target.id
      || message.nonce !== (target.nonce || "")
      || !moduleOriginFor(module)) {
      try { port.close(); } catch (_) {}
      return;
    }
    closeModuleBroker(target.surface, target.id);
    const entry = {
      module,
      surface: target.surface,
      frame: target.frame,
      nonce: target.nonce,
      port,
      sockets: new Map(),
    };
    state.moduleBrokers.set(frameKey(target.surface, target.id), entry);
    port.onmessage = (event) => { handleBrokerMessage(entry, event.data); };
    port.start?.();
  }

  function base64FromBytes(view) {
    let text = "";
    for (let index = 0; index < view.length; index += 0x8000) {
      text += String.fromCharCode(...view.subarray(index, index + 0x8000));
    }
    return btoa(text);
  }

  function bytesFromBase64(value) {
    const text = atob(value || "");
    const out = new Uint8Array(text.length);
    for (let index = 0; index < text.length; index += 1) out[index] = text.charCodeAt(index);
    return out;
  }

  function brokerHeaders(headers) {
    const safe = new Set([
      "accept",
      "accept-language",
      "content-type",
      "if-modified-since",
      "if-none-match",
      "range",
    ]);
    const out = {};
    for (const [name, value] of Object.entries(headers || {})) {
      if (safe.has(name.toLowerCase())) out[name] = String(value);
    }
    return out;
  }

  function brokerResponseHeaders(headers) {
    const out = {};
    for (const [name, value] of headers.entries()) {
      const lower = name.toLowerCase();
      if ([
        "connection",
        "content-encoding",
        "content-length",
        "content-security-policy",
        "keep-alive",
        "location",
        "set-cookie",
        "transfer-encoding",
      ].includes(lower)) continue;
      out[name] = value;
    }
    return out;
  }

  async function handleBrokerHttp(entry, message) {
    const id = message.id;
    const target = ModuleOrigins
      ? ModuleOrigins.brokerTargetPath(entry.module, message.path || "")
      : "";
    if (!target) {
      entry.port.postMessage({ type: "http.response", id, status: 403, headers: {}, body: null });
      return;
    }
    const method = String(message.method || "GET").toUpperCase();
    if (!["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"].includes(method)) {
      entry.port.postMessage({ type: "http.response", id, status: 405, headers: {}, body: null });
      return;
    }
    let body;
    if (!["GET", "HEAD"].includes(method) && message.body) {
      const view = message.body instanceof ArrayBuffer
        ? new Uint8Array(message.body)
        : new Uint8Array(message.body);
      if (view.byteLength > 32 * 1024 * 1024) {
        entry.port.postMessage({ type: "http.response", id, status: 413, headers: {}, body: null });
        return;
      }
      body = view;
    }
    try {
      const response = await fetch(target, {
        method,
        headers: brokerHeaders(message.headers),
        body,
        credentials: "same-origin",
        cache: "no-store",
        // Never let a module route redirect the shell's authenticated fetch
        // into /api, another module, or an app surface.
        redirect: "error",
      });
      const declared = Number(response.headers.get("content-length") || 0);
      if (declared > 32 * 1024 * 1024) {
        entry.port.postMessage({ type: "http.response", id, status: 413, headers: {}, body: null });
        return;
      }
      const buffer = method === "HEAD" ? null : await response.arrayBuffer();
      if (buffer && buffer.byteLength > 32 * 1024 * 1024) {
        entry.port.postMessage({ type: "http.response", id, status: 413, headers: {}, body: null });
        return;
      }
      if (entry.closed) return;
      entry.port.postMessage({
        type: "http.response",
        id,
        status: response.status,
        headers: brokerResponseHeaders(response.headers),
        body: buffer,
      });
    } catch (error) {
      if (entry.closed) return;
      entry.port.postMessage({
        type: "http.response",
        id,
        status: 502,
        headers: {},
        body: new TextEncoder().encode(String(error?.message || error)).buffer,
      });
    }
  }

  function openBrokerSocket(entry, message) {
    const id = String(message.id || "");
    const target = ModuleOrigins
      ? ModuleOrigins.brokerWsTargetPath(entry.module, message.path || "")
      : "";
    if (!id || !target) {
      entry.port.postMessage({ type: "ws.event", id, event: "error" });
      return;
    }
    let url;
    try {
      url = new URL(target, location.href);
      url.protocol = location.protocol === "https:" ? "wss:" : "ws:";
      const token = entry.module.ws_token || "";
      if (token) url.searchParams.set("__orqella_ws", token);
    } catch (_) {
      entry.port.postMessage({ type: "ws.event", id, event: "error" });
      return;
    }
    const existing = entry.sockets.get(id);
    if (existing) {
      entry.sockets.delete(id);
      try { existing.close(1000, "replaced"); } catch (_) {}
    }
    if (entry.sockets.size >= 32) {
      entry.port.postMessage({ type: "ws.event", id, event: "error" });
      return;
    }
    let socket;
    try {
      const protocols = Array.isArray(message.protocols) && message.protocols.length
        ? message.protocols
        : undefined;
      socket = protocols ? new WebSocket(url.toString(), protocols) : new WebSocket(url.toString());
    } catch (_) {
      entry.port.postMessage({ type: "ws.event", id, event: "error" });
      return;
    }
    socket.binaryType = "arraybuffer";
    entry.sockets.set(id, socket);
    socket.onopen = () => {
      if (entry.closed) return;
      entry.port.postMessage({ type: "ws.event", id, event: "open" });
    };
    socket.onmessage = (event) => {
      if (entry.closed) return;
      if (typeof event.data === "string") {
        entry.port.postMessage({ type: "ws.event", id, event: "message", kind: "text", data: event.data });
      } else if (event.data instanceof ArrayBuffer) {
        entry.port.postMessage({
          type: "ws.event",
          id,
          event: "message",
          kind: "binary",
          data: base64FromBytes(new Uint8Array(event.data)),
        });
      }
    };
    socket.onerror = () => {
      if (entry.closed) return;
      entry.port.postMessage({ type: "ws.event", id, event: "error" });
    };
    socket.onclose = (event) => {
      if (entry.sockets.get(id) !== socket) return;
      entry.sockets.delete(id);
      if (entry.closed) return;
      entry.port.postMessage({
        type: "ws.event",
        id,
        event: "close",
        code: event.code || 1000,
        reason: event.reason || "",
        clean: event.wasClean !== false,
      });
    };
  }

  async function handleBrokerBundle(entry, message) {
    const id = String(message.id || "");
    try {
      const target = ModuleOrigins
        ? ModuleOrigins.brokerTargetPath(entry.module, message.path || "")
        : "";
      if (!target || !/\.html?($|\?)/i.test(target)) {
        throw new Error("nested module document is not allowed");
      }
      const idPart = encodeURIComponent(entry.module.id);
      const localPrefix = `/m/${idPart}`;
      const remotePrefix = entry.module.remote_node
        ? `/n/${encodeURIComponent(entry.module.remote_node)}/m/${idPart}`
        : "";
      let inner = "";
      if (remotePrefix && target.startsWith(remotePrefix)) inner = target.slice(remotePrefix.length);
      else if (target.startsWith(localPrefix)) inner = target.slice(localPrefix.length);
      else throw new Error("nested module document is outside this module");
      if (!inner.startsWith("/")) inner = `/${inner}`;
      const html = await bundleModuleDocument(entry.module, "page", inner, {
        nested: true,
        urlPath: `${localPrefix}${inner}`,
      });
      if (entry.closed) return;
      entry.port.postMessage({ type: "bundle.response", id, html });
    } catch (error) {
      if (entry.closed) return;
      entry.port.postMessage({
        type: "bundle.response",
        id,
        error: String(error?.message || error),
      });
    }
  }

  function handleBrokerMessage(entry, message) {
    if (!entry || entry.closed || !message || typeof message !== "object") return;
    if (message.type === "bundle.request") {
      handleBrokerBundle(entry, message);
      return;
    }
    if (message.type === "http.request") {
      handleBrokerHttp(entry, message).catch((error) => {
        if (entry.closed) return;
        try {
          entry.port.postMessage({
            type: "http.response",
            id: message.id,
            status: 502,
            headers: {},
            body: new TextEncoder().encode(String(error?.message || error)).buffer,
          });
        } catch (_) {}
      });
      return;
    }
    if (message.type === "ws.open") {
      openBrokerSocket(entry, message);
      return;
    }
    if (message.type === "ws.send") {
      const socket = entry.sockets.get(String(message.id || ""));
      if (!socket || socket.readyState !== 1) return;
      try {
        if (message.kind === "text") socket.send(String(message.data || ""));
        else socket.send(bytesFromBase64(message.data));
      } catch (_) {}
      return;
    }
    if (message.type === "ws.close") {
      const id = String(message.id || "");
      const socket = entry.sockets.get(id);
      if (!socket) return;
      const requested = Number(message.code || 1000);
      const code = (requested >= 1000
        && requested <= 1015
        && ![1004, 1005, 1006].includes(requested))
        || (requested >= 3000 && requested <= 4999)
        ? requested
        : 1000;
      const reason = String(message.reason || "").slice(0, 120);
      try { socket.close(code, reason); } catch (_) { entry.sockets.delete(id); }
    }
  }

  async function rpc(module, method, params) {
    const installed = state.modules.find((entry) => entry.id === module);
    const remote = installed?.remote_node;
    const endpoint = remote
      ? `/api/v1/nodes/${encodeURIComponent(remote)}/modules/${encodeURIComponent(module)}/rpc`
      : `/api/v1/modules/${encodeURIComponent(module)}/rpc`;
    return api(endpoint, {
      method: "POST",
      body: JSON.stringify({ method, params }),
    });
  }

  function waitForAppFrame() {
    return new Promise((resolve) => {
      const frame = $("appFrame");
      let done = false;
      const finish = () => { if (done) return; done = true; frame.removeEventListener("load", finish); setTimeout(resolve, 120); };
      frame.addEventListener("load", finish);
      setTimeout(finish, 7000);
    });
  }

  function appPayloadForSelectedNode(payload) {
    if (!payload || !payload.mount) return payload;
    let result = payload;
    if (state.node !== "local" && payload.node === "local") {
      const origin = new URL(state.info?.node?.origin || location.origin);
      const host = `${payload.mount}.${state.node}.${origin.hostname}`;
      const authority = `${host}${origin.port ? `:${origin.port}` : ""}`;
      result = { ...payload, node: state.node, host, url: `${origin.protocol}//${authority}/` };
    }
    // Some app routes encode their origin in the path (OpenCode uses
    // /server/<base64url(origin)>/session/<id>). Keep the key aligned with the
    // app URL the shell is about to load, including peer-host rewrites.
    const appUrl = typeof result.url === "string" && /^https?:\/\//.test(result.url) ? result.url : "";
    if (appUrl) {
      let path = result.path || "";
      const encoded = path.match(/^\/server\/[^/]+\/session\/(.+)$/);
      if (encoded) {
        const key = btoa(appUrl.replace(/\/$/, "")).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
        result = { ...result, path: `/server/${key}/session/${encoded[1]}` };
      }
    }
    return result;
  }

  // Stop a full app when the shell is no longer displaying it.
  //
  // The app frame is kept mounted while it is visible so switching between an
  // app and its in-app routes stays fast. Once the user goes back to the
  // dashboard or a module, however, the hidden document must be unloaded:
  // otherwise its timers, WebSockets, media, and animations keep running in a
  // webview that is merely hidden. On WebKitGTK that can keep a core busy and
  // eventually abort the web process.
  function unloadAppFrame() {
    const frame = $("appFrame");
    if (!frame) return;
    const src = frame.getAttribute("src") || "";
    if (!src || src === "about:blank") return;
    frame.removeAttribute("allow");
    frame.dataset.appTitle = "";
    frame.src = "about:blank";
  }

  // Start a prepared module download from the shell. The URL is minted by the
  // daemon and returns Content-Disposition; the hidden anchor keeps the sheet
  // from navigating away if the ticket expired before the browser fetched it.
  function triggerDownload(result) {
    if (!result || typeof result.url !== "string" || !result.url.startsWith("/")) {
      return false;
    }
    // Only the download route the daemon mints is eligible. A peer or module
    // cannot turn a prepared download into an arbitrary shell navigation.
    if (!/^\/api\/v1\/(?:nodes\/[^/]+\/)?downloads\/[a-f0-9]{32}(?:\/|$)/.test(result.url)) {
      return false;
    }
    // Navigate a hidden child frame rather than the shell. Browsers save
    // `Content-Disposition: attachment` responses, while a WebView without a
    // download handler (the iOS and Android shells) loads the response inside
    // the hidden frame instead of replacing the dashboard.
    const desktop = Boolean(
      window.__ORQELLA_NATIVE_TOKEN
      || (typeof document.getElementById === "function"
        && document.getElementById("__orqella_native_marker")),
    );
    let target = "";
    if (!desktop) {
      const frame = document.createElement("iframe");
      frame.name = `orqella-download-${Date.now()}-${Math.random().toString(16).slice(2)}`;
      frame.hidden = true;
      frame.tabIndex = -1;
      frame.setAttribute("aria-hidden", "true");
      frame.style.display = "none";
      document.body.appendChild(frame);
      target = frame.name;
      setTimeout(() => frame.remove(), 30 * 60 * 1000);
    }
    const anchor = document.createElement("a");
    anchor.href = result.url;
    if (target) anchor.target = target;
    anchor.style.display = "none";
    document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
    return true;
  }

  function unloadModuleFrame() {
    if (typeof document !== "undefined"
      && document.documentElement.classList.contains("shell-fullscreen")) {
      document.documentElement.classList.remove("shell-fullscreen");
      if (typeof window.__ORQELLA_NATIVE_FULLSCREEN === "function") {
        try {
          const result = window.__ORQELLA_NATIVE_FULLSCREEN(false);
          if (result && typeof result.catch === "function") result.catch(() => {});
        } catch (_) {}
      }
    }
    const frame = $("moduleFrame");
    if (!frame) return;
    const src = frame.getAttribute("src") || "";
    if (!src || src === "about:blank") return;
    const surface = frame.dataset.frameSurface || "page";
    const id = frame.dataset.frameId || "";
    if (id) closeModuleBroker(surface, id);
    state.readyFrames?.delete?.(frameKey(surface, id));
    frame.dataset.module = "";
    frame.dataset.frameId = "";
    frame.dataset.frameSurface = "";
    frame.removeAttribute("allow");
    frame.src = "about:blank";
  }

  async function openApp(payload) {
    // Native clients can place full apps on a transport-owned origin. The
    // resolver is optional, so browsers keep the canonical host behavior.
    const hasOriginResolver = typeof window.__ORQELLA_APP_ORIGIN_RESOLVER === "function";
    let resolvedBase = "";
    if (hasOriginResolver) {
      try {
        const value = await window.__ORQELLA_APP_ORIGIN_RESOLVER(payload);
        if (value) {
          const parsed = new URL(value);
          parsed.pathname = "/";
          resolvedBase = parsed.toString();
        }
      } catch (error) {
        console.warn("Orqella app origin resolver failed", error);
      }
    }
    // A browser has no resolver. A native shell that has one must never fall
    // back to the shell origin or a hub URL: both share the shell cookie jar
    // and defeat app isolation (and hub hostnames do not resolve on a phone).
    const nativeClient = Boolean(
      window.__ORQELLA_NATIVE_TOKEN
      || hasOriginResolver
      || document.getElementById("__orqella_native_marker"),
    );
    if (nativeClient) {
      if (!resolvedBase) {
        throw new Error("Orqella could not resolve an isolated app origin for this app.");
      }
      if (new URL(resolvedBase).origin === location.origin) {
        throw new Error("Orqella refused to open an app on the shell origin.");
      }
    }
    const baseUrl = resolvedBase || (payload.host
      ? `${location.protocol}//${payload.host}:${location.port}/`
      : new URL(payload.url, location.origin).toString());
    let path = typeof payload.path === "string" ? payload.path : "";
    // OpenCode encodes the app origin in the route as the server key. The
    // key must follow the origin the app is actually loaded from: a native
    // client uses its isolated loopback origin, not the hub's canonical host.
    if (path.startsWith("/") && !path.startsWith("//")) {
      const encoded = path.match(/^\/server\/[^/]+\/session\/(.+)$/);
      if (encoded) {
        try {
          const key = btoa(new URL(baseUrl).origin)
            .replace(/\+/g, "-")
            .replace(/\//g, "_")
            .replace(/=+$/, "");
          path = `/server/${key}/session/${encoded[1]}`;
        } catch (_) {}
      }
    }
    const tunnelToken = (() => {
      try { return new URL(baseUrl).searchParams.get("__orqella_tunnel") || ""; } catch (_) { return ""; }
    })();
    let appUrl = baseUrl;
    if (path.startsWith("/") && !path.startsWith("//")) {
      try {
        const target = new URL(path, baseUrl);
        if (tunnelToken) target.searchParams.set("__orqella_tunnel", tunnelToken);
        appUrl = target.toString();
      } catch {}
    }
    // Same-origin app frames still use the browser transport service worker.
    // Keep their requests bound to this tab; dedicated app hosts do not pass
    // through the worker and need no transport id.
    try {
      const transport = new URLSearchParams(location.search).get("__orqella_transport");
      const target = new URL(appUrl);
      if (transport && target.origin === location.origin) {
        target.searchParams.set("__orqella_transport", transport);
        appUrl = target.toString();
      }
    } catch (_) {}
    payload = { ...payload, url: appUrl };
    // Mobile shells can present full apps in a top-level native WebView.
    // Keeping the app out of an iframe preserves first-party cookies and
    // avoids frame-ancestors restrictions.
    if (typeof window.__ORQELLA_NATIVE_APP_OPEN === "function") {
      try {
        let handoffUrl = "";
        if (
          typeof payload.handoff === "string"
          && payload.handoff.startsWith("/")
          && !payload.handoff.startsWith("//")
        ) {
          try {
            const target = new URL(payload.handoff, baseUrl);
            if (tunnelToken) target.searchParams.set("__orqella_tunnel", tunnelToken);
            handoffUrl = target.toString();
          } catch (_) {}
        }
        const handled = await window.__ORQELLA_NATIVE_APP_OPEN({
          url: appUrl,
          handoff: handoffUrl,
          title: payload.title || payload.mount || "Application",
        });
        if (handled !== false) return;
      } catch (error) {
        console.warn("Orqella native app opener failed", error);
      }
    }
    state.app = payload;
    // The module page is hidden behind the app. Unload it so its timers,
    // polling, and web sockets stop while the app is in front; re-entering the
    // module loads a fresh document and repeats its launch flow.
    const hiddenModule = state.module;
    unloadModuleFrame();
    if (hiddenModule) closeModuleBroker("page", hiddenModule);
    const appLabel = payload.title || payload.mount || "Application";
    const frame = $("appFrame");
    // Delegate media only to the app's resolved origin. A frame that
    // navigates somewhere else does not inherit these capabilities.
    try {
      const appOrigin = new URL(appUrl).origin;
      const features = ["fullscreen"];
      if (appOrigin !== location.origin) {
        for (const feature of [
          "microphone",
          "camera",
          "display-capture",
          "clipboard-read",
          "clipboard-write",
        ]) {
          features.push(`${feature} ${appOrigin}`);
        }
      }
      frame.setAttribute("allow", features.join("; "));
    } catch (_) {
      frame.setAttribute("allow", "fullscreen");
    }
    frame.dataset.appTitle = appLabel;
    $("appLoadingText").textContent = `Opening ${appLabel}…`;
    $("appLoading").hidden = false;
    frame.classList.add("app-frame-loading");
    $("appSurface").hidden = false;
    $("coreView").hidden = true;
    $("moduleHost").hidden = true;
    const loadFrame = async (url) => {
      const loaded = waitForAppFrame();
      frame.src = url;
      await loaded;
    };
    const loadHandoff = (url) => new Promise((resolve) => {
      const hidden = document.createElement("iframe");
      let done = false;
      const finish = () => {
        if (done) return;
        done = true;
        setTimeout(() => { hidden.remove(); resolve(); }, 120);
      };
      hidden.tabIndex = -1;
      hidden.setAttribute("aria-hidden", "true");
      hidden.style.cssText = "position:absolute;width:1px;height:1px;opacity:0;pointer-events:none;border:0";
      hidden.addEventListener("load", finish, { once: true });
      hidden.src = url;
      $("appSurface").append(hidden);
      setTimeout(finish, 5000);
    });
    try {
      if (typeof payload.handoff === "string" && payload.handoff.startsWith("/") && !payload.handoff.startsWith("//")) {
        try { await loadHandoff(new URL(payload.handoff, baseUrl).toString()); } catch {}
      }
      await loadFrame(appUrl);
    } finally {
      $("appLoading").hidden = true;
      frame.classList.remove("app-frame-loading");
    }
  }

  function recorderMime() {
    if (!window.MediaRecorder) return "";
    if (typeof MediaRecorder.isTypeSupported !== "function") return "";
    // WebKit records audio/mp4 reliably and only gained audio-only WebM in
    // Safari 18.4. Chromium and Firefox skip the MP4 entries and use WebM.
    const types = [
      "audio/mp4",
      "audio/mp4;codecs=mp4a.40.2",
      "audio/webm;codecs=opus",
      "audio/webm",
      "audio/ogg;codecs=opus",
      "audio/ogg",
    ];
    for (const type of types) {
      try {
        if (MediaRecorder.isTypeSupported(type)) return type;
      } catch (_) {}
    }
    return "";
  }

  function blobBase64(blob) {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(String(reader.result || "").split(",", 2)[1] || "");
      reader.onerror = () => reject(reader.error || new Error("could not read audio"));
      reader.readAsDataURL(blob);
    });
  }

  function mediaTimeout(ms) {
    return new Promise((resolve) => setTimeout(resolve, ms));
  }

  async function startModuleRecording(moduleId) {
    const module = state.modules.find((entry) => entry.id === moduleId);
    if (!module) throw new Error("module not found");
    if (!module.granted_permissions?.includes("media.record")) {
      throw new Error("microphone permission has not been granted");
    }
    if (state.recordings.has(moduleId)) throw new Error("microphone is already recording");
    if (!window.isSecureContext) {
      throw new Error("Microphone access requires HTTPS or localhost.");
    }
    if (!navigator.mediaDevices?.getUserMedia || !window.MediaRecorder) {
      throw new Error("Microphone recording is not available in this browser.");
    }
    // A dismissed WKWebView permission prompt can leave getUserMedia pending
    // forever. Race it so the module can recover instead of waiting silently.
    const pending = navigator.mediaDevices.getUserMedia({
      audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true },
    });
    let stream;
    try {
      stream = await Promise.race([
        pending,
        mediaTimeout(30000).then(() => {
          throw new Error("Microphone permission did not respond.");
        }),
      ]);
    } catch (error) {
      // If the late stream still arrives, release the microphone immediately.
      pending
        .then((late) => late.getTracks().forEach((track) => track.stop()))
        .catch(() => {});
      throw error;
    }
    if (!stream.getAudioTracks().length) {
      stream.getTracks().forEach((track) => track.stop());
      throw new Error("No microphone was available.");
    }
    const type = recorderMime();
    let recorder;
    try {
      recorder = type ? new MediaRecorder(stream, { mimeType: type }) : new MediaRecorder(stream);
    } catch (_) {
      try {
        recorder = new MediaRecorder(stream);
      } catch (error) {
        stream.getTracks().forEach((track) => track.stop());
        throw error;
      }
    }
    const entry = { stream, recorder, chunks: [], mime: recorder.mimeType || type || "audio/webm", error: null };
    recorder.ondataavailable = (event) => { if (event.data?.size) entry.chunks.push(event.data); };
    recorder.addEventListener("error", (event) => {
      entry.error = event.error || new Error("microphone recording failed");
    });
    try {
      // A timeslice gives us data before stop; some WebKit versions drop the
      // final stop event for short audio-only recordings.
      recorder.start(500);
    } catch (_) {
      try { recorder.start(); } catch (error) {
        stream.getTracks().forEach((track) => track.stop());
        throw error;
      }
    }
    state.recordings.set(moduleId, entry);
    return { ok: true };
  }

  function stopAllRecordings() {
    for (const entry of state.recordings.values()) {
      try { entry.recorder.stop(); } catch {}
      entry.stream.getTracks().forEach((track) => track.stop());
      entry.chunks.length = 0;
    }
    state.recordings.clear();
  }

  function stopModuleRecording(moduleId) {
    const entry = state.recordings.get(moduleId);
    if (!entry) throw new Error("module is not recording");
    return new Promise((resolve, reject) => {
      let settled = false;
      let timer = 0;
      const finish = async (error) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        try {
          entry.stream.getTracks().forEach((track) => track.stop());
          if (state.recordings.get(moduleId) === entry) state.recordings.delete(moduleId);
          if (error) {
            reject(error);
            return;
          }
          if (entry.error) {
            reject(entry.error);
            return;
          }
          const blob = new Blob(entry.chunks, { type: entry.mime });
          resolve({ audio: await blobBase64(blob), mime: entry.mime, size: blob.size });
        } catch (next) {
          reject(next);
        }
      };
      entry.recorder.addEventListener("stop", () => finish(), { once: true });
      entry.recorder.addEventListener("error", (event) => {
        finish(event.error || new Error("microphone recording failed"));
      }, { once: true });
      // WebKit occasionally never fires stop for a short audio clip. Flush
      // what we have and resolve rather than leaving the module on
      // "Thinking…" forever.
      timer = setTimeout(() => {
        try {
          if (entry.recorder.state === "recording") entry.recorder.requestData?.();
        } catch (_) {}
        setTimeout(() => finish(), 1000);
      }, 3000);
      try {
        if (entry.recorder.state === "inactive") finish();
        else entry.recorder.stop();
      } catch (error) {
        finish(error);
      }
    });
  }

  function frameTarget(source) {
    if (source === $("moduleFrame").contentWindow && state.module) {
      return {
        id: state.module,
        surface: "page",
        nonce: $("moduleFrame").dataset.frameNonce || "",
        frame: $("moduleFrame"),
      };
    }
    for (const [id, frame] of state.overviewFrames) {
      if (frame.contentWindow === source) {
        return { id, surface: "overview", nonce: frame.dataset.frameNonce || "", frame };
      }
    }
    for (const [id, frame] of state.settingsFrames) {
      if (frame.contentWindow === source) {
        return { id, surface: "settings", nonce: frame.dataset.frameNonce || "", frame };
      }
    }
    return null;
  }

  global.OrqellaFrames = {
    install,
    frameKey,
    newFrameNonce,
    frameHash,
    setFrameNonce,
    frameNonceMatches,
    moduleOriginFor,
    moduleFrameSrc,
    moduleFrameSandbox,
    moduleUsable,
    cleanModuleInnerPath,
    moduleMessageAllowed,
    configureModuleFrame,
    handleModuleBootstrap,
    handleModuleBroker,
    closeModuleBroker,
    moduleContext,
    sendContextTo,
    sendContext,
    sendOverviewContext,
    sendSettingsContext,
    sendThemeContext,
    rpc,
    waitForAppFrame,
    appPayloadForSelectedNode,
    openApp,
    triggerDownload,
    unloadAppFrame,
    unloadModuleFrame,
    recorderMime,
    blobBase64,
    startModuleRecording,
    stopAllRecordings,
    stopModuleRecording,
    frameTarget,
  };
})(typeof window !== "undefined" ? window : globalThis);
