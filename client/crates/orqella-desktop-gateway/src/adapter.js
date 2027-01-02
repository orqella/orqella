// Loaded synchronously before the daemon controller or bundle entry point.
(() => {
  "use strict";
  if (window !== window.top || window.OrqellaClient) return;
  const nativeToken = "__NATIVE_TOKEN__";
  const leases = new Map();
  const frames = new Map();
  let retired = false;
  let generation = 0;
  const post = (path, body, signal) => fetch(path, {
    method: "POST", redirect: "error", cache: "no-store", signal,
    headers: { "Content-Type": "application/json", "X-Orqella-Native": nativeToken },
    body: JSON.stringify(body),
  });
  const windowCommand = (body, signal) => post("/__orqella/native/app-view", body, signal);
  const rememberedCommand = (body, signal) => post("/__orqella/native/remembered-modules", body, signal);
  const windows = new Map();
  let watching;
  function closeWindows() {
    for (const entry of windows.values()) entry.cancel();
  }
  function leaveLauncher() {
    retired = true;
    generation++;
    for (const entry of windows.values()) {
      if (!entry.accepted) entry.cancel();
    }
  }
  const identifier = v => typeof v === "string" && /^[A-Za-z0-9][A-Za-z0-9_.-]{0,95}$/.test(v);
  const digest = v => typeof v === "string" && /^[a-f0-9]{64}$/.test(v);
  async function destinationKey(destination, signal) {
    const started = generation;
    const { hub, node, machine, mount, host, binding } = destination || {};
    if (![hub, node, machine].every(identifier) || hub === "local" || machine === "local" ||
        typeof mount !== "string" || !/^[A-Za-z0-9_-]{1,96}$/.test(mount) || !digest(binding) ||
        typeof host !== "string" || host.length > 253 ||
        !/^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)+$/.test(host) ||
        (node === "local" ? machine !== hub : machine !== node)) throw new Error("Invalid app destination");
    const active = AbortSignal.any([signal, AbortSignal.timeout(3000)].filter(Boolean));
    function current() {
      active.throwIfAborted();
      if (retired || started !== generation) throw new Error("Dashboard disconnected");
    }
    async function read(path, headers) {
      current();
      const response = await fetch(path, { signal: active, headers, redirect: "error", cache: "no-store" });
      if (!response.ok) throw new Error("App destination unavailable");
      const result = await response.json();
      current();
      return result;
    }
    const session = await read("/__orqella/session", { "X-Orqella": "1" });
    if (session.privileged !== true || session.dashboard === false || session.reconnect_required ||
        !digest(session.session_revision)) throw new Error("Dashboard locked");
    const info = await read("/api/v1/info", {
      "X-Orqella": "1", "X-Orqella-Session-Revision": session.session_revision,
    });
    if (info.config?.machine_id !== hub) throw new Error("App computer changed");
    // This key contains comparisons only, never a URL, cookie or grant.
    const key = JSON.stringify(["app-v1", hub, node, mount, machine, binding, host, session.session_revision]);
    if (key.length > 1024) throw new Error("Invalid app destination");
    return key;
  }
  async function watchWindows() {
    const document = crypto.randomUUID();
    const response = await windowCommand({ action: "watch", document });
    if (!response.ok) throw new Error("Application windows unavailable.");
    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    async function line() {
      while (!buffer.includes("\n")) {
        const { done, value } = await reader.read();
        if (done) throw new Error("Application session ended.");
        buffer += decoder.decode(value, { stream: true });
      }
      const end = buffer.indexOf("\n");
      const result = buffer.slice(0, end);
      buffer = buffer.slice(end + 1);
      return result;
    }
    if (await line() !== "ready") throw new Error("Application session unavailable.");
    (async () => {
      for (;;) windows.get(await line())?.finish();
    })().catch(() => {
      watching = undefined;
      for (const [id, entry] of windows) {
        // Losing observation is not evidence that an accepted app closed.
        // A later root activation can focus it through the native owner.
        if (entry.accepted) windows.delete(id);
        else entry.cancel();
      }
    });
    return document;
  }
  async function openApp({ url, handoff, destination }, signal, onClose, confirmHandoff) {
    const started = generation;
    signal.throwIfAborted();
    if (retired) throw new Error("Dashboard disconnected");
    const origin = new URL(url).origin;
    const lease = leases.get(origin);
    if (!lease || (handoff && new URL(handoff).origin !== origin)) return false;
    let key = null;
    if (destination !== undefined) {
      if (destination?.node !== lease.node || destination?.mount !== lease.mount ||
          destination?.host !== lease.host) return false;
      key = await destinationKey(destination, signal);
      signal.throwIfAborted();
      if (retired || started !== generation) throw new Error("Dashboard disconnected");
    }
    const document = await (watching ??= watchWindows().catch(error => {
      watching = undefined;
      throw error;
    }));
    signal.throwIfAborted();
    if (retired || started !== generation) throw new Error("Dashboard disconnected");
    const id = crypto.randomUUID();
    const cancel = () => {
      signal.removeEventListener("abort", cancel);
      if (!windows.delete(id)) return;
      windowCommand({ action: "close", id }).catch(() => {});
    };
    const entry = { id, cancel, finish() {
      signal.removeEventListener("abort", cancel);
      if (windows.delete(id)) entry.closed?.();
    } };
    windows.set(id, entry);
    signal.addEventListener("abort", cancel, { once: true });
    try {
      const response = await windowCommand({ action: "open", document, id, url, handoff: handoff || null, destination: key }, signal);
      if (!response.ok) return false;
      if (!windows.has(id)) return false;
      if (handoff && (!await confirmHandoff() ||
          !(await windowCommand({ action: "confirm", id }, signal)).ok)) {
        throw Object.assign(new Error("Sign-in was not confirmed."), { code: "handoff_failed" });
      }
      signal.throwIfAborted();
      if (!windows.has(id)) return false;
      if (!(await windowCommand({ action: "accept", id }, signal)).ok) return false;
      signal.throwIfAborted();
      if (!windows.has(id)) return false;
      // The native session owns an accepted window, independently of Home.
      signal.removeEventListener("abort", cancel);
      entry.accepted = true;
      entry.closed = () => { if (!signal.aborted) onClose(); };
      return true;
    } finally {
      if (!entry.closed) cancel();
    }
  }
  async function focusApp(destination, signal) {
    const started = generation;
    const key = await destinationKey(destination, signal);
    signal?.throwIfAborted();
    if (retired || started !== generation) throw new Error("Dashboard disconnected");
    const response = await windowCommand({ action: "focusdestination", destination: key }, signal);
    signal?.throwIfAborted();
    if (retired || started !== generation) throw new Error("Dashboard disconnected");
    if (response.status === 204) return true;
    if (response.status === 404) return false;
    throw new Error("App focus was not confirmed");
  }
  const rememberedUuid = v => typeof v === "string" &&
    /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/.test(v);
  const rememberedError = (code, message) => Object.assign(new Error(message), { code });
  const rememberedInvalid = () => rememberedError("unavailable", "Invalid remembered module response.");
  const rememberedSummaryPhases = new Set(["preparing", "unconfirmed", "uncertain", "remembered",
    "pending-forget", "pending-forget-commit", "pending-forget-revoke", "local-only", "forgotten"]);
  const rememberedErrorCodes = new Set(["keychain_unavailable", "cleanup_pending", "review_expired",
    "review_changed", "uncertain_commit", "not_remembered", "ambiguous", "forget_pending", "unsupported",
    "unavailable", "invalid_input", "storage_unavailable", "storage_corrupt", "invalid_state", "not_found",
    "connection_changed", "identity_mismatch", "denied", "hidden_purge_unavailable", "window_unavailable",
    "profile_unavailable", "listener_unavailable", "not_pending_review", "unauthorized", "internal"]);
  const rememberedAction = value => {
    if (!rememberedUuid(value)) throw rememberedError("invalid_input", "Invalid remembered module action.");
    return value;
  };
  const rememberedModule = value => {
    if (!identifier(value) || value === "local") {
      throw rememberedError("invalid_input", "Invalid remembered module.");
    }
    return value;
  };
  const rememberedUtf8Length = value => {
    let bytes = 0;
    for (const character of value) {
      const codePoint = character.codePointAt(0);
      bytes += codePoint <= 0x7f ? 1 : codePoint <= 0x7ff ? 2 : codePoint < 0x10000 ? 3 : 4;
    }
    return bytes;
  };
  const rememberedControl = value => /[\u0000-\u001f\u007f-\u009f]/.test(value);
  const rememberedText = (value, maxBytes) => typeof value === "string" &&
    rememberedUtf8Length(value) <= maxBytes && !rememberedControl(value);
  const rememberedLabel = value => {
    if (!rememberedText(value, 200)) {
      throw rememberedError("invalid_input", "Invalid remembered module label.");
    }
    return value;
  };
  const rememberedSummary = value => {
    if (!value || typeof value !== "object" || Array.isArray(value) ||
        !rememberedUuid(value.action) || typeof value.module !== "string" ||
        !rememberedText(value.label, 200) || !rememberedSummaryPhases.has(value.phase) ||
        typeof value.localPurgeComplete !== "boolean" || typeof value.hubRevokeComplete !== "boolean") {
      throw rememberedInvalid();
    }
    if (!(identifier(value.module) ||
        (["local-only", "forgotten"].includes(value.phase) && value.module === ""))) throw rememberedInvalid();
    return { action: value.action, module: value.module, label: value.label, phase: value.phase,
      localPurgeComplete: value.localPurgeComplete, hubRevokeComplete: value.hubRevokeComplete };
  };
  const rememberedReview = value => {
    if (!value || typeof value !== "object" || Array.isArray(value) ||
        !rememberedUuid(value.action) || !identifier(value.module) ||
        !rememberedText(value.resourceName, 512) || value.resourceName.length === 0 ||
        !Number.isSafeInteger(value.expiresInSecs) || value.expiresInSecs <= 0 ||
        !Array.isArray(value.permissions) || value.permissions.length > 256 ||
        value.permissions.some(permission => !rememberedText(permission, 256) || permission.length === 0)) {
      throw rememberedInvalid();
    }
    return { action: value.action, module: value.module, resourceName: value.resourceName,
      permissions: [...value.permissions], expiresInSecs: value.expiresInSecs };
  };
  const rememberedConfirm = value => {
    if (!value || typeof value !== "object" || Array.isArray(value) ||
        !rememberedUuid(value.action) ||
        !["remembered", "pending-forget", "uncertain"].includes(value.phase)) throw rememberedInvalid();
    return { action: value.action, phase: value.phase };
  };
  const rememberedReconcile = value => {
    if (!value || typeof value !== "object" || Array.isArray(value) ||
        !rememberedUuid(value.action) ||
        !["remembered", "not_remembered", "revoked", "pending"].includes(value.phase)) throw rememberedInvalid();
    return { action: value.action, phase: value.phase };
  };
  const rememberedForget = value => {
    if (!value || typeof value !== "object" || Array.isArray(value) ||
        !rememberedUuid(value.action) ||
        !["pending", "forgotten", "local-only"].includes(value.phase) ||
        typeof value.localPurgeComplete !== "boolean" || typeof value.hubRevokeComplete !== "boolean") {
      throw rememberedInvalid();
    }
    return { action: value.action, phase: value.phase,
      localPurgeComplete: value.localPurgeComplete, hubRevokeComplete: value.hubRevokeComplete };
  };
  async function rememberedHome(signal, current) {
    const active = AbortSignal.any([signal, AbortSignal.timeout(3000)].filter(Boolean));
    const read = async (path, headers) => {
      current();
      let response;
      try {
        response = await fetch(path, { signal: active, headers, redirect: "error", cache: "no-store" });
      } catch (error) {
        current();
        if (error?.name === "AbortError") throw error;
        throw rememberedError("unavailable", "Remembered module access is unavailable.");
      }
      if (!response.ok) {
        throw rememberedError(response.status === 401 || response.status === 403 ? "unauthorized" : "unavailable",
          "Remembered module access is unavailable.");
      }
      let result;
      try { result = await response.json(); } catch (_) { throw rememberedError("unavailable", "Invalid remembered module session."); }
      current();
      return result;
    };
    const session = await read("/__orqella/session", { "X-Orqella": "1" });
    if (session.privileged !== true || session.dashboard === false || session.reconnect_required === true ||
        !digest(session.session_revision)) {
      throw rememberedError("unauthorized", "Dashboard session is not authorized.");
    }
    const info = await read("/api/v1/info", { "X-Orqella": "1",
      "X-Orqella-Session-Revision": session.session_revision });
    const machine = info?.config?.machine_id;
    if (!identifier(machine)) throw rememberedError("unavailable", "Local machine identity is unavailable.");
    const key = JSON.stringify(["remembered-v1", machine, session.session_revision]);
    if (key.length > 1024) throw rememberedError("unavailable", "Local machine identity is invalid.");
    return key;
  }
  async function rememberedRequest(command, fields, signal, validate) {
    const started = generation;
    const current = () => {
      signal?.throwIfAborted();
      if (retired || started !== generation) {
        throw rememberedError("unavailable", "Dashboard disconnected.");
      }
    };
    current();
    const home = await rememberedHome(signal, current);
    current();
    let response;
    try {
      response = await rememberedCommand({ command, home, ...fields }, signal);
    } catch (error) {
      if (error?.name === "AbortError" || error?.name === "TimeoutError") throw error;
      current();
      if (["connection_changed", "unavailable", "unauthorized"].includes(error?.code)) throw error;
      throw rememberedError("unavailable", "Remembered module access is unavailable.");
    }
    let payload = null;
    try { payload = await response.json(); } catch (_) { payload = null; }
    current();
    const after = await rememberedHome(signal, current);
    current();
    if (after !== home) {
      throw rememberedError("connection_changed", "The dashboard session changed; retry explicitly.");
    }
    if (!response.ok) {
      const error = payload?.error;
      if (error && typeof error.code === "string" && rememberedErrorCodes.has(error.code) &&
          typeof error.message === "string") {
        throw rememberedError(error.code, error.message);
      }
      throw rememberedError("unavailable", "Remembered module operation failed.");
    }
    return validate(payload);
  }
  async function rememberedModuleAvailability(signal) {
    return rememberedRequest("availability", {}, signal, value => {
      if (!value || typeof value !== "object" || Array.isArray(value) ||
          typeof value.available !== "boolean" ||
          !["ready", "remote", "unsupported", "unavailable"].includes(value.reason)) throw rememberedInvalid();
      return { available: value.available, reason: value.reason };
    });
  }
  async function listRememberedModules(signal) {
    return rememberedRequest("list", {}, signal, value => {
      if (!Array.isArray(value) || value.length > 4096) throw rememberedInvalid();
      return value.map(rememberedSummary);
    });
  }
  async function statusRememberedModule(action, signal) {
    const id = rememberedAction(action);
    return rememberedRequest("status", { action: id }, signal, value => {
      const summary = rememberedSummary(value);
      if (summary.action !== id) throw rememberedInvalid();
      return summary;
    });
  }
  async function reviewRememberedModule(input, signal) {
    if (!input || typeof input !== "object" || Array.isArray(input)) {
      throw rememberedError("invalid_input", "Invalid remembered module review.");
    }
    const module = rememberedModule(input.module);
    const fields = { module };
    if (input.label !== undefined) fields.label = rememberedLabel(input.label);
    return rememberedRequest("review", fields, signal, value => {
      const review = rememberedReview(value);
      if (review.module !== module) throw rememberedInvalid();
      return review;
    });
  }
  async function confirmRememberedModule(action, signal) {
    const id = rememberedAction(action);
    return rememberedRequest("confirm", { action: id }, signal, value => {
      const confirmed = rememberedConfirm(value);
      if (confirmed.action !== id) throw rememberedInvalid();
      return confirmed;
    });
  }
  async function reconcileRememberedModule(action, signal) {
    const id = rememberedAction(action);
    return rememberedRequest("reconcile", { action: id }, signal, value => {
      const reconciled = rememberedReconcile(value);
      if (reconciled.action !== id) throw rememberedInvalid();
      return reconciled;
    });
  }
  async function cancelRememberedModule(action, signal) {
    const id = rememberedAction(action);
    return rememberedRequest("cancel", { action: id }, signal, value => {
      if (!value || typeof value !== "object" || Array.isArray(value) ||
          value.action !== id || value.canceled !== true) throw rememberedInvalid();
      return { action: value.action, canceled: true };
    });
  }
  async function openRememberedModule(input, signal) {
    if (!input || typeof input !== "object" || Array.isArray(input)) {
      throw rememberedError("invalid_input", "Invalid remembered module open request.");
    }
    const fields = { module: rememberedModule(input.module), duplicate: input.duplicate === true };
    if (input.duplicate !== undefined && typeof input.duplicate !== "boolean") {
      throw rememberedError("invalid_input", "Invalid remembered module duplicate option.");
    }
    if (input.action !== undefined) fields.action = rememberedAction(input.action);
    return rememberedRequest("open", fields, signal, value => {
      if (!value || typeof value !== "object" || Array.isArray(value) ||
          !["focused", "opened", "not_remembered", "ambiguous"].includes(value.state) ||
          !Object.hasOwn(value, "action")) throw rememberedInvalid();
      if (["focused", "opened"].includes(value.state)) {
        if (!rememberedUuid(value.action) ||
            (fields.action !== undefined && value.action !== fields.action)) throw rememberedInvalid();
      } else if (value.action !== null) {
        throw rememberedInvalid();
      }
      return { state: value.state, action: value.action };
    });
  }
  async function forgetRememberedModule(action, signal) {
    const id = rememberedAction(action);
    return rememberedRequest("forget", { action: id }, signal, value => {
      const forget = rememberedForget(value);
      if (forget.action !== id) throw rememberedInvalid();
      return forget;
    });
  }
  async function retryRememberedModuleForget(action, signal) {
    const id = rememberedAction(action);
    return rememberedRequest("retryForget", { action: id }, signal, value => {
      const forget = rememberedForget(value);
      if (forget.action !== id) throw rememberedInvalid();
      return forget;
    });
  }
  window.addEventListener("pagehide", leaveLauncher);
  window.addEventListener("pageshow", event => {
    if (event.persisted) retired = false;
  });
  const adapter = Object.freeze({
    version: 1, client: "desktop",
    ...("__SHORTCUT__" ? {
      appLauncher: "__SHORTCUT__" === "linux",
      async createFocusShortcut(target, signal) {
        if (!navigator.userActivation?.isActive || window.OrqellaShell?.descriptor?.product?.id !== "io.orqella.focus") {
          throw new Error("Choose Create shortcut in Focus.");
        }
        const response = await post("/__orqella/native/shortcut", target, signal);
        if (response.status === 204) return false;
        if (response.status !== 201) throw new Error("Could not save shortcut.");
        return true;
      },
    } : {}),
    ...("__APP_VIEW__" === "yes" ? { focusApp, openApp, verifiedHandoff: true, appWindows: true } : {}),
    ...("__REMEMBERED_MODULE_VIEWS__" === "yes" ? {
      rememberedModuleViews: true,
      rememberedModuleAvailability,
      listRememberedModules,
      statusRememberedModule,
      reviewRememberedModule,
      confirmRememberedModule,
      reconcileRememberedModule,
      cancelRememberedModule,
      openRememberedModule,
      forgetRememberedModule,
      retryRememberedModuleForget,
    } : {}),
    async resolveApp({ node, mount, host }, signal) {
      const started = generation;
      if (retired) throw new Error("Dashboard disconnected");
      const response = await post("/__orqella/native/app-origin", { node, mount, canonical_host: host }, signal);
      if (!response.ok) throw new Error("Could not allocate application origin.");
      const { origin } = await response.json();
      signal?.throwIfAborted();
      if (retired || started !== generation) throw new Error("Dashboard disconnected");
      leases.set(new URL(origin).origin, { node, mount, host });
      return origin;
    },
    registerFrame({ frame, kind, origin }) {
      if (kind !== "app") return () => {};
      if (!leases.has(origin) || !(frame instanceof HTMLIFrameElement) || !frame.isConnected) {
        throw new Error("Unrecognized application frame.");
      }
      const source = frame.contentWindow;
      const entry = { frame, origin };
      frames.set(source, entry);
      return () => { if (frames.get(source) === entry) frames.delete(source); };
    },
    async fullscreen(enabled, signal) {
      return (await post("/__orqella/native/fullscreen", { enabled: !!enabled }, signal)).ok;
    },
    async settings(signal) {
      return (await post("/__orqella/native/settings", {}, signal)).ok;
    },
    async notify(title, body = "", signal) {
      return (await post("/__orqella/native/notify", { title, body }, signal)).ok;
    },
    openExternal(url) {
      const target = new URL(url);
      if (!["https:", "http:"].includes(target.protocol) || target.username || target.password) return false;
      // The desktop navigation policy opens this in the system browser.
      window.location.assign(target.href);
      return true;
    },
  });
  Object.defineProperty(window, "OrqellaClient", { value: adapter });
  // Only the local desktop session uses this check. A public health response
  // cannot tell us whether the document still has its original sign-in.
  if ("__LOCAL_SERVICE__" === "yes") {
    const offline = document.currentScript.hasAttribute("data-offline");
    if (offline) history.replaceState(null, "", location.pathname);
    let notice, status;
    function reconnect(message) {
      if (notice?.isConnected) {
        if (status.textContent !== message) status.textContent = message;
        return;
      }
      // Dashboard CSS must not restyle the native action or its warning.
      notice = document.createElement("div");
      notice.style.setProperty("all", "initial", "important");
      notice.style.setProperty("display", "contents", "important");
      const root = notice.attachShadow({ mode: "open" });
      const panel = document.createElement("aside");
      Object.assign(panel.style, {
        all: "initial", position: "fixed", inset: "auto 3vw 3vh", zIndex: "2147483647",
        colorScheme: "light dark", boxSizing: "border-box", maxHeight: "90vh", overflow: "auto",
        background: "Canvas", color: "CanvasText", border: "1px solid",
        padding: "1em", font: "medium/1.5 system-ui", overflowWrap: "anywhere",
      });
      status = document.createElement("span");
      status.id = "connection";
      status.setAttribute("role", "status");
      const open = document.createElement("button");
      open.textContent = "Open Desktop Settings";
      open.setAttribute("aria-describedby", status.id);
      Object.assign(open.style, { font: "inherit", minHeight: "44px", maxWidth: "100%", cursor: "pointer" });
      open.onclick = async () => {
        if (!await adapter.settings().catch(() => false)) {
          status.textContent = "Use the Desktop menu to open Settings. ";
        }
      };
      panel.append(status, open);
      root.append(panel);
      document.body.append(notice);
      status.textContent = message;
    }
    async function checkLocal() {
      let session;
      const control = new AbortController();
      const timeout = setTimeout(() => control.abort(), 4000);
      try {
        const response = await fetch("/__orqella/session", {
          cache: "no-store", redirect: "error", signal: control.signal,
        });
        if (response.ok) session = await response.json();
      } catch { /* unavailable */ }
      clearTimeout(timeout);
      if (session?.privileged === true) notice?.remove();
      else if (session?.privileged === false) {
        if (session.reconnect_required === true) closeWindows();
        reconnect("Local session ended. Choose Reconnect local service in Desktop Settings. ");
      }
      else reconnect("Local service unavailable. Copy unsaved work before leaving to reconnect. ");
      setTimeout(checkLocal, 10000);
    }
    window.addEventListener("DOMContentLoaded", () => {
      if (offline) reconnect("Choose Reconnect local service in Desktop Settings. ");
      else setTimeout(checkLocal, 1500);
    }, { once: true });
  }
  window.addEventListener("keydown", event => {
    if (!(event.ctrlKey || event.metaKey) || event.key !== ",") return;
    event.preventDefault();
    adapter.settings().catch(() => {});
  });
  window.addEventListener("message", event => {
    const entry = frames.get(event.source);
    if (!entry?.frame.isConnected || entry.frame.contentWindow !== event.source ||
        entry.origin !== event.origin || event.data?.type !== "orqella:notify") return;
    const { title, body = "" } = event.data;
    if (typeof title === "string" && typeof body === "string") adapter.notify(title, body).catch(() => {});
  });
})();
