(() => {
  "use strict";

  const $ = (id) => document.getElementById(id);
  const esc = (value) => String(value ?? "").replace(/[&<>"']/g, (c) => ({
    "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;",
  }[c]));
  // The browser transport assigns one id per top-level tab. Nested frames
  // carry it so the service worker routes their requests to the right tab.
  const transportParam = () => {
    const value = new URLSearchParams(location.search).get("__orqella_transport");
    return value ? `__orqella_transport=${encodeURIComponent(value)}` : "";
  };
  let sessionReady = false;

  async function tryTailnetSession() {
    // A browser reaching the hub through Tailscale Serve can exchange the
    // verified tailnet identity for a privileged session when the hub policy
    // allows it. A local browser gets a harmless 403.
    try {
      const response = await fetch("/__orqella/tailnet-session", {
        method: "POST",
        cache: "no-store",
        headers: { "Content-Type": "application/json", "X-Orqella": "1" },
        body: "{}",
      });
      if (!response.ok) return false;
      sessionReady = true;
      window.__orqellaSessionReady = true;
      return true;
    } catch (_) {
      return false;
    }
  }

  async function bootstrapSession() {
    const params = new URLSearchParams(location.hash.replace(/^#/, ""));
    const nativeCode = params.get("orqella_native") || "";
    if (nativeCode) {
      // A paired native gateway mints a one-time code and passes it in the
      // fragment. Remove it immediately so it never appears in history, then
      // exchange it for a privileged session cookie.
      history.replaceState(null, "", location.pathname + location.search);
      try {
        const response = await fetch("/__orqella/native-session", {
          method: "POST",
          cache: "no-store",
          headers: { "Content-Type": "application/json", "X-Orqella": "1" },
          body: JSON.stringify({ code: nativeCode }),
        });
        if (response.ok) {
          sessionReady = true;
          window.__orqellaSessionReady = true;
          return true;
        }
      } catch (_) {}
      return false;
    }
    const token = params.get("orqella_bootstrap") || "";
    if (!token) return tryTailnetSession();
    try {
      const response = await fetch("/__orqella/bootstrap", {
        method: "POST",
        cache: "no-store",
        headers: { "X-Orqella-Bootstrap": token },
      });
      if (!response.ok) return false;
      history.replaceState(null, "", location.pathname + location.search);
      sessionReady = true;
      window.__orqellaSessionReady = true;
      return true;
    } catch (_) {
      return false;
    }
  }

  // Fixed shell chrome is positioned from the visual viewport rather than the
  // layout viewport. iOS keeps the layout viewport at the old orientation's
  // width for a moment after rotation, which leaves right-aligned controls
  // (machine picker and menu button) stranded away from the screen edge.
  function applyViewportMetrics() {
    const viewport = window.visualViewport;
    const width = Math.round(viewport?.width || window.innerWidth || 0);
    const height = Math.round(viewport?.height || window.innerHeight || 0);
    const offsetTop = Math.max(0, Math.round(viewport?.offsetTop || 0));
    const offsetLeft = Math.max(0, Math.round(viewport?.offsetLeft || 0));
    const root = document.documentElement.style;
    if (width > 0) root.setProperty("--app-width", `${width}px`);
    if (height > 0) root.setProperty("--app-height", `${height}px`);
    root.setProperty("--app-offset", `${offsetTop}px`);
    root.setProperty("--app-offset-x", `${offsetLeft}px`);
  }
  applyViewportMetrics();
  // Rotation reports stale values in the resize/orientationchange handlers.
  // Read them again once WebKit has finished the layout pass.
  function resyncViewportMetrics() {
    applyViewportMetrics();
    requestAnimationFrame(applyViewportMetrics);
    setTimeout(applyViewportMetrics, 120);
    setTimeout(applyViewportMetrics, 600);
  }
  window.addEventListener("resize", applyViewportMetrics);
  window.addEventListener("orientationchange", resyncViewportMetrics);
  window.addEventListener("pageshow", resyncViewportMetrics);
  window.screen?.orientation?.addEventListener?.("change", resyncViewportMetrics);
  window.visualViewport?.addEventListener("resize", applyViewportMetrics);
  window.visualViewport?.addEventListener("scroll", applyViewportMetrics);

  const Store = window.OrqellaStore;
  const {
    OVERVIEW_DEFAULT_COLUMNS,
    OVERVIEW_MAX_COLUMNS,
    OVERVIEW_MAX_ROWS,
    OVERVIEW_ROW_UNIT,
    OVERVIEW_MIN_COLUMN_WIDTH,
    OVERVIEW_MOBILE_QUERY,
    clampInt,
    defaultDesktopLayout,
    defaultMobileLayout,
    defaultDashboardLayout,
    loadPagePrefs,
    loadPageOrder,
    normalizeDesktopLayout,
    normalizeMobileLayout,
    markPendingLayout,
    clearPendingLayout,
    pendingLayoutEntries,
    overviewProfile,
    resolveOverviewColumns,
    projectOverviewSpan,
    dashboardPageKey,
    dashboardView,
    dashboardIdFromView,
    loadViewState,
    newDashboardId,
    loadDashboards,
    sharedDashboards,
    sharedDashboardsMigrated,
    markSharedDashboardsMigrated,
    mergeSharedDashboards,
  } = Store;

  // The migration lives in js/migrations.js so it can be unit tested.
  if (window.OrqellaMigrations) {
    window.OrqellaMigrations.migrateDashboardStorage(localStorage);
  }

  const initialDashboards = loadDashboards();
  const initialView = loadViewState();
  const initialViewDashboardId = dashboardIdFromView(initialView.view);
  const initialDashboard = (initialViewDashboardId && initialDashboards.find((dashboard) => dashboard.id === initialViewDashboardId))
    || initialDashboards[0]
    || null;

  const state = {
    info: null,
    modules: [],
    localModules: [],
    modulesError: null,
    nodes: [],
    peers: [],
    node: localStorage.getItem("orqella.node") || "local",
    view: initialView.view,
    module: initialView.module,
    modulePath: initialView.modulePath,
    // Reported by the active module frame (see web/sdk.js); true until it says
    // otherwise so a freshly loaded page is refreshable at the top.
    moduleAtTop: true,
    jobs: [],
    buildEditModule: null,
    buildPollTimer: null,
    app: null,
    dashboards: initialDashboards,
    dashboardId: initialDashboard?.id || null,
    overviewPrefs: initialDashboard?.visible || {},
    pagePrefs: loadPagePrefs(),
    pageOrder: loadPageOrder(),
    overviewLayout: initialDashboard?.layout || defaultDashboardLayout(),
    overviewEditing: false,
    overviewFrames: new Map(),
    settingsFrames: new Map(),
    readyFrames: new Set(),
    framePorts: new Map(),
    frameMessage: null,
    recordings: new Map(),
    settingsTab: "general",
    settingsModule: null,
    agentRegistry: null,
    agentRegistryHandler: null,
    agentRegistryTimer: null,
    wake: null,
    railCollapsed: localStorage.getItem("orqella.rail.collapsed") === "1",
  };

  // Custom dashboard definitions and card visibility live in the daemon so
  // all clients see them. Layouts are daemon-owned too, split into independent
  // desktop and mobile profiles so one device never rewrites the other.
  let dashboardsRevision = 0;
  let dashboardsLoaded = false;
  let dashboardsPushInFlight = false;
  let dashboardsPushAgain = false;
  let layoutsRevision = 0;
  let layoutsInitialized = false;
  let layoutsLoaded = false;
  let layoutSeedPending = false;
  let layoutPushRunning = false;
  const pendingLayoutPushes = new Map();

  function saveViewState() {
    Store.saveViewState(state);
  }

  function saveDashboards() {
    Store.saveDashboards(state);
  }

  function savePageOrder() {
    Store.savePageOrder(state);
  }

  function savePagePrefs() {
    Store.savePagePrefs(state);
  }

  function saveSharedDashboards() {
    saveDashboards();
    void pushSharedDashboards();
  }

  async function putSharedDashboards(dashboards, { quiet = false, migrate = false } = {}) {
    if (dashboardsPushInFlight) {
      dashboardsPushAgain = true;
      return false;
    }
    dashboardsPushInFlight = true;
    try {
      const saved = await api("/api/v1/dashboards", {
        method: "PUT",
        body: JSON.stringify({ dashboards }),
      });
      dashboardsLoaded = true;
      const revision = Number(saved?.revision);
      if (Number.isFinite(revision)) {
        dashboardsRevision = revision;
        layoutsRevision = revision;
      }
      if (migrate) markSharedDashboardsMigrated();
      return true;
    } catch (error) {
      if (!quiet) toast("Could not sync dashboards", error.message, "bad");
      return false;
    } finally {
      dashboardsPushInFlight = false;
      if (dashboardsPushAgain) {
        dashboardsPushAgain = false;
        void pushSharedDashboards();
      } else if (pendingLayoutPushes.size) {
        void flushDashboardLayoutPushes();
      }
    }
  }

  async function pushSharedDashboards({ quiet = false } = {}) {
    return putSharedDashboards(sharedDashboards(state.dashboards), { quiet });
  }

  function dashboardLayout(id, profile) {
    const dashboard = state.dashboards.find((entry) => entry.id === id);
    if (!dashboard) return null;
    return profile === "mobile" ? dashboard.layout.profiles.mobile : dashboard.layout.profiles.desktop;
  }

  function queueDashboardLayoutPush(id, profile, { quiet = false, pending = true } = {}) {
    if (!layoutsLoaded || (profile !== "desktop" && profile !== "mobile")) return;
    if (!dashboardLayout(id, profile)) return;
    if (pending) markPendingLayout(id, profile);
    const key = `${id}\u0000${profile}`;
    const previous = pendingLayoutPushes.get(key);
    pendingLayoutPushes.set(key, {
      id,
      profile,
      quiet: previous ? previous.quiet && quiet : quiet,
    });
    if (!dashboardsPushInFlight && !dashboardsPushAgain) void flushDashboardLayoutPushes();
  }

  async function flushDashboardLayoutPushes() {
    if (layoutPushRunning) return;
    layoutPushRunning = true;
    try {
      while (pendingLayoutPushes.size) {
        const [key, entry] = pendingLayoutPushes.entries().next().value;
        pendingLayoutPushes.delete(key);
        const layout = dashboardLayout(entry.id, entry.profile);
        if (!layout) continue;
        try {
          const saved = await api(
            `/api/v1/dashboards/${encodeURIComponent(entry.id)}/layout/${encodeURIComponent(entry.profile)}`,
            { method: "PUT", body: JSON.stringify({ layout }) },
          );
          const revision = Number(saved?.revision);
          if (Number.isFinite(revision)) {
            layoutsRevision = revision;
            // A layout write does not change dashboard definitions, so keep
            // the next poll from re-rendering every card for a revision bump.
            dashboardsRevision = revision;
          }
          if (!pendingLayoutPushes.has(key)) {
            clearPendingLayout(entry.id, entry.profile);
          }
          layoutsInitialized = true;
        } catch (error) {
          if (!entry.quiet) toast("Could not sync layout", error.message, "bad");
          if (!layoutsInitialized) layoutSeedPending = false;
          if (/dashboard not found|not found|404/i.test(error?.message || "")) {
            clearPendingLayout(entry.id, entry.profile);
          }
        }
      }
    } finally {
      layoutPushRunning = false;
      if (pendingLayoutPushes.size) void flushDashboardLayoutPushes();
      else layoutSeedPending = false;
    }
  }

  function pendingLayoutTargets() {
    const targets = [];
    for (const entry of pendingLayoutEntries()) {
      if (!dashboardLayout(entry.id, entry.profile)) {
        clearPendingLayout(entry.id, entry.profile);
        continue;
      }
      targets.push(entry);
    }
    return targets;
  }

  function queuePendingLayoutTargets(targets) {
    for (const entry of targets) {
      queueDashboardLayoutPush(entry.id, entry.profile, { quiet: true, pending: false });
    }
  }

  /// Last-chance write for a reload/close that happens before the normal queue
  /// acknowledges. The local pending marker is the durable fallback: the next
  /// boot resumes any write that this keepalive request does not complete.
  function flushPendingLayoutsKeepalive() {
    if (!layoutsLoaded) return;
    for (const entry of pendingLayoutTargets()) {
      const layout = dashboardLayout(entry.id, entry.profile);
      if (!layout) continue;
      try {
        void fetch(
          `/api/v1/dashboards/${encodeURIComponent(entry.id)}/layout/${encodeURIComponent(entry.profile)}`,
          {
            method: "PUT",
            keepalive: true,
            credentials: "same-origin",
            headers: { "Content-Type": "application/json", "X-Orqella": "1" },
            body: JSON.stringify({ layout }),
          },
        ).catch(() => {});
      } catch {}
    }
  }

  window.addEventListener("pagehide", flushPendingLayoutsKeepalive);
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) flushPendingLayoutsKeepalive();
  });

  function saveDashboardLayout(id, profile) {
    queueDashboardLayoutPush(id, profile);
  }

  function dashboardLayoutsChanged(layouts) {
    if (!layouts || typeof layouts !== "object" || Array.isArray(layouts)) return false;
    for (const dashboard of state.dashboards) {
      const entry = layouts[dashboard.id];
      if (!entry || typeof entry !== "object" || Array.isArray(entry)) continue;
      if (entry.desktop
        && stableJson(normalizeDesktopLayout(entry.desktop)) !== stableJson(dashboard.layout.profiles.desktop)) {
        return true;
      }
      if (entry.mobile
        && stableJson(normalizeMobileLayout(entry.mobile, dashboard.layout.profiles.desktop.order)) !== stableJson(dashboard.layout.profiles.mobile)) {
        return true;
      }
    }
    return false;
  }

  function applyDashboardLayouts(layouts) {
    if (!layouts || typeof layouts !== "object" || Array.isArray(layouts)) return false;
    let changed = false;
    for (const dashboard of state.dashboards) {
      const entry = layouts[dashboard.id];
      if (!entry || typeof entry !== "object" || Array.isArray(entry)) continue;
      if (entry.desktop) {
        const next = normalizeDesktopLayout(entry.desktop);
        if (stableJson(next) !== stableJson(dashboard.layout.profiles.desktop)) {
          dashboard.layout.profiles.desktop = next;
          changed = true;
        }
      }
      if (entry.mobile) {
        const next = normalizeMobileLayout(entry.mobile, dashboard.layout.profiles.desktop.order);
        if (stableJson(next) !== stableJson(dashboard.layout.profiles.mobile)) {
          dashboard.layout.profiles.mobile = next;
          changed = true;
        }
      }
    }
    return changed;
  }

  function stableJson(value) {
    if (Array.isArray(value)) return `[${value.map((entry) => stableJson(entry)).join(",")}]`;
    if (value && typeof value === "object") {
      return `{${Object.keys(value)
        .sort()
        .map((key) => `${JSON.stringify(key)}:${stableJson(value[key])}`)
        .join(",")}}`;
    }
    return JSON.stringify(value);
  }

  function sharedDashboardsChanged(server) {
    return stableJson(sharedDashboards(state.dashboards)) !== stableJson(server);
  }

  function seedDashboardState(remote) {
    if (!remote.layoutsInitialized && !layoutSeedPending) {
      layoutSeedPending = true;
      for (const dashboard of state.dashboards) {
        queueDashboardLayoutPush(dashboard.id, "desktop", { quiet: true });
        queueDashboardLayoutPush(dashboard.id, "mobile", { quiet: true });
      }
    }
  }

  async function loadSharedDashboards({ rerender = true, quiet = true } = {}) {
    if (dashboardsPushInFlight || dashboardsPushAgain) return false;
    let remote;
    try {
      remote = await api("/api/v1/dashboards", { cache: "no-store" });
    } catch (error) {
      if (!quiet) toast("Could not load dashboards", error.message, "bad");
      return false;
    }
    if (!remote || typeof remote !== "object") return false;
    layoutsLoaded = true;
    if (state.overviewEditing) return false;
    const revision = Number(remote.revision) || 0;
    // A newer local layout can be waiting for an acknowledgement that never
    // arrived (reload, crash, offline write). Resume it and do not let this
    // poll replace it with the older server copy.
    const pendingTargets = pendingLayoutTargets();
    const hasPendingLayouts = pendingTargets.length > 0;
    const migrate = !sharedDashboardsMigrated();
    if (!remote.initialized) {
      dashboardsLoaded = true;
      dashboardsRevision = 0;
      layoutsRevision = 0;
      layoutsInitialized = false;
      const local = sharedDashboards(state.dashboards);
      if (local.length) {
        const saved = await putSharedDashboards(local, { quiet, migrate: true });
        if (saved) {
          seedDashboardState(remote);
          return true;
        }
        return false;
      }
      markSharedDashboardsMigrated();
      seedDashboardState(remote);
      return false;
    }
    const server = Array.isArray(remote.dashboards) ? remote.dashboards : [];
    if (migrate) {
      // One-time upgrade path: keep dashboards that only exist in this client's
      // pre-sync local storage. Server entries win when an id or name collides.
      const local = sharedDashboards(state.dashboards);
      const serverIds = new Set(server.map((dashboard) => dashboard.id));
      const serverNames = new Set(server.map((dashboard) => String(dashboard.name || "").toLocaleLowerCase()));
      const additions = local.filter((dashboard) => !serverIds.has(dashboard.id)
        && !serverNames.has(String(dashboard.name || "").toLocaleLowerCase()));
      if (additions.length) {
        const merged = [...server, ...additions];
        const saved = await putSharedDashboards(merged, { quiet, migrate: true });
        if (!saved) return false;
        layoutsInitialized = remote.layoutsInitialized === true;
        applySharedDashboards(merged, {
          rerender,
          layouts: hasPendingLayouts ? null : remote.layouts,
        });
        layoutsRevision = hasPendingLayouts ? revision : dashboardsRevision;
        if (hasPendingLayouts) queuePendingLayoutTargets(pendingTargets);
        seedDashboardState(remote);
        return true;
      }
      markSharedDashboardsMigrated();
    }
    layoutsInitialized = remote.layoutsInitialized === true;
    const localLayoutPending = layoutPushRunning || pendingLayoutPushes.size > 0 || hasPendingLayouts;
    // A layout write bumps the shared revision, so our own push can hide a
    // profile another device saved just before it. Compare the actual payloads
    // as well as the revision instead of trusting the counter alone.
    const remoteLayoutsChanged = dashboardLayoutsChanged(remote.layouts);
    const applyLayouts = !state.overviewEditing
      && !localLayoutPending
      && (revision !== layoutsRevision || remoteLayoutsChanged);
    const refreshDefinitions = !dashboardsLoaded
      || revision !== dashboardsRevision
      || sharedDashboardsChanged(server);
    if (!applyLayouts && !refreshDefinitions) {
      if (hasPendingLayouts) {
        layoutsRevision = revision;
        queuePendingLayoutTargets(pendingTargets);
      }
      seedDashboardState(remote);
      return false;
    }
    dashboardsRevision = revision;
    dashboardsLoaded = true;
    if (applyLayouts || hasPendingLayouts) layoutsRevision = revision;
    applySharedDashboards(server, {
      rerender: rerender && !(state.overviewEditing && dashboardIdFromView(state.view)),
      layouts: applyLayouts ? remote.layouts : null,
    });
    if (applyLayouts) saveDashboards();
    if (hasPendingLayouts) queuePendingLayoutTargets(pendingTargets);
    seedDashboardState(remote);
    return true;
  }

  function mergeSharedDashboardOrder(shared) {
    const keys = (Array.isArray(shared) ? shared : [])
      .filter((dashboard) => dashboard && typeof dashboard.id === "string" && dashboard.id)
      .map((dashboard) => dashboardPageKey(dashboard.id));
    const wanted = new Set(keys);
    const next = state.pageOrder.filter((key) => !key.startsWith("dashboard:") || wanted.has(key));
    const slots = [];
    next.forEach((key, index) => {
      if (key.startsWith("dashboard:")) slots.push(index);
    });
    // Fill the existing dashboard slots in daemon order, then insert any new
    // dashboards after the last slot so their relative order is preserved.
    const assigned = keys.slice(0, slots.length);
    slots.forEach((slot, index) => {
      if (assigned[index]) next[slot] = assigned[index];
    });
    let insertAt = slots.length ? slots[slots.length - 1] + 1 : next.length;
    for (const key of keys.slice(slots.length)) {
      next.splice(insertAt, 0, key);
      insertAt += 1;
    }
    if (next.join("\u0000") !== state.pageOrder.join("\u0000")) {
      state.pageOrder = next;
      savePageOrder();
    }
  }

  function applySharedDashboards(shared, { rerender = true, layouts = null } = {}) {
    state.dashboards = mergeSharedDashboards(state.dashboards, shared);
    applyDashboardLayouts(layouts);
    mergeSharedDashboardOrder(shared);
    const viewDashboardId = dashboardIdFromView(state.view);
    if (viewDashboardId && state.dashboards.some((dashboard) => dashboard.id === viewDashboardId)) {
      activateDashboard(viewDashboardId);
    } else if (viewDashboardId) {
      state.view = "home";
      state.module = null;
      state.modulePath = "";
      saveViewState();
    } else if (state.dashboardId && !state.dashboards.some((dashboard) => dashboard.id === state.dashboardId)) {
      state.dashboardId = state.dashboards[0]?.id || null;
      if (state.dashboardId) activateDashboard(state.dashboardId);
    } else if (state.dashboardId) {
      activateDashboard(state.dashboardId);
    }
    ensureDashboardPageOrder();
    saveDashboards();
    if (rerender) {
      renderNav();
      if (dashboardIdFromView(state.view)) renderDashboard();
      else if (state.view === "settings" && state.settingsTab === "dashboards") renderSettingsDashboards();
      else if (state.view === "home") Ecosystem.render();
    }
  }

  function saveSharedDashboardOrder() {
    if (!dashboardsLoaded) return;
    const rank = new Map(state.pageOrder.map((key, index) => [key, index]));
    const ordered = state.dashboards.map((dashboard, index) => ({
      dashboard,
      index,
      rank: rank.has(dashboardPageKey(dashboard.id)) ? rank.get(dashboardPageKey(dashboard.id)) : Number.POSITIVE_INFINITY,
    }));
    const before = ordered.map((entry) => entry.dashboard.id).join("\u0000");
    ordered.sort((a, b) => a.rank - b.rank || a.index - b.index);
    state.dashboards = ordered.map((entry) => entry.dashboard);
    if (before !== state.dashboards.map((dashboard) => dashboard.id).join("\u0000")) {
      saveSharedDashboards();
    }
  }

  function activeDashboard() {
    return state.dashboards.find((dashboard) => dashboard.id === state.dashboardId)
      || state.dashboards[0]
      || null;
  }

  function validateViewState() {
    const dashboardId = dashboardIdFromView(state.view);
    if (dashboardId && !state.dashboards.some((dashboard) => dashboard.id === dashboardId)) {
      state.view = "home";
      state.module = null;
      state.modulePath = "";
      return;
    }
    if (state.view.startsWith("module:")) {
      const id = state.view.slice("module:".length);
      const module = state.modules.find((entry) => entry.id === id && entry.has_page && entry.enabled);
      if (!module) {
        state.view = "home";
        state.module = null;
        state.modulePath = "";
        return;
      }
      state.module = id;
    }
  }

  function ensureDashboardPageOrder() {
    const missing = state.dashboards
      .map((dashboard) => dashboardPageKey(dashboard.id))
      .filter((key) => !state.pageOrder.includes(key));
    if (!missing.length) return;
    state.pageOrder = [...missing, ...state.pageOrder];
    savePageOrder();
  }

  ensureDashboardPageOrder();

  function activateDashboard(id) {
    const dashboard = state.dashboards.find((entry) => entry.id === id) || state.dashboards[0];
    if (!dashboard) return null;
    state.dashboardId = dashboard.id;
    state.overviewPrefs = dashboard.visible;
    state.overviewLayout = dashboard.layout;
    return dashboard;
  }

  function nativeShell() {
    return typeof window.OrqellaNative?.disconnect === "function"
      || Boolean(window.webkit?.messageHandlers?.orqellaNative);
  }

  function nativeDisconnect() {
    if (typeof window.OrqellaNative?.disconnect === "function") {
      return () => window.OrqellaNative.disconnect();
    }
    const handler = window.webkit?.messageHandlers?.orqellaNative;
    if (handler && typeof handler.postMessage === "function") {
      return () => handler.postMessage("disconnect");
    }
    return null;
  }

  // Native shells that opt in expose a `keepScreenOn` getter and a
  // `setKeepScreenOn(enabled)` command on the same bridge. Older shells do
  // not, so the dashboard hides the control instead of guessing.
  function nativeKeepScreenOn() {
    const native = window.OrqellaNative;
    if (!native
      || typeof native.setKeepScreenOn !== "function"
      || typeof native.keepScreenOn !== "boolean") {
      return null;
    }
    return {
      get: () => native.keepScreenOn === true,
      set: (enabled) => native.setKeepScreenOn(enabled === true),
    };
  }

  // Optional background tunnel keep-alive. Android uses a foreground service;
  // iOS uses background location. Older shells do not expose it.
  function nativeBackgroundKeepAlive() {
    const native = window.OrqellaNative;
    if (!native
      || typeof native.setBackgroundKeepAlive !== "function"
      || typeof native.backgroundKeepAlive !== "boolean") {
      return null;
    }
    return {
      get: () => native.backgroundKeepAlive === true,
      set: (enabled) => native.setBackgroundKeepAlive(enabled === true),
    };
  }

  function nativeDownload(result) {
    const native = window.OrqellaNative;
    if (typeof native?.download !== "function") return false;
    try {
      native.download(result.url, result.filename || "");
      return true;
    } catch (error) {
      console.warn("native download failed", error);
      return false;
    }
  }

  async function setShellFullscreen(enabled) {
    let ok = false;
    if (typeof window.__ORQELLA_NATIVE_FULLSCREEN === "function") {
      try {
        ok = (await window.__ORQELLA_NATIVE_FULLSCREEN(enabled)) !== false;
      } catch (error) {
        console.warn("native fullscreen failed", error);
      }
    }
    if (!ok) {
      try {
        if (enabled) {
          if (document.fullscreenElement) {
            ok = true;
          } else {
            const target = document.documentElement;
            const request = target.requestFullscreen || target.webkitRequestFullscreen;
            if (request) {
              await request.call(target);
              ok = true;
            }
          }
        } else {
          if (document.fullscreenElement) {
            const exit = document.exitFullscreen || document.webkitExitFullscreen;
            if (exit) await exit.call(document);
          }
          ok = true;
        }
      } catch (error) {
        console.warn("document fullscreen failed", error);
      }
    }
    if (ok) {
      document.documentElement.classList.toggle("shell-fullscreen", enabled);
    }
    return ok;
  }

  document.addEventListener("fullscreenchange", () => {
    if (!document.fullscreenElement) {
      document.documentElement.classList.remove("shell-fullscreen");
    }
  });

  function nativeDownloadsUnsupported() {
    if (typeof window.OrqellaNative?.download === "function") return false;
    return Boolean(window.OrqellaNative)
      || Boolean(window.webkit?.messageHandlers?.orqellaNative);
  }

  document.documentElement.classList.toggle("native-shell", nativeShell());

  const api = window.OrqellaApi.api;

  const moduleId = (view = state.view) => view.startsWith("module:") ? view.slice(7) : null;
  const currentModule = () => state.modules.find((module) => module.id === state.module);
  const currentNode = () => state.nodes.find((node) => node.id === state.node) || state.nodes[0] || { id: "local", name: "local" };
  const moduleKey = (module) => module?.remote_node ? `${module.remote_node}:${module.id}` : module?.id;
  const pageDragHandle = (key) => state.overviewEditing
    ? `<span class="page-drag-handle" data-page-drag="${esc(key)}" aria-hidden="true" title="Drag to reorder">⠿</span>`
    : "";
  const moduleNameKey = (module) => String(module?.name ?? "").trim().toLocaleLowerCase();

  const Frames = window.OrqellaFrames;
  Frames.install({ state, $, api, render, currentNode });
  const {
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
  } = Frames;

  const Dashboard = window.OrqellaDashboard;
  Dashboard.install({
    state, $, esc, render, selectModule, saveDashboards, saveSharedDashboards,
    saveSharedDashboardOrder, savePageOrder, savePagePrefs, toast, moduleId,
    currentNode, activeDashboard, moduleKey, clampInt, frameKey, newFrameNonce, frameHash, renderNav, dashboardIdFromView, dashboardPageKey, api, refresh,
    moduleFrameSrc, moduleFrameSandbox, moduleUsable, moduleOriginFor, closeModuleBroker,
    defaultDesktopLayout, defaultMobileLayout, overviewProfile,
    resolveOverviewColumns, projectOverviewSpan, saveDashboardLayout,
    loadSharedDashboards,
    OVERVIEW_DEFAULT_COLUMNS, OVERVIEW_MIN_COLUMN_WIDTH, OVERVIEW_MOBILE_QUERY,
    OVERVIEW_MAX_COLUMNS, OVERVIEW_MAX_ROWS, OVERVIEW_ROW_UNIT,
  });
  const {
    renderDashboard,
    bindOverviewEditing,
    bindPageReorder,
    toggleModule,
    sortedSettingsModules,
    ensureSelectedSettingsModule,
    overviewVisible,
    setOverviewVisible,
    saveOverviewLayout,
    orderedOverviewModules,
    overviewCardSize,
    overviewCardPosition,
    ensureOverviewPositions,
    setOverviewColumns,
    resetOverviewLayout,
    setOverviewEditing,
    pageVisible,
    setPageVisible,
    allPageKeys,
    orderedPageEntries,
    moduleIconUrl,
    moduleSurfaceUrl,
  } = Dashboard;

  const Ecosystem = window.OrqellaEcosystem;
  Ecosystem.install({ $, esc, api, openModuleOnNode });

  const Settings = window.OrqellaSettings;
  Settings.install({
    state, $, esc, api, toast, render, renderNav, refresh, selectModule,
    saveViewState, moduleId, frameKey, renderDashboard, saveSharedDashboards,
    savePageOrder, dashboardIdFromView, selectDashboard,
    selectView, setPageVisible, dashboardPageKey, newDashboardId,
    defaultDashboardLayout, sendContext, sendSettingsContext, sendThemeContext,
    toggleModule, sortedSettingsModules, ensureSelectedSettingsModule,
    nativeDisconnect, nativeKeepScreenOn, nativeBackgroundKeepAlive,
    newFrameNonce, frameHash,
    moduleKey, pageVisible, openPermissions,
    moduleFrameSrc, moduleFrameSandbox, moduleUsable, moduleOriginFor, closeModuleBroker,
  });
  const {
    renderSettings,
    renderSettingsModules,
    renderSettingsDashboards,
    renderSettingsGeneral,
    renderSettingsModule,
    fieldControl,
    buildApi,
  } = Settings;

  const Build = window.OrqellaBuild;
  Build.install({ state, $, esc, api, toast, refresh, currentNode, buildApi, moduleIconUrl, openConversationPayload });
  const { renderBuild, pollJobs } = Build;

  function toast(title, message, kind = "") {
    const node = document.createElement("div");
    node.className = `toast ${kind}`;
    node.innerHTML = `<b>${esc(title)}</b><span>${esc(message)}</span>`;
    $("toasts").append(node);
    setTimeout(() => node.remove(), 4200);
  }

  async function boot() {
    try {
      state.info = await api("/api/v1/info");
      await loadSharedDashboards({ rerender: false });
      await refresh();
      if (state.info?.onboarding?.completed === false) $("onboarding").hidden = false;
      window.addEventListener("resize", () => {});
      setInterval(refreshNodes, 8000);
      setInterval(() => { if (!document.hidden) void loadSharedDashboards(); }, 15000);
      document.addEventListener("visibilitychange", () => {
        if (!document.hidden) void loadSharedDashboards();
      });
      applyRail();
      render();
    } catch (error) {
      $("coreView").innerHTML = `<div class="stack"><div class="empty"><h2>Orqella is not answering</h2><p>${esc(error.message)}</p></div></div>`;
      $("coreView").hidden = false;
    }
  }

  async function loadNodeModules() {
    if (state.node === "local") return state.localModules;
    const node = state.nodes.find((candidate) => candidate.id === state.node);
    if (!node || !node.online) {
      throw new Error(`${node?.name || state.node} is offline`);
    }
    const modules = await api(`/api/v1/nodes/${encodeURIComponent(state.node)}/modules`);
    return Array.isArray(modules) ? modules.map((module) => ({ ...module, remote_node: state.node })) : [];
  }

  async function refresh() {
    const coreView = $("coreView");
    const viewBefore = state.view;
    const scrollTop = coreView?.scrollTop || 0;
    const [modules, nodes, peers] = await Promise.all([
      api("/api/v1/modules"),
      api("/api/v1/nodes"),
      api("/api/v1/peers"),
    ]);
    state.localModules = modules;
    state.nodes = nodes;
    state.peers = peers;
    if (state.node !== "local") {
      const selected = nodes.find((node) => node.id === state.node);
      if (!selected || !selected.online) {
        state.node = "local";
        localStorage.setItem("orqella.node", state.node);
      }
    }
    try {
      state.modules = await loadNodeModules();
      state.modulesError = null;
    } catch (error) {
      state.modules = [];
      state.modulesError = error.message || "Could not load modules from this machine.";
    }
    if (!state.module || !state.modules.some((module) => module.id === state.module && module.has_page && module.enabled)) {
      state.module = state.modules.find((module) => module.has_page && module.enabled)?.id || null;
    }
    validateViewState();
    renderNav();
    renderNodeSelect();
    render();
    saveViewState();
    if (state.view === viewBefore && coreView) {
      coreView.scrollTop = scrollTop;
    }
  }

  async function refreshNodes() {
    if (document.hidden) return;
    try {
      state.nodes = await api("/api/v1/nodes");
      renderNodeSelect();
      if (state.wake) {
        const target = state.nodes.find((node) => node.id === state.wake.node);
        if (target?.online) await finishWake(true);
        return;
      }
      if (state.node !== "local") {
        const selected = state.nodes.find((node) => node.id === state.node);
        if (!selected || !selected.online) {
          state.node = "local";
          localStorage.setItem("orqella.node", state.node);
          renderNodeSelect();
          await refresh();
          return;
        }
      }
      if (!state.nodes.some((node) => node.id === state.node)) {
        state.node = "local";
        renderNodeSelect();
        if (dashboardIdFromView(state.view)) renderDashboard();
        else if (state.view === "home") Ecosystem.render();
        else sendContext();
      }
    } catch {}
  }

  function applyRail() {
    $("app").classList.toggle("rail-collapsed", state.railCollapsed);
    const toggle = $("railToggle");
    toggle.textContent = state.railCollapsed ? "›" : "‹";
    toggle.title = state.railCollapsed ? "Expand sidebar" : "Collapse sidebar";
    toggle.setAttribute("aria-label", toggle.title);
  }

  function toggleRail() {
    state.railCollapsed = !state.railCollapsed;
    localStorage.setItem("orqella.rail.collapsed", state.railCollapsed ? "1" : "0");
    applyRail();
  }

  function setMobileMenu(open) {
    const menu = $("mobileMenu");
    menu.hidden = !open;
    $("mobileMenuButton").setAttribute("aria-expanded", String(open));
  }

  function positionNodeMenu() {
    const button = $("nodeButton");
    const menu = $("nodeMenu");
    if (!button || !menu || menu.hidden) return;
    const rect = button.getBoundingClientRect();
    const margin = 6;
    menu.style.minWidth = `${Math.max(200, Math.round(rect.width))}px`;
    const menuRect = menu.getBoundingClientRect();
    let top = rect.bottom + margin;
    if (top + menuRect.height > window.innerHeight - 8) {
      top = Math.max(8, rect.top - menuRect.height - margin);
    }
    let left = rect.left;
    if (left + menuRect.width > window.innerWidth - 8) {
      left = window.innerWidth - menuRect.width - 8;
    }
    menu.style.top = `${Math.max(8, Math.round(top))}px`;
    menu.style.left = `${Math.max(8, Math.round(left))}px`;
  }

  function setNodeMenu(open) {
    const menu = $("nodeMenu");
    if (!menu) return;
    if (open) {
      setMobileMenu(false);
      renderNodeSelect();
      menu.hidden = false;
      positionNodeMenu();
      const selected = menu.querySelector('[aria-selected="true"]') || menu.querySelector(".machine-menu-item");
      selected?.focus({ preventScroll: true });
      selected?.scrollIntoView({ block: "nearest" });
    } else {
      menu.hidden = true;
    }
    $("nodeButton").setAttribute("aria-expanded", String(open));
  }

  function toggleMobileMenu() {
    setNodeMenu(false);
    setMobileMenu($("mobileMenu").hidden);
  }

  let mobileMenuSignature = "";

  function renderMobileMenu() {
    const menu = $("mobileMenu");
    const navItem = (attributes, glyph, label, active, extra = "") => `<button class="nav-item${active ? " active" : ""}" ${attributes}><span class="nav-glyph">${glyph}</span><span class="nav-label">${esc(label)}</span>${extra}</button>`;
    const pages = orderedPageEntries().map((entry) => {
      if (entry.kind === "dashboard") {
        const active = state.view === dashboardView(entry.dashboard.id) && !state.app;
        return navItem(
          `data-mobile-dashboard="${esc(entry.dashboard.id)}" data-page-key="${esc(entry.key)}" title="${esc(entry.dashboard.name)}"`,
          "▦",
          entry.dashboard.name,
          active,
          pageDragHandle(entry.key)
        );
      }
      const module = entry.module;
      const active = state.view === `module:${module.id}` && !state.app;
      const glyph = moduleIconUrl(module)
        ? `<img src="${esc(moduleIconUrl(module))}" alt="">`
        : "◇";
      return navItem(`data-mobile-module="${esc(module.id)}" data-page-key="${esc(entry.key)}" title="${esc(module.name)}"`, glyph, module.name, active, pageDragHandle(entry.key));
    }).join("");
    const utility = [
      ["build", "✦", "Build", state.view === "build" && !state.app],
      ["settings", "⌘", "Settings", state.view === "settings" && !state.app],
    ].map(([view, glyph, label, active]) =>
      navItem(`data-mobile-view="${view}" title="${esc(label)}"`, glyph, label, active)
    ).join("");

    const html = `<div class="mobile-menu-section"><p class="mobile-menu-heading">Pages</p>${pages}</div><div class="mobile-menu-section"><p class="mobile-menu-heading">Dashboard</p>${utility}</div>`;
    if (html !== mobileMenuSignature) {
      mobileMenuSignature = html;
      menu.innerHTML = html;
      bindPageReorder(menu);
      menu.querySelectorAll("[data-mobile-view]").forEach((button) => {
        button.onclick = () => {
          setMobileMenu(false);
          selectView(button.dataset.mobileView);
        };
      });
      menu.querySelectorAll("[data-mobile-dashboard]").forEach((button) => {
        button.onclick = () => {
          setMobileMenu(false);
          selectDashboard(button.dataset.mobileDashboard);
        };
      });
      menu.querySelectorAll("[data-mobile-module]").forEach((button) => {
        button.onclick = () => {
          setMobileMenu(false);
          selectModule(button.dataset.mobileModule);
        };
      });
    }
  }

  function render() {
    const viewDashboardId = dashboardIdFromView(state.view);
    if (viewDashboardId) {
      if (state.dashboards.some((dashboard) => dashboard.id === viewDashboardId)) {
        activateDashboard(viewDashboardId);
      } else {
        state.view = "home";
        saveViewState();
      }
    }
    $("coreView").classList.toggle("is-ecosystem", state.view === "home" && !state.app);
    renderNav();
    renderNodeSelect();

    if (state.app) {
      unloadModuleFrame();
      $("coreView").hidden = true;
      $("moduleHost").hidden = true;
      $("appSurface").hidden = false;
      return;
    }
    unloadAppFrame();
    $("appSurface").hidden = true;
    if (state.view.startsWith("module:")) {
      $("coreView").hidden = true;
      $("moduleHost").hidden = false;
      const module = currentModule();
      if (module && module.has_page && !moduleUsable(module)) {
        $("moduleHost").hidden = true;
        $("coreView").hidden = false;
        $("coreView").innerHTML = `<div class="empty"><h2>Module origin unavailable</h2><p>This client requires an isolated module origin. Enable module origins and reload.</p></div>`;
        return;
      }
      if (module && module.has_page) {
        const frame = $("moduleFrame");
        const key = moduleKey(module);
        const path = state.modulePath || "";
        const suffix = path.startsWith("/") ? path.slice(1) : path;
        const target = module.remote_node
          ? `/n/${encodeURIComponent(module.remote_node)}/m/${encodeURIComponent(module.id)}/${suffix}`
          : `/m/${encodeURIComponent(module.id)}/${suffix}`;
        const moduleFrameKey = `${key}|${path}`;
        if (frame.dataset.module !== moduleFrameKey || !frame.dataset.frameNonce) {
          frame.dataset.module = moduleFrameKey;
          state.moduleAtTop = true;
          const nonce = setFrameNonce(frame, "page", state.module);
          configureModuleFrame(frame, module);
          const isolated = Boolean(moduleOriginFor(module));
          if (isolated) {
            frame.src = moduleFrameSrc(module, "page", path, nonce);
          } else {
            // The nonce must also appear in the query. When the page is
            // re-entered at the same path, a hash-only change is a same-document
            // navigation and would not reload the iframe (and its one-shot
            // `ready` callbacks would never run again).
            const separator = target.includes("?") ? "&" : "?";
            const transport = transportParam();
            frame.src = `${target.split("#")[0]}${separator}__orqella_reload=${encodeURIComponent(nonce)}${transport ? `&${transport}` : ""}${frameHash(nonce, module.ws_token)}`;
          }
        }
        setTimeout(sendContext, 40);
      } else {
        state.view = "home";
        state.module = null;
        state.modulePath = "";
        saveViewState();
        unloadModuleFrame();
        $("moduleHost").hidden = true;
        $("coreView").hidden = false;
        renderCore();
      }
      return;
    }
    unloadModuleFrame();
    $("moduleHost").hidden = true;
    $("coreView").hidden = false;
    renderCore();
  }

  let navSignature = "";

  function renderNav() {
    const nav = $("moduleNav");
    const items = orderedPageEntries().map((entry) => {
      if (entry.kind === "dashboard") {
        const active = state.view === dashboardView(entry.dashboard.id) && !state.app ? " active" : "";
        return `<button class="nav-item${active}" data-dashboard="${esc(entry.dashboard.id)}" data-page-key="${esc(entry.key)}" title="${esc(entry.dashboard.name)}"><span class="nav-glyph">▦</span><span class="nav-label">${esc(entry.dashboard.name)}</span>${pageDragHandle(entry.key)}</button>`;
      }
      const module = entry.module;
      const active = state.view === `module:${module.id}` && !state.app ? " active" : "";
      const icon = moduleIconUrl(module)
        ? `<img src="${esc(moduleIconUrl(module))}" alt="">`
        : "◇";
      return `<button class="nav-item${active}" data-module="${esc(module.id)}" data-page-key="${esc(entry.key)}" title="${esc(module.name)}"><span class="nav-glyph">${icon}</span><span class="nav-label">${esc(module.name)}</span>${pageDragHandle(entry.key)}</button>`;
    }).join("");
    if (items !== navSignature) {
      navSignature = items;
      nav.innerHTML = items;
      bindPageReorder(nav);
      nav.querySelectorAll("[data-dashboard]").forEach((button) => {
        button.addEventListener("click", () => selectDashboard(button.dataset.dashboard));
      });
      nav.querySelectorAll("[data-module]").forEach((button) => {
        button.addEventListener("click", () => selectModule(button.dataset.module));
      });
    }
    document.querySelectorAll("[data-view]").forEach((button) => {
      button.classList.toggle("active", button.dataset.view === state.view && !state.app);
      if (button.dataset.view) button.onclick = () => selectView(button.dataset.view);
    });
    renderMobileMenu();
  }

  let nodeMenuSignature = "";

  function checkedAge(value) {
    const checked = Date.parse(value || "");
    if (!Number.isFinite(checked)) return "";
    const seconds = Math.max(0, Math.round((Date.now() - checked) / 1000));
    if (seconds < 5) return "just now";
    if (seconds < 60) return `${seconds}s ago`;
    const minutes = Math.floor(seconds / 60);
    if (minutes < 60) return `${minutes}m ago`;
    const hours = Math.floor(minutes / 60);
    if (hours < 24) return `${hours}h ago`;
    return `${Math.floor(hours / 24)}d ago`;
  }

  function renderNodeSelect() {
    const button = $("nodeButton");
    const menu = $("nodeMenu");
    const selectedId = state.wake?.node || state.node;
    const items = state.nodes.map((node) => {
      const selected = node.id === selectedId;
      const checked = node.local ? "" : checkedAge(node.checked_at);
      const stateLabel = node.online ? "" : `<span class="machine-state">offline${checked ? ` · ${esc(checked)}` : ""}</span>`;
      const title = `${node.name}${checked ? ` · checked ${checked}` : ""}`;
      return `<button type="button" class="machine-menu-item" role="option" aria-selected="${selected}" aria-disabled="${node.online ? "false" : "true"}" data-node-id="${esc(node.id)}" title="${esc(title)}"><span class="status-dot ${node.online ? "online" : ""}"></span><span class="machine-name">${esc(node.name)}</span>${stateLabel}</button>`;
    }).join("");
    const signature = `${items}\u0000${selectedId}\u0000${Boolean(state.wake)}`;
    if (signature !== nodeMenuSignature) {
      nodeMenuSignature = signature;
      menu.innerHTML = items;
    }
    button.disabled = Boolean(state.wake);
    const selected = state.nodes.find((node) => node.id === selectedId);
    $("railNode").textContent = selected?.name || "local";
    const active = state.nodes.find((node) => node.id === state.node);
    $("railStatus").className = `status-dot ${active?.online ? "online" : ""}`;
    button.setAttribute("aria-label", `Switch machine (current: ${selected?.name || "local"})`);
  }

  function selectView(view) {
    stopAllRecordings();
    const dashboardId = dashboardIdFromView(view);
    if (dashboardId) {
      if (!state.dashboards.some((dashboard) => dashboard.id === dashboardId)) {
        view = "home";
      } else {
        activateDashboard(dashboardId);
      }
    }
    state.view = view;
    state.app = null;
    state.module = null;
    state.modulePath = "";
    state.overviewEditing = false;
    state.buildEditModule = null;
    if (view === "settings") state.settingsTab = "general";
    render();
    saveViewState();
  }

  function selectDashboard(id) {
    const dashboard = state.dashboards.find((entry) => entry.id === id);
    if (!dashboard) {
      toast("Dashboard not found", id, "bad");
      return;
    }
    selectView(dashboardView(id));
  }

  function selectModule(id, path = "") {
    stopAllRecordings();
    state.overviewEditing = false;
    state.buildEditModule = null;
    const module = state.modules.find((entry) => entry.id === id);
    if (!module || !module.has_page) {
      toast("No module page", "This module only provides an overview card.", "bad");
      return false;
    }
    if (!module.enabled) {
      toast("Module is disabled", "Enable it in Settings first.", "bad");
      return false;
    }
    if (path && !cleanModuleInnerPath(path)) {
      toast("Invalid module path", "The module link is not a safe in-module path.", "bad");
      return false;
    }
    state.module = id;
    state.modulePath = path;
    state.view = `module:${id}`;
    state.app = null;
    render();
    saveViewState();
    return true;
  }

  async function probeNode(nodeId) {
    try {
      const nodes = await api(`/api/v1/nodes/${encodeURIComponent(nodeId)}/probe`, { method: "POST", body: "{}" });
      if (Array.isArray(nodes)) state.nodes = nodes;
    } catch {}
    renderNodeSelect();
    return state.nodes.find((node) => node.id === nodeId);
  }

  async function switchNode(nodeId) {
    if (state.node === nodeId) return true;
    if (nodeId !== "local") {
      const target = state.nodes.find((node) => node.id === nodeId);
      if (!target?.online) return false;
    }
    state.node = nodeId;
    localStorage.setItem("orqella.node", state.node);
    state.jobs = [];
    state.jobsUpdatedAt = null;
    state.buildEditModule = null;
    await refresh();
    return state.node === nodeId;
  }

  async function openModuleViewer(payload) {
    if (!payload?.module) return false;
    if (payload.node && payload.node !== state.node && !(await switchNode(payload.node))) {
      toast("Machine unavailable", `${payload.node} is offline.`, "bad");
      return false;
    }
    return selectModule(payload.module, payload.path || "");
  }

  async function openConversationPayload(open) {
    if (!open) return false;
    if (open.external && open.url) {
      window.open(open.url, "_blank", "noopener");
      return true;
    }
    if (open.module) {
      return openModuleViewer(open);
    }
    if (open.app) {
      const node = open.app.node;
      if (node && node !== state.node && !(await switchNode(node))) {
        toast("Machine unavailable", `${node} is offline.`, "bad");
        return false;
      }
      openApp(appPayloadForSelectedNode(open.app))
        .catch((error) => toast("Could not open app", error.message, "bad"));
      return true;
    }
    return false;
  }

  let pickDirRequest = null;
  const pickDirState = { node: "local", path: "", parent: null };

  function directoryPicker(moduleId, params) {
    return new Promise((resolve) => {
      if (pickDirRequest) pickDirRequest.resolve({ cancelled: true });
      pickDirRequest = { resolve };
      const module = state.modules.find((entry) => entry.id === moduleId);
      const node = module?.remote_node || params.node || "local";
      $("pickDirTitle").textContent = params.title || "Choose a folder";
      $("pickDirModal").hidden = false;
      loadPickerDirectory(node, params.start || "");
    });
  }

  async function loadPickerDirectory(node, path) {
    pickDirState.node = node;
    $("pickDirList").innerHTML = `<p class="small muted">Loading…</p>`;
    try {
      const query = new URLSearchParams();
      if (path) query.set("path", path);
      const endpoint = node === "local"
        ? `/api/v1/fs/dirs?${query}`
        : `/api/v1/nodes/${encodeURIComponent(node)}/fs/dirs?${query}`;
      const result = await api(endpoint);
      pickDirState.path = result.path;
      pickDirState.parent = result.parent;
      $("pickDirPath").textContent = result.path;
      $("pickDirList").innerHTML = result.entries?.length
        ? result.entries.map((entry) => `<button type="button" class="pick-dir-row" data-path="${esc(entry.path)}">${esc(entry.name)}</button>`).join("")
        : `<p class="small muted">No folders here.</p>`;
      $("pickDirList").querySelectorAll("[data-path]").forEach((button) => {
        button.onclick = () => loadPickerDirectory(node, button.dataset.path);
      });
      $("pickDirUp").disabled = !result.parent;
    } catch (error) {
      $("pickDirList").innerHTML = `<p class="small bad">${esc(error.message)}</p>`;
    }
  }

  function finishDirectoryPicker(result) {
    $("pickDirModal").hidden = true;
    if (pickDirRequest) {
      pickDirRequest.resolve(result);
      pickDirRequest = null;
    }
  }

  async function openModulePath(moduleId, params) {
    const path = typeof params.path === "string" ? params.path : "";
    if (
      path
      && (!path.startsWith("/")
        || path.startsWith("//")
        || path.includes("\\")
        || path.split("/").some((part) => part === "..")
        || path.split("").some((character) => character.charCodeAt(0) < 32))
    ) {
      throw new Error("invalid module path");
    }
    const module = state.modules.find((entry) => entry.id === moduleId);
    if (!module) throw new Error("module not found");
    if (module.remote_node && module.remote_node !== state.node) {
      if (!(await switchNode(module.remote_node))) throw new Error("machine unavailable");
    }
    if (!selectModule(moduleId, path)) throw new Error("could not open the module page");
    return { ok: true, module: moduleId, path };
  }

  async function openModuleOnNode(params, caller) {
    const moduleId = typeof params.module === "string" ? params.module : "";
    if (!/^[A-Za-z0-9][A-Za-z0-9._-]{0,95}$/.test(moduleId)) {
      throw new Error("invalid module id");
    }
    let node = typeof params.node === "string" && params.node ? params.node : "local";
    const path = typeof params.path === "string" ? params.path : "";
    const wake = params.wake === true;
    if (path && !cleanModuleInnerPath(path)) {
      throw new Error("invalid module path");
    }
    // A module installed on a peer reports that peer as "local". Translate
    // that id to the peer the shell is currently viewing.
    if (node === "local" && caller?.remote_node) node = caller.remote_node;
    // Peer-relative inventory can use a node id that is not known to this
    // shell (most commonly the hub, which is "local" here). A unique machine
    // name is a safe fallback for those cross-machine cards.
    const requestedName = typeof params.node_name === "string" ? params.node_name.trim() : "";
    let target = state.nodes.find((entry) => entry.id === node);
    if (!target) {
      target = state.nodes.find((entry) => entry.link_id && entry.link_id === node);
    }
    if (!target && requestedName) {
      const matches = state.nodes.filter(
        (entry) => String(entry.name || "").toLowerCase() === requestedName.toLowerCase(),
      );
      if (matches.length === 1) target = matches[0];
    }
    if (target) node = target.id;
    let woke = false;
    if (target?.online === false) {
      if (!wake) throw new Error("machine unavailable");
      woke = await wakeAndSelect(target);
      if (!woke) throw new Error("machine did not come online");
    } else if (node !== state.node && !(await switchNode(node))) {
      throw new Error("machine unavailable");
    }
    const module = state.modules.find((entry) => entry.id === moduleId);
    if (!module) throw new Error("module is not installed on this machine");
    if (!module.has_page) throw new Error("this module only provides an overview card");
    if (!module.enabled) throw new Error("module is disabled");
    if (!selectModule(moduleId, path)) throw new Error("could not open the module page");
    return { ok: true, module: moduleId, node, path, woke };
  }

  async function handleFrameRequest(target, message, respond) {
    if (message.type !== "orqella:request") return;
    if (!frameNonceMatches(target.frame, target.surface, target.id, message.nonce)
      || !state.readyFrames.has(frameKey(target.surface, target.id))) return;
    const id = message.id;
    try {
      let response;
      if (message.method === "media.record.start") {
        response = { result: await startModuleRecording(target.id) };
      } else if (message.method === "media.record.stop") {
        response = { result: await stopModuleRecording(target.id) };
      } else if (message.method === "system.pick_directory") {
        response = { result: await directoryPicker(target.id, message.params || {}) };
      } else if (message.method === "module.open") {
        response = { result: await openModulePath(target.id, message.params || {}) };
      } else if (message.method === "modules.open") {
        const caller = state.modules.find((entry) => entry.id === target.id) || null;
        response = { result: await openModuleOnNode(message.params || {}, caller) };
      } else if (message.method === "shell.fullscreen") {
        response = {
          result: {
            ok: await setShellFullscreen(Boolean(message.params?.enabled)),
          },
        };
      } else {
        response = await rpc(target.id, message.method, message.params || {});
      }
      if (message.method === "download.prepare" && response.result?.url) {
        if (nativeDownloadsUnsupported()) {
          throw new Error(
            "Downloads are not available in the Orqella mobile app yet. Open this dashboard in a browser or use a desktop client.",
          );
        }
        const started = nativeDownload(response.result) || triggerDownload(response.result);
        if (started) {
          response.result = {
            filename: response.result.filename,
            size: response.result.size,
          };
        }
      }
      respond({ type: "orqella:response", id, ok: true, result: response.result });
      if (message.method === "app.open" && response.result?.url) {
        openApp(appPayloadForSelectedNode(response.result))
          .catch((error) => toast("Could not open app", error.message, "bad"));
      }
      if (message.method === "hooks.run" && response.result?.open) {
        await openConversationPayload(response.result.open);
      }
    } catch (error) {
      respond({ type: "orqella:response", id, ok: false, error: error.message });
    }
  }

  state.frameMessage = (frame, surface, id, message, port) => {
    handleFrameRequest({ frame, surface, id }, message, (value) => port.postMessage(value));
  };

  $("closePickDir").onclick = () => finishDirectoryPicker({ cancelled: true });
  $("pickDirCancel").onclick = () => finishDirectoryPicker({ cancelled: true });
  $("pickDirUp").onclick = () => {
    if (pickDirState.parent) loadPickerDirectory(pickDirState.node, pickDirState.parent);
  };
  $("pickDirChoose").onclick = () => finishDirectoryPicker({ path: pickDirState.path });
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && !$("pickDirModal").hidden) {
      finishDirectoryPicker({ cancelled: true });
    }
  });

  window.addEventListener("message", (event) => {
    const target = frameTarget(event.source);
    if (!target) return;
    const module = state.modules.find((entry) => entry.id === target.id);
    // Module frames are either opaque sandbox origins (legacy path) or the
    // isolated origin assigned to that module. Never trust a navigated frame.
    if (!moduleMessageAllowed(module, event.origin)) return;
    const message = event.data;
    if (!message || typeof message !== "object") return;
    if (message.type === "orqella:module-bootstrap") {
      handleModuleBootstrap(target, message, event.ports?.[0]);
      return;
    }
    if (message.type === "orqella:module-broker") {
      handleModuleBroker(target, message, event.ports?.[0]);
      return;
    }
    if (message.type === "orqella:frame-height") {
      const target = frameTarget(event.source);
      if (!target || target.surface !== "settings") return;
      const frame = state.settingsFrames.get(target.id);
      const height = Number(message.height);
      if (!frame || !Number.isFinite(height)) return;
      frame.style.height = `${Math.max(200, Math.min(20000, Math.round(height)))}px`;
      return;
    }
    if (message.type === "orqella:scroll") {
      // A module page reports whether its document is scrolled to the top so
      // the native shell can offer pull-to-refresh there too. Only the active
      // page frame may move the state.
      if (target.surface !== "page" || target.id !== state.module) return;
      if (!frameNonceMatches(target.frame, target.surface, target.id, message.nonce)) return;
      const atTop = Boolean(message.atTop);
      if (state.moduleAtTop !== atTop) {
        state.moduleAtTop = atTop;
        document.dispatchEvent(new Event("orqella:pull-refresh-sync"));
      }
      return;
    }
    if (message.type === "orqella:frame-ready") {
      if (!frameNonceMatches(target.frame, target.surface, target.id, message.nonce)) return;
      if (target.surface === "page") {
        state.moduleAtTop = true;
        document.dispatchEvent(new Event("orqella:pull-refresh-sync"));
      }
      const key = frameKey(target.surface, target.id);
      // A new document must get a new private context port. Reusing a port
      // from the previous document silently loses host API responses.
      const existing = state.framePorts?.get(key);
      if (existing) {
        existing.port.close();
        state.framePorts?.delete(key);
      }
      state.readyFrames.add(key);
      if (target.surface === "overview") sendOverviewContext(target.id);
      else if (target.surface === "settings") sendSettingsContext(target.id);
      else sendContext();
    }
  });

  $("finishOnboarding").onclick = async () => {
    try {
      await api("/api/v1/onboarding/complete", { method: "POST", body: "{}" });
      $("onboarding").hidden = true;
      toast("Welcome to Orqella", "Your local dashboard is ready.", "ok");
    } catch (error) { toast("Could not finish onboarding", error.message, "bad"); }
  };

  $("setupAgents").onclick = async () => {
    try {
      await api("/api/v1/onboarding/complete", { method: "POST", body: "{}" });
      $("onboarding").hidden = true;
      selectView("settings");
      state.settingsTab = "agents";
      render();
      saveViewState();
    } catch (error) { toast("Could not open agent settings", error.message, "bad"); }
  };

  async function applyNodeSelection(nodeId) {
    const previousModule = currentModule();
    const preserveModule = state.view.startsWith("module:") && !state.app && previousModule;
    state.node = nodeId;
    localStorage.setItem("orqella.node", state.node);
    state.jobs = [];
    state.jobsUpdatedAt = null;
    state.buildEditModule = null;
    if (!preserveModule) {
      state.view = "home";
      state.module = null;
      state.app = null;
      state.overviewEditing = false;
      $("moduleFrame").dataset.module = "";
    }
    try {
      await refresh();
    } catch (error) {
      toast("Could not load machine modules", error.message, "bad");
      state.view = "home";
      state.module = null;
      state.app = null;
      $("moduleFrame").dataset.module = "";
      render();
      saveViewState();
      return;
    }
    if (preserveModule) {
      const previousName = moduleNameKey(previousModule);
      const match = state.modules.find((module) =>
        module.enabled
        && module.has_page
        && (previousName ? moduleNameKey(module) === previousName : module.id === previousModule.id)
      );
      if (match) {
        state.module = match.id;
        state.view = `module:${match.id}`;
        state.app = null;
        render();
      } else {
        state.view = "home";
        state.module = null;
        state.app = null;
        $("moduleFrame").dataset.module = "";
        render();
      }
      saveViewState();
    }
  }

  const WAKE_TIMEOUT_MS = 60000;
  const WAKE_POLL_MS = 2000;

  function showWake(visible) {
    $("wakeModal").hidden = !visible;
  }

  async function wakeAndSelect(target) {
    if (state.wake) return false;
    const attempt = {
      node: target.id,
      name: target.name,
      previous: state.node,
    };
    state.wake = attempt;
    $("wakeTitle").textContent = `Waking ${target.name}…`;
    $("wakeHint").textContent = "Sending a wake request and waiting for the machine to come online. This can take up to two minutes.";
    showWake(true);
    renderNodeSelect();
    try {
      await api(`/api/v1/nodes/${encodeURIComponent(target.id)}/wake`, { method: "POST", body: "{}" });
    } catch (error) {
      return await finishWake(false, error.message);
    }
    const deadline = Date.now() + WAKE_TIMEOUT_MS;
    let nextProbe = 0;
    while (state.wake === attempt && Date.now() < deadline) {
      await new Promise((resolve) => setTimeout(resolve, WAKE_POLL_MS));
      if (state.wake !== attempt) return;
      if (Date.now() < nextProbe) continue;
      nextProbe = Date.now() + 5000;
      const node = await probeNode(target.id);
      if (state.wake !== attempt) return;
      if (node?.online) {
        return await finishWake(true);
      }
    }
    if (state.wake === attempt) {
      return await finishWake(false, `${target.name} did not come online.`);
    }
    return false;
  }

  async function finishWake(success, detail = "", kind = "bad", title = "Could not wake machine") {
    const attempt = state.wake;
    if (!attempt) return;
    state.wake = null;
    showWake(false);
    if (success) {
      toast("Machine awake", `${attempt.name} is online.`, "ok");
      await applyNodeSelection(attempt.node);
      return true;
    }
    const previous = state.nodes.find((node) => node.id === attempt.previous && node.online);
    state.node = previous ? attempt.previous : "local";
    localStorage.setItem("orqella.node", state.node);
    renderNodeSelect();
    render();
    const machine = state.nodes.find((node) => node.id === state.node);
    toast(title, detail || `Staying on ${machine?.name || "this machine"}.`, kind);
    return false;
  }

  $("cancelWake").addEventListener("click", () => {
    const attempt = state.wake;
    if (!attempt) return;
    const machine = state.nodes.find((node) => node.id === attempt.previous);
    finishWake(false, `Staying on ${machine?.name || "this machine"}.`, "", "Wake cancelled");
  });

  $("nodeButton").addEventListener("click", (event) => {
    event.stopPropagation();
    setNodeMenu($("nodeMenu").hidden);
  });
  $("nodeMenu").addEventListener("click", async (event) => {
    event.stopPropagation();
    const item = event.target.closest("[data-node-id]");
    if (!item) return;
    setNodeMenu(false);
    if (state.wake) return;
    let target = state.nodes.find((node) => node.id === item.dataset.nodeId);
    if (!target) {
      renderNodeSelect();
      return;
    }
    if (!target.online) {
      target = await probeNode(target.id);
      if (!target) {
        renderNodeSelect();
        return;
      }
      if (target.online) {
        await applyNodeSelection(target.id);
        return;
      }
      if (target.wake) {
        await wakeAndSelect(target);
        return;
      }
      toast("Machine offline", `No wake-on-LAN available for ${target.name}.`, "bad");
      renderNodeSelect();
      return;
    }
    await applyNodeSelection(target.id);
  });
  $("nodeMenu").addEventListener("keydown", (event) => {
    const items = [...$("nodeMenu").querySelectorAll(".machine-menu-item")];
    const index = items.indexOf(document.activeElement);
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      const next = event.key === "ArrowDown"
        ? Math.min(items.length - 1, index + 1)
        : Math.max(0, index - 1);
      items[next]?.focus();
      return;
    }
    if (event.key === "Escape") {
      event.preventDefault();
      setNodeMenu(false);
      $("nodeButton").focus();
    }
  });
  window.addEventListener("resize", () => {
    if (!$("nodeMenu").hidden) positionNodeMenu();
  });
  $("railToggle").addEventListener("click", toggleRail);
  $("mobileMenuButton").addEventListener("click", (event) => {
    event.stopPropagation();
    toggleMobileMenu();
  });
  $("mobileMenu").addEventListener("click", (event) => event.stopPropagation());
  document.addEventListener("click", () => {
    setMobileMenu(false);
    setNodeMenu(false);
  });
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape") {
      setMobileMenu(false);
      setNodeMenu(false);
      if (state.overviewEditing) setOverviewEditing(false);
      if (state.buildEditModule) {
        state.buildEditModule = null;
        if (state.view === "build") renderBuild();
      }
    }
  });
  const mobileViewport = window.matchMedia("(max-width: 680px)");
  mobileViewport.addEventListener("change", (event) => {
    if (!event.matches) setMobileMenu(false);
  });

  function renderCore() {
    const view = state.view;
    if (view === "build") return renderBuild();
    if (view === "settings") return renderSettings();
    if (dashboardIdFromView(view)) return renderDashboard();
    return Ecosystem.render();
  }

  function permissionTitle(permission) {
    if (permission === "agent") return "Runs your configured coding agent with your user privileges";
    if (permission === "backend") return "Runs a sidecar process";
    if (permission === "downloads") return "Saves files from this module's sidecar to your device";
    if (permission === "app.open") return "Opens a full app surface in a dedicated window";
    if (permission === "mcp") return "Exposes this module's declared tools to Orqella MCP clients";
    if (permission.startsWith("node.proxy.manage:")) {
      return `Changes the upstream URL for the ${permission.slice("node.proxy.manage:".length)} app proxy`;
    }
    if (permission.startsWith("node.proxy:")) {
      return `Uses the ${permission.slice("node.proxy:".length)} app proxy`;
    }
    return "";
  }

  function modulesForNode(node) {
    return (node || "local") === "local" ? state.localModules : state.modules;
  }

  function openPermissions(id, node = "local") {
    const module = modulesForNode(node).find((entry) => entry.id === id);
    if (!module) return;
    const unsandboxed = module.backend === "sidecar"
      && (module.backend_sandbox_effective ?? module.backend_sandbox) === false;
    $("permissionTitle").textContent = module.name;
    const targetName = state.nodes?.find((entry) => entry.id === node)?.name || node;
    const targetPrefix = (node || "local") === "local" ? "" : `${targetName}: `;
    $("permissionIntro").textContent = targetPrefix + (module.pending_permissions?.length
      ? "This update is asking for access that was not granted before. Review it before allowing."
      : "Choose which capabilities this module may use.");
    $("permissionList").innerHTML = (module.permissions || []).map((permission) => {
      const granted = (module.granted_permissions || []).includes(permission);
      const pending = (module.pending_permissions || []).includes(permission);
      const warning = unsandboxed && permission === "backend"
        ? `<small class="permission-warning">This sidecar runs unsandboxed as your logged-in user, outside the module sandbox. Granting backend accepts that; only do so if you trust ${esc(module.name)}.</small>`
        : "";
      return `<label class="permission-row"><input type="checkbox" data-permission="${esc(permission)}" ${granted ? "checked" : ""}><span class="perm" title="${esc(permissionTitle(permission))}">${esc(permission)}</span><span>${pending ? "newly requested — leave unchecked to deny" : granted ? "already granted" : "declared by module"}${permissionTitle(permission) ? ` · ${esc(permissionTitle(permission))}` : ""}${warning}</span></label>`;
    }).join("") || `<div class="empty">This module declares no host permissions.</div>`;
    const mcpTools = module.mcp?.enabled ? (module.mcp.tools || []) : [];
    const mcpBox = $("permissionMcpTools");
    mcpBox.hidden = mcpTools.length === 0;
    mcpBox.innerHTML = mcpTools.length
      ? `<b>Agent tools</b><p class="small muted" style="margin:6px 0 8px">Granting <span class="mono">mcp</span> exposes these tools to connected MCP clients. Mutating tools also require the dev profile.</p>${mcpTools.map((tool) => `<div class="permission-row"><span class="perm">module.${esc(module.id)}.${esc(tool.name)}</span><span>${esc(tool.description)} · ${tool.mutating ? "changes state" : "read-only"}</span></div>`).join("")}`
      : "";
    $("permissionModal").hidden = false;
    $("permissionModal").dataset.module = id;
    $("permissionModal").dataset.node = node || "local";
  }
  function closePermissions() { $("permissionModal").hidden = true; }
  $("closePermissions").onclick = closePermissions;
  $("cancelPermissions").onclick = closePermissions;
  $("permissionModal").addEventListener("click", (event) => { if (event.target === $("permissionModal")) closePermissions(); });
  $("grantPermissions").onclick = async () => {
    const id = $("permissionModal").dataset.module;
    const node = $("permissionModal").dataset.node || "local";
    const module = modulesForNode(node).find((entry) => entry.id === id);
    const permissions = [...$("permissionList").querySelectorAll("[data-permission]")].filter((box) => box.checked).map((box) => box.dataset.permission);
    const unsandboxedBackend = Boolean(
      module
      && module.backend === "sidecar"
      && (module.backend_sandbox_effective ?? module.backend_sandbox) === false
      && permissions.includes("backend")
    );
    // Checking `backend` accepts the unsandboxed warning shown in that
    // permission's description. The API still requires the explicit flag.
    const sandboxAcknowledged = unsandboxedBackend;
    try {
      await api(`/api/v1/nodes/${encodeURIComponent(node)}/modules/${encodeURIComponent(id)}/permissions`, { method: "POST", body: JSON.stringify({ permissions, sandbox_acknowledged: sandboxAcknowledged }) });
      closePermissions();
      await refresh();
      toast("Permissions saved", id, "ok");
    } catch (error) { toast("Could not save permissions", error.message, "bad"); }
  };

  const linkAccountOrigin = window.__ORQELLA_LINK_ACCOUNT_URL || "https://link.orqella.io";
  let linkRuntime = null;
  let linkCanonicalOrigin = "http://orqella.localhost:9477";
  let linkTailnetOrigin = "";

  async function updateSessionBanner() {
    try {
      const [sessionResponse, linkResponse, infoResponse, tailnetResponse] = await Promise.all([
        fetch("/__orqella/session", { cache: "no-store" }),
        fetch("/api/v1/link", { cache: "no-store" }),
        fetch("/api/v1/info", { cache: "no-store" }),
        fetch("/api/v1/tailnet", { cache: "no-store" }),
      ]);
      const status = sessionResponse.ok ? await sessionResponse.json() : {};
      linkRuntime = linkResponse.ok ? await linkResponse.json() : null;
      const info = infoResponse.ok ? await infoResponse.json() : null;
      const tailnet = tailnetResponse.ok ? await tailnetResponse.json() : null;
      linkCanonicalOrigin = String(info?.config?.origin || linkCanonicalOrigin).replace(/\/+$/, "");
      linkTailnetOrigin = String(tailnet?.serve_url || "").replace(/\/+$/, "");
      $("sessionBanner").hidden = Boolean(status.privileged) || !status.authenticated;
      const linked = Boolean(linkRuntime?.status?.enabled);
      const linkActivation = String(
        linkRuntime?.status?.activation || (linked ? "running" : "dormant"),
      );
      const linkNeedsAction =
        linkActivation === "unentitled" || linkActivation === "lapsed";
      const onCanonical = location.origin === linkCanonicalOrigin;
      const onTailnet = Boolean(linkTailnetOrigin) && location.origin === linkTailnetOrigin;
      const currentUrl = new URL(location.origin);
      let canonicalUrl = null;
      try { canonicalUrl = new URL(linkCanonicalOrigin); } catch (_) {}
      const localAlias = ["127.0.0.1", "localhost", "[::1]", "orqella.localhost"].includes(currentUrl.hostname);
      const samePort = Boolean(canonicalUrl && currentUrl.port === canonicalUrl.port);
      const localHandoff = samePort && localAlias;
      const text = $("sessionBannerText");
      const button = $("linkUnlockOpen");
      if (!text || !button) return;
      if (!linked) {
        button.hidden = true;
        text.innerHTML = linkNeedsAction
          ? `<b>Read-only session.</b> The Link account is signed in but Link is not active. Open Settings → General on the machine to manage Link.`
          : `<b>Read-only session.</b> This machine isn't linked to Orqella Link yet. Run <span class="mono">orqella open</span> and sign in from Settings → General.`;
      } else if (onCanonical || onTailnet || localHandoff) {
        button.hidden = false;
        button.textContent = onCanonical ? "Sign in with Link" : "Open linked dashboard";
        text.innerHTML = onCanonical
          ? `<b>Read-only session.</b> Sign in with Orqella Link or run <span class="mono">orqella open</span> to manage this machine.`
          : onTailnet
            ? `<b>Read-only session.</b> Sign in with Orqella Link for full control on this tailnet origin.`
            : `<b>Read-only session.</b> Sign in with Link on the canonical origin <a href="${esc(linkCanonicalOrigin)}/">${esc(linkCanonicalOrigin)}</a>.`;
      } else {
        button.hidden = true;
        text.innerHTML = `<b>Read-only session.</b> Manage Link from this machine's own Settings → General, or run <span class="mono">orqella open</span> on the machine.`;
      }
    } catch (_) {
      $("sessionBanner").hidden = true;
    }
  }

  $("linkUnlockOpen").onclick = () => {
    if (!linkRuntime?.status?.enabled) {
      toast("Link is not connected", "Run `orqella open` and sign in from Settings → General.", "bad");
      return;
    }
    const onTailnet = Boolean(linkTailnetOrigin) && location.origin === linkTailnetOrigin;
    if (location.origin !== linkCanonicalOrigin && !onTailnet) {
      let samePort = false;
      let localAlias = false;
      try {
        const current = new URL(location.origin);
        const canonical = new URL(linkCanonicalOrigin);
        samePort = current.port === canonical.port;
        localAlias = ["127.0.0.1", "localhost", "[::1]", "orqella.localhost"].includes(current.hostname);
      } catch (_) {}
      if (!samePort || !localAlias) {
        toast("Manage Link on the machine", "Open Settings → General on the machine itself.", "bad");
        return;
      }
      location.href = `${linkCanonicalOrigin}/`;
      return;
    }
    const handoffOrigin = onTailnet ? location.origin : linkCanonicalOrigin;
    const url = `${linkAccountOrigin}/login?origin=${encodeURIComponent(handoffOrigin)}`;
    window.open(url, "orqella-link-login", "popup,width=520,height=760");
  };
  const unlockLink = async (code) => {
    try {
      const response = await fetch("/__orqella/link-session", {
        method: "POST",
        cache: "no-store",
        headers: { "Content-Type": "application/json", "X-Orqella": "1" },
        body: JSON.stringify({ code }),
      });
      if (!response.ok) {
        const text = await response.text().catch(() => "");
        let detail = text;
        try { detail = JSON.parse(text).error || text; } catch (_) {}
        throw new Error(detail || `Link unlock failed (HTTP ${response.status})`);
      }
      window.__orqellaSessionReady = true;
      location.reload();
    } catch (error) {
      toast("Could not unlock", error.message, "bad");
    }
  };
  window.addEventListener("message", (event) => {
    if (event.origin !== linkAccountOrigin) return;
    const data = event.data;
    if (!data) return;
    if (data.type === "orqella-link-handoff" && typeof data.code === "string") {
      unlockLink(data.code);
    }
  });
  window.addEventListener("focus", () => {
    updateSessionBanner().catch(() => {});
  });

  // Native shells own the pull-to-refresh gesture: the dashboard's scroll
  // surface contains cross-origin module frames, so touches that start in a
  // card never reach this document. The shell watches the gesture and renders
  // the indicator; this page only reports whether a refresh is sensible and
  // whether the main scroller is already at the top. Browsers keep their own
  // pull-to-refresh, and the desktop app never sees this bridge.
  function installNativePullRefresh() {
    const native = window.OrqellaNative;
    const coreView = $("coreView");
    if (!coreView || typeof native?.setPullToRefresh !== "function") return;
    const blockers = [
      "onboarding",
      "permissionModal",
      "wakeModal",
      "pickDirModal",
      "mobileMenu",
      "nodeMenu",
    ].map((id) => $(id)).filter(Boolean);
    let scheduled = false;
    let lastState = "";
    const textInputTypes = new Set([
      "text", "search", "email", "url", "tel", "password", "number",
    ]);
    const typedIntoField = () => {
      const active = document.activeElement;
      if (!active || active === document.body) return false;
      if (active.isContentEditable) return true;
      if (active.tagName === "TEXTAREA" || active.tagName === "SELECT") return true;
      return active.tagName === "INPUT"
        && textInputTypes.has(String(active.type || "text").toLowerCase());
    };
    // Module pages are just as refreshable as the home page: the page frame
    // reports its scroll position (web/sdk.js), and the shell reloads whatever
    // surface is active.
    const moduleHost = $("moduleHost");
    const moduleActive = () => Boolean(moduleHost && !moduleHost.hidden);
    const refreshable = () => {
      if (state.overviewEditing || state.app) return false;
      if (!coreView.offsetParent && !moduleActive()) return false;
      if (blockers.some((element) => !element.hidden)) return false;
      return !typedIntoField();
    };
    const sync = () => {
      scheduled = false;
      const allowed = refreshable();
      const atTop = allowed
        && (moduleActive() ? state.moduleAtTop !== false : (coreView.scrollTop || 0) <= 1);
      const key = allowed ? (atTop ? "top" : "scrolled") : "off";
      if (key === lastState) return;
      lastState = key;
      try {
        native.setPullToRefresh({ refreshable: allowed, atTop });
      } catch (_) {}
    };
    const schedule = () => {
      if (scheduled) return;
      scheduled = true;
      if (typeof window.requestAnimationFrame === "function") {
        window.requestAnimationFrame(sync);
      } else {
        setTimeout(sync, 16);
      }
    };
    coreView.addEventListener("scroll", schedule, { passive: true });
    document.addEventListener("orqella:pull-refresh-sync", schedule);
    document.addEventListener("focusin", schedule);
    document.addEventListener("focusout", schedule);
    const observer = new MutationObserver(schedule);
    observer.observe(coreView, {
      childList: true,
      attributes: true,
      attributeFilter: ["hidden"],
    });
    for (const element of [$("moduleHost"), $("appSurface"), ...blockers]) {
      if (element) observer.observe(element, { attributes: true, attributeFilter: ["hidden"] });
    }
    schedule();
  }

  applyRail();
  installNativePullRefresh();
  (async () => {
    sessionReady = await bootstrapSession();
    window.__orqellaSessionReady = sessionReady;
    await updateSessionBanner();
    boot();
  })();
})();
