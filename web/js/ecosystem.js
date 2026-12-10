(function (global) {
  "use strict";

  // The ecosystem is the shell's home page. It used to be an overview-card
  // module; this copy reads the same inventory through the shell API so the
  // launcher works without an installed module or a sandboxed frame.
  let $;
  let esc;
  let api;
  let openModuleOnNode;

  const CACHE_KEY = "orqella.ecosystem.cache.v1";
  const PINS_KEY = "orqella.ecosystem.pins.v1";
  const PINS_SYNCED_KEY = "orqella.ecosystem.pins.synced.v1";
  const PINS_PENDING_KEY = "orqella.ecosystem.pins.pending.v1";
  const REFRESH_SECONDS = 30;
  const MODULE_ICON_EXTENSIONS = /\.(svg|png|jpe?g|gif|webp|ico)$/i;
  const HOST_GAP = 10;
  const HOST_MIN_WIDTH = 220;
  const HOST_MAX_WIDTH = 320;
  // Icon, pin, gaps, padding, borders, and a small inner-scrollbar allowance.
  const HOST_CHROME = 104;
  // A host must keep its header and three module rows visible before another
  // horizontal split is allowed.
  const HOST_MIN_HEIGHT = 240;

  const sheet = {
    context: null,
    layout: null,
    nodes: [],
    nodesError: "",
    inventory: [],
    inventoryError: "",
    errors: [],
    cache: { nodes: {} },
    pins: {},
    pinsRevision: 0,
    pinsSaving: false,
    pinsDirty: false,
    loading: false,
    loadedAt: null,
    lastLoadAt: 0,
    loadToken: 0,
    timer: null,
    statusTimer: null,
    status: null,
    opening: "",
    offlineExpanded: false,
    overlay: null,
  };

  let mounted = null;
  let measureFrame = 0;
  let globalsInstalled = false;

  function install(ctx) {
    ({ $, esc, api, openModuleOnNode } = ctx);
    if (globalsInstalled) return;
    globalsInstalled = true;
    document.addEventListener("keydown", (event) => {
      if (event.key === "Escape" && sheet.overlay && mounted?.root.isConnected) {
        closeOverlay();
      }
    });
    global.addEventListener("resize", () => scheduleMeasure());
    global.addEventListener("orientationchange", () => scheduleMeasure());
    document.addEventListener("visibilitychange", () => {
      if (!document.hidden
        && mounted?.root.isConnected
        && Date.now() - sheet.lastLoadAt > REFRESH_SECONDS * 1000) {
        load();
      }
    });
  }

  // ---------------------------------------------------------------------------
  // Formatting and safety
  // ---------------------------------------------------------------------------

  const errorText = (value) => {
    if (!value) return "Unknown error";
    if (typeof value === "string") return value;
    if (typeof value.message === "string") return value.message;
    return String(value);
  };

  const truncate = (value, limit = 140) => {
    const text = String(value ?? "").replace(/\s+/g, " ").trim();
    return text.length > limit ? `${text.slice(0, limit - 1)}…` : text;
  };

  const plural = (count, singular, many = `${singular}s`) =>
    count === 1 ? singular : many;

  const byId = (a, b) =>
    String(a?.id || "").localeCompare(String(b?.id || ""));

  const byName = (a, b) =>
    String(a?.name || "").localeCompare(String(b?.name || ""), undefined, {
      sensitivity: "base",
    });

  function formatAgo(value) {
    const parsed = Date.parse(value || "");
    if (!Number.isFinite(parsed)) return "";
    const seconds = Math.max(0, Math.round((Date.now() - parsed) / 1000));
    if (seconds < 45) return "just now";
    const minutes = Math.max(1, Math.round(seconds / 60));
    if (minutes < 60) return `${minutes}m ago`;
    const hours = Math.round(minutes / 60);
    if (hours < 24) return `${hours}h ago`;
    return `${Math.round(hours / 24)}d ago`;
  }

  function clock(value) {
    const date = value instanceof Date ? value : new Date(value || Date.now());
    if (!Number.isFinite(date.getTime())) return "";
    return date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  }

  function readJson(key, fallback) {
    try {
      const parsed = JSON.parse(global.localStorage.getItem(key) || "null");
      return parsed ?? fallback;
    } catch {
      return fallback;
    }
  }

  function writeJson(key, value) {
    try {
      global.localStorage.setItem(key, JSON.stringify(value));
      return true;
    } catch {
      return false;
    }
  }

  // ---------------------------------------------------------------------------
  // Layout
  // ---------------------------------------------------------------------------

  function mobileLayout(width) {
    if (typeof global.matchMedia === "function") {
      return global.matchMedia("(max-width: 680px)").matches;
    }
    return width <= 680;
  }

  function layoutFor(width, height) {
    let room = 0;
    if (width >= 300 && height >= 190) room = 1;
    if (
      (width >= 480 && height >= 290)
      || (width >= 640 && height >= 190)
      || (width >= 380 && height >= 420)
      || (width >= 300 && height >= 520)
    ) {
      room = 2;
    }
    if ((width >= 760 && height >= 340) || (width >= 440 && height >= 560)) {
      room = 3;
    }
    return {
      width,
      height,
      room,
      mobile: mobileLayout(width),
      pinned: room >= 1,
      // A full-page launcher keeps its machine cards at content height. The
      // former card-sized wall mode stretched rows to fill the card, which
      // leaves large empty slabs on a page with only a few machines.
      wall: false,
      foot: room >= 1,
      tileMin: room >= 3 ? 250 : room >= 2 ? 220 : 160,
    };
  }

  function applyLayout() {
    if (!mounted || !sheet.layout) return;
    const root = mounted.root;
    root.dataset.room = String(sheet.layout.room);
    root.dataset.mobile = sheet.layout.mobile ? "true" : "false";
    root.dataset.wall = sheet.layout.wall ? "true" : "false";
    mounted.els.machines.style.setProperty(
      "--tile-min",
      `${sheet.layout.tileMin}px`,
    );
  }

  // ---------------------------------------------------------------------------
  // Data
  // ---------------------------------------------------------------------------

  function compactModule(module) {
    if (!module || typeof module.id !== "string") return null;
    return {
      id: module.id,
      name: String(module.name || module.id),
      description: module.description ? String(module.description) : "",
      icon: module.icon ? String(module.icon) : null,
      has_page: module.has_page === true,
      enabled: module.enabled !== false,
    };
  }

  function normalizeCache(value) {
    const nodes = {};
    if (!value || typeof value !== "object" || !value.nodes) return { nodes };
    for (const [id, entry] of Object.entries(value.nodes)) {
      if (!id || !entry || !Array.isArray(entry.modules)) continue;
      const modules = entry.modules
        .map(compactModule)
        .filter(Boolean)
        .sort(byId);
      nodes[id] = {
        saved_at: typeof entry.saved_at === "string" ? entry.saved_at : "",
        name: typeof entry.name === "string" ? entry.name : "",
        modules,
      };
    }
    return { nodes };
  }

  function normalizePins(value) {
    if (!value || typeof value !== "object" || Array.isArray(value)) return {};
    const entries = [];
    for (const [key, at] of Object.entries(value)) {
      if (typeof key !== "string" || key.length > 240) continue;
      const parts = key.split("\u0000");
      if (parts.length !== 2 || !parts[0] || !parts[1]) continue;
      if (parts.some((part) => /[\u0000-\u001f\u007f]/.test(part))) continue;
      const timestamp = Number(at);
      entries.push([
        key,
        Number.isFinite(timestamp) && timestamp > 0 ? timestamp : Date.now(),
      ]);
    }
    entries.sort((a, b) => b[1] - a[1]);
    const pins = {};
    for (const [key, at] of entries.slice(0, 512)) pins[key] = at;
    return pins;
  }

  function pinKey(nodeId, moduleId) {
    return `${nodeId}\u0000${moduleId}`;
  }

  function isPinned(nodeId, moduleId) {
    return Object.prototype.hasOwnProperty.call(
      sheet.pins,
      pinKey(nodeId, moduleId),
    );
  }

  function usableModules(list, nodeId) {
    if (!Array.isArray(list)) return [];
    return list
      .filter((module) =>
        module
        && typeof module.id === "string"
        && module.has_page === true
        && module.enabled !== false
      )
      .map((module) => compactModule(module))
      .filter(Boolean)
      .sort((a, b) => {
        const aPin = isPinned(nodeId, a.id);
        const bPin = isPinned(nodeId, b.id);
        if (aPin !== bPin) return aPin ? -1 : 1;
        return byName(a, b);
      });
  }

  function buildNodes() {
    const liveByNode = new Map();
    for (const module of sheet.inventory) {
      if (
        !module
        || typeof module.id !== "string"
        || typeof module.node !== "string"
      ) {
        continue;
      }
      const list = liveByNode.get(module.node) || [];
      list.push(module);
      liveByNode.set(module.node, list);
    }

    const errorByNode = new Map();
    for (const entry of sheet.errors) {
      if (entry && typeof entry.node === "string") {
        errorByNode.set(entry.node, entry);
      }
    }

    const known = new Map();
    for (const node of sheet.nodes) {
      if (!node || typeof node.id !== "string") continue;
      known.set(node.id, node);
    }
    for (const nodeId of liveByNode.keys()) {
      if (known.has(nodeId)) continue;
      const sample = liveByNode.get(nodeId).find((module) => module.node_name);
      known.set(nodeId, {
        id: nodeId,
        name: sample?.node_name || nodeId,
        online: true,
        local: nodeId === "local",
      });
    }

    const nodes = [];
    for (const node of known.values()) {
      const live = liveByNode.has(node.id);
      const cached = sheet.cache.nodes[node.id];
      const raw = live ? liveByNode.get(node.id) : cached?.modules;
      const all = Array.isArray(raw) ? raw : [];
      const modules = usableModules(all, node.id).map((module) => ({
        ...module,
        node: node.id,
      }));
      const errorEntry = errorByNode.get(node.id);
      nodes.push({
        id: node.id,
        name: String(node.name || cached?.name || node.id),
        local: node.local === true || node.id === "local",
        online: node.online !== false,
        live,
        cachedAt: live ? "" : (cached?.saved_at || ""),
        checkedAt: typeof node.checked_at === "string" ? node.checked_at : "",
        error: String(errorEntry?.error || node.error || ""),
        modules,
        hiddenCount: Math.max(0, all.length - modules.length),
      });
    }

    nodes.sort((a, b) => {
      if (a.local !== b.local) return a.local ? -1 : 1;
      if (a.online !== b.online) return a.online ? -1 : 1;
      return byName(a, b);
    });
    return nodes;
  }

  function pinnedItems(nodes) {
    const found = new Map();
    for (const node of nodes) {
      for (const module of node.modules) {
        found.set(pinKey(node.id, module.id), {
          node,
          module,
          at: Number(sheet.pins[pinKey(node.id, module.id)]) || 0,
        });
      }
    }
    return Object.keys(sheet.pins)
      .filter((key) => found.has(key))
      .sort((a, b) => (found.get(a).at || 0) - (found.get(b).at || 0))
      .map((key) => found.get(key));
  }

  function summarize(nodes) {
    const online = nodes.filter((node) => node.online);
    const offline = nodes.filter((node) => !node.online);
    const apps = nodes.reduce(
      (total, node) => total + node.modules.length,
      0,
    );
    const pinned = pinnedItems(nodes);
    return { online, offline, apps, pinned, errors: sheet.errors.length };
  }

  function persistCache(nodes) {
    if (sheet.inventoryError || sheet.nodesError || !sheet.nodes.length) {
      return;
    }
    const grouped = new Map();
    for (const module of sheet.inventory) {
      if (!module || typeof module.node !== "string") continue;
      const list = grouped.get(module.node) || [];
      list.push(module);
      grouped.set(module.node, list);
    }
    const keep = new Set(sheet.nodes.map((node) => node.id));
    const next = {};
    for (const [id, entry] of Object.entries(sheet.cache.nodes || {})) {
      if (keep.has(id)) next[id] = entry;
    }
    const errorIds = new Set(
      sheet.errors.map((entry) => entry?.node).filter(Boolean),
    );
    const savedAt = new Date().toISOString();
    let changed = false;
    for (const node of nodes) {
      if (!node.online || errorIds.has(node.id)) continue;
      const modules = (grouped.get(node.id) || [])
        .map(compactModule)
        .filter(Boolean)
        .sort(byId);
      const previous = next[node.id];
      const unchanged = previous
        && JSON.stringify(previous.modules) === JSON.stringify(modules);
      const lastSaved = Date.parse(previous?.saved_at || "") || 0;
      const refreshStamp = Date.now() - lastSaved > 5 * 60 * 1000;
      if (!unchanged || refreshStamp) {
        next[node.id] = { saved_at: savedAt, name: node.name, modules };
        changed = true;
      }
    }
    if (!changed) return;
    sheet.cache = { nodes: next };
    writeJson(CACHE_KEY, sheet.cache);
  }

  function savePinsLocal() {
    if (!writeJson(PINS_KEY, sheet.pins)) {
      setStatus("Could not save pinned modules in this browser", true);
    }
  }

  function pinsMigrationDone() {
    try {
      return global.localStorage.getItem(PINS_SYNCED_KEY) === "1";
    } catch {
      return false;
    }
  }

  function markPinsMigrationDone() {
    try {
      global.localStorage.setItem(PINS_SYNCED_KEY, "1");
    } catch {}
  }

  function pinsPending() {
    try {
      return global.localStorage.getItem(PINS_PENDING_KEY) === "1";
    } catch {
      return false;
    }
  }

  function markPinsPending() {
    try {
      global.localStorage.setItem(PINS_PENDING_KEY, "1");
    } catch {}
  }

  function clearPinsPending() {
    try {
      global.localStorage.removeItem(PINS_PENDING_KEY);
    } catch {}
  }

  /// Load the daemon's shared pin list. The local cache is a fast path and a
  /// fallback; on the first run after this feature, its pins are merged into
  /// the daemon list so pins made with older clients are not lost.
  async function loadPins() {
    const local = normalizePins(readJson(PINS_KEY, {}));
    sheet.pins = local;
    const revision = sheet.pinsRevision;
    render();
    try {
      const result = await api("/api/v1/ecosystem/pins", { cache: "no-store" });
      const remote = normalizePins(result?.pins || {});
      let next = remote;
      if (pinsPending()) {
        // A previous save failed; the local map is the full desired state,
        // including removals, so push it instead of merging.
        next = local;
      } else if (!pinsMigrationDone()) {
        next = { ...remote };
        for (const [key, at] of Object.entries(local)) {
          if (!Object.prototype.hasOwnProperty.call(next, key) || at > next[key]) {
            next[key] = at;
          }
        }
      }
      if (JSON.stringify(next) !== JSON.stringify(remote)) {
        try {
          await api("/api/v1/ecosystem/pins", {
            method: "PUT",
            body: JSON.stringify({ pins: next }),
          });
          clearPinsPending();
        } catch (error) {
          markPinsPending();
          throw error;
        }
      } else {
        clearPinsPending();
      }
      markPinsMigrationDone();
      if (sheet.pinsRevision === revision) {
        sheet.pins = normalizePins(next);
        writeJson(PINS_KEY, sheet.pins);
        render();
      }
    } catch {
      // The local cache remains usable when the daemon is unreachable.
    }
  }

  /// Serialize pin saves so a rapid toggle cannot let an older request land
  /// after a newer one. The daemon list is the cross-client source of truth.
  async function syncPins() {
    if (sheet.pinsSaving) {
      sheet.pinsDirty = true;
      return;
    }
    sheet.pinsSaving = true;
    try {
      do {
        sheet.pinsDirty = false;
        const pins = sheet.pins;
        try {
          const result = await api("/api/v1/ecosystem/pins", {
            method: "PUT",
            body: JSON.stringify({ pins }),
          });
          clearPinsPending();
          if (!sheet.pinsDirty && result?.pins && typeof result.pins === "object") {
            const normalized = normalizePins(result.pins);
            sheet.pins = normalized;
            writeJson(PINS_KEY, normalized);
            render();
          }
        } catch (error) {
          markPinsPending();
          setStatus(`Could not sync pinned modules: ${errorText(error)}`, true, 5000);
        }
      } while (sheet.pinsDirty);
    } finally {
      sheet.pinsSaving = false;
      if (sheet.pinsDirty) void syncPins();
    }
  }

  // ---------------------------------------------------------------------------
  // Icons
  // ---------------------------------------------------------------------------

  function iconPath(value) {
    const icon = String(value || "").trim();
    if (!icon || icon.startsWith("/") || icon.includes("\\")) return "";
    const parts = icon.split("/");
    if (parts.some((part) => !part || part === "." || part === "..")) return "";
    if (!/^[A-Za-z0-9._ /-]+$/.test(icon) || !MODULE_ICON_EXTENSIONS.test(icon)) {
      return "";
    }
    return parts.map(encodeURIComponent).join("/");
  }

  function iconUrl(node, module) {
    const path = iconPath(module.icon);
    if (!path) return "";
    const base = node.id === "local"
      ? `/m/${encodeURIComponent(module.id)}`
      : `/n/${encodeURIComponent(node.id)}/m/${encodeURIComponent(module.id)}`;
    return `${global.location.origin}${base}/${path}`;
  }

  function initial(name) {
    return String(name || "?").trim().slice(0, 1).toUpperCase() || "?";
  }

  function renderMark(node, module) {
    const icon = node.online ? iconUrl(node, module) : "";
    return `<span class="app-mark${icon ? "" : " no-icon"}" aria-hidden="true">${icon ? `<img class="app-icon" src="${esc(icon)}" alt="" loading="lazy" data-app-icon>` : ""}<span class="app-letter">${esc(initial(module.name))}</span></span>`;
  }

  function bindAppIcons(root) {
    root.querySelectorAll("img[data-app-icon]").forEach((image) => {
      const mark = image.closest(".app-mark");
      const missing = () => mark?.classList.add("icon-missing");
      image.addEventListener("error", missing, { once: true });
      if (image.complete && image.naturalWidth === 0) missing();
    });
  }

  // ---------------------------------------------------------------------------
  // Rendering
  // ---------------------------------------------------------------------------

  function renderAppTile(node, module, { showMachine = false, overlay = false } = {}) {
    const pinned = isPinned(node.id, module.id);
    const machine = showMachine
      ? `<span class="app-machine">${esc(node.name)}</span>`
      : "";
    const title = [
      module.name,
      node.name,
      module.description,
      node.online ? "" : "Wake machine to open",
    ].filter(Boolean).join(" · ");
    return `<div class="app-tile${pinned ? " is-pinned" : ""}${node.online ? "" : " is-offline"}">
      <button class="app-open" type="button" data-open-module="${esc(module.id)}" data-node="${esc(node.id)}" title="${esc(title)}" aria-label="${esc(`Open ${module.name} on ${node.name}`)}">
        ${renderMark(node, module)}
        <span class="app-copy">
          <span class="app-name">${esc(module.name)}</span>
          ${machine}
        </span>
      </button>
      ${sheet.layout.room >= 1 || overlay ? `<button class="app-pin" type="button" data-pin-module="${esc(module.id)}" data-node="${esc(node.id)}" aria-pressed="${pinned ? "true" : "false"}" title="${esc(pinned ? "Unpin from quick access" : "Pin to quick access")}" aria-label="${esc(pinned ? `Unpin ${module.name}` : `Pin ${module.name}`)}">${pinned ? "★" : "☆"}</button>` : ""}
    </div>`;
  }

  function renderApps(node, { overlay = false } = {}) {
    if (!node.modules.length) {
      const message = node.error
        ? "No cached apps"
        : node.hiddenCount
          ? "No app pages"
          : "No apps";
      return `<span class="app-empty"${node.error ? ` title="${esc(node.error)}"` : ""}>${esc(message)}</span>`;
    }
    return `<div class="apps">${node.modules.map((module) => renderAppTile(node, module, { overlay })).join("")}</div>`;
  }

  function hostWidthFor(nodes, availableWidth) {
    const measure = mounted?.els.measure;
    let longest = 0;
    if (measure) {
      for (const node of nodes) {
        for (const module of node.modules) {
          measure.textContent = module.name || "";
          const width = measure.getBoundingClientRect().width;
          if (width > longest) longest = width;
        }
      }
      measure.textContent = "";
    }
    const minWidth = Math.min(HOST_MIN_WIDTH, availableWidth);
    const desired = Math.ceil(longest + HOST_CHROME);
    return Math.floor(
      Math.max(
        minWidth,
        Math.min(HOST_MAX_WIDTH, desired, availableWidth),
      ),
    );
  }

  function balancedRowSizes(total, rows) {
    const base = Math.floor(total / rows);
    const extra = total % rows;
    return Array.from({ length: rows }, (_, index) =>
      base + (index < extra ? 1 : 0)
    );
  }

  function renderHostBoard(online, els) {
    els.machines.className = "machines host-board";
    const availableWidth = Math.max(1, els.machines.clientWidth - 2);
    const availableHeight = Math.max(1, els.machines.clientHeight || 1);
    const hostWidth = hostWidthFor(online, availableWidth);
    const columns = Math.max(
      1,
      Math.floor((availableWidth + HOST_GAP) / (hostWidth + HOST_GAP)),
    );
    const totalRows = Math.max(1, Math.ceil(online.length / columns));
    const maxRows = Math.max(
      1,
      Math.floor((availableHeight + HOST_GAP) / (HOST_MIN_HEIGHT + HOST_GAP)),
    );
    const visibleRows = Math.min(totalRows, maxRows);
    const rowHeight = Math.max(
      HOST_MIN_HEIGHT,
      (availableHeight - HOST_GAP * (visibleRows - 1)) / visibleRows,
    );
    const sizes = balancedRowSizes(online.length, totalRows);
    let offset = 0;
    const rows = sizes.map((size, index) => {
      const group = online.slice(offset, offset + size);
      offset += size;
      const height = index < visibleRows ? rowHeight : HOST_MIN_HEIGHT;
      return `<div class="host-row" style="--row-max-height:${Math.floor(height)}px">${group.map(renderMachine).join("")}</div>`;
    }).join("");
    els.machines.style.setProperty("--host-width", `${hostWidth}px`);
    els.machines.innerHTML = rows;
    bindAppIcons(els.machines);
  }

  function renderPinned(summary) {
    const els = mounted.els;
    if (!sheet.layout.pinned || !summary.pinned.length) {
      els.pinned.hidden = true;
      els.pinned.innerHTML = "";
      return;
    }
    els.pinned.hidden = false;
    els.pinned.innerHTML = `<div class="pinned-label">Pinned</div><div class="pinned-grid">${summary.pinned.map(({ node, module }) => renderAppTile(node, module, { showMachine: true })).join("")}</div>`;
    bindAppIcons(els.pinned);
  }

  function machineState(node) {
    return !node.online ? "offline" : node.error ? "warn" : "online";
  }

  function renderMachine(node) {
    const stateName = machineState(node);
    const count = node.modules.length;
    const countLabel = sheet.layout.room >= 3
      ? `${count} ${plural(count, "app")}`
      : String(count);
    const title = [
      node.name,
      node.local ? "this machine" : "",
      `${count} ${plural(count, "app")}`,
      node.error || "",
      node.cachedAt && !node.online ? `cached ${formatAgo(node.cachedAt)}` : "",
    ].filter(Boolean).join(" · ");
    return `<article class="machine" data-state="${stateName}" title="${esc(title)}">
      <header class="machine-head">
        <span class="status-dot ${stateName}"></span>
        <span class="machine-name">${esc(node.name)}</span>
        ${node.local ? '<span class="machine-tag">this machine</span>' : ""}
        <span class="machine-spacer"></span>
        <span class="machine-count" title="${esc(`${count} ${plural(count, "app")}`)}">${esc(countLabel)}</span>
      </header>
      ${node.error && !node.modules.length
        ? `<span class="app-empty" title="${esc(node.error)}">modules unavailable</span>`
        : renderApps(node)}
    </article>`;
  }

  function renderMachineRow(node) {
    const count = node.modules.length;
    return `<button class="machine-row" type="button" data-machine-overlay="${esc(node.id)}" title="${esc(`Open all ${count} apps on ${node.name}`)}">
      <span class="status-dot ${machineState(node)}"></span>
      <span class="machine-name">${esc(node.name)}</span>
      ${node.local ? '<span class="machine-tag">this machine</span>' : ""}
      <span class="machine-spacer"></span>
      <span class="machine-count">${count}</span>
      <span class="machine-chevron" aria-hidden="true">›</span>
    </button>`;
  }

  function renderMachines(nodes) {
    const els = mounted.els;
    const online = nodes.filter((node) => node.online);
    if (!online.length) {
      els.machines.className = "machines";
      els.machines.innerHTML = `<div class="empty eco-empty">${esc(emptyMessage())}</div>`;
      return;
    }
    if (sheet.layout.mobile || sheet.layout.room === 0) {
      if (sheet.layout.room === 0) {
        els.machines.className = "machines is-list";
        els.machines.innerHTML = online.map(renderMachineRow).join("");
        return;
      }
      els.machines.className = "machines";
      els.machines.innerHTML = online.map(renderMachine).join("");
      bindAppIcons(els.machines);
      return;
    }
    renderHostBoard(online, els);
  }

  function renderOffline(nodes) {
    const els = mounted.els;
    const offline = nodes.filter((node) => !node.online);
    if (!offline.length) {
      els.offline.hidden = true;
      els.offlineBody.hidden = true;
      sheet.offlineExpanded = false;
      return;
    }
    els.offline.hidden = false;
    els.offlineCount.textContent = String(offline.length);
    els.offlineToggle.setAttribute(
      "aria-expanded",
      sheet.offlineExpanded ? "true" : "false",
    );
    els.offlineToggle.querySelector(".offline-chevron").textContent =
      sheet.offlineExpanded ? "⌄" : "›";
    els.offlineBody.hidden = !sheet.offlineExpanded;
    if (!sheet.offlineExpanded) {
      els.offlineBody.innerHTML = "";
      return;
    }
    els.offlineBody.innerHTML = offline.map((node) => {
      const checked = node.checkedAt
        ? `last checked ${formatAgo(node.checkedAt)}`
        : "offline";
      const cached = node.cachedAt
        ? `snapshot ${formatAgo(node.cachedAt)}`
        : "no cached apps";
      return `<article class="offline-machine" data-state="${node.error ? "warn" : "offline"}">
        <header class="offline-machine-head">
          <span class="status-dot ${node.error ? "warn" : "offline"}"></span>
          <span class="machine-name">${esc(node.name)}</span>
          <span class="machine-spacer"></span>
          <span class="offline-meta" title="${esc(node.error || "")}">${esc(checked)} · ${esc(cached)}</span>
        </header>
        ${node.modules.length
          ? renderApps(node, { overlay: true })
          : `<span class="app-empty" title="${esc(node.error || "")}">${node.cachedAt ? "No cached app pages" : "No cached apps yet"}</span>`}
        ${node.modules.length ? '<span class="offline-hint">Opening starts the standard wake-up flow.</span>' : ""}
      </article>`;
    }).join("");
    bindAppIcons(els.offlineBody);
  }

  function renderFoot(summary) {
    const els = mounted.els;
    if (!sheet.layout.foot) {
      els.foot.hidden = true;
      return;
    }
    els.foot.hidden = false;
    let text = sheet.status?.text || "";
    let bad = Boolean(sheet.status?.bad);
    if (!text) {
      if (sheet.inventoryError) {
        text = "Module inventory unavailable";
        bad = true;
      } else if (sheet.errors.length) {
        text = `${sheet.errors.length} ${plural(sheet.errors.length, "machine")} could not be read`;
        bad = true;
      } else if (summary.offline.length) {
        text = `${summary.offline.length} offline · open the footer to wake`;
      } else {
        text = "All machines live";
      }
    }
    els.status.textContent = text;
    els.status.className = `eco-status${bad ? " bad" : ""}`;
    els.status.title = [
      text,
      sheet.inventoryError,
      ...sheet.errors.map((entry) =>
        `${entry.name || entry.node}: ${entry.error || "error"}`
      ),
    ].filter(Boolean).join("\n");
    els.cadence.textContent = `every ${REFRESH_SECONDS}s`;
  }

  function renderOverlay(nodes) {
    const els = mounted.els;
    if (!sheet.overlay) {
      els.overlay.hidden = true;
      els.overlayBody.innerHTML = "";
      return;
    }
    const node = nodes.find((entry) => entry.id === sheet.overlay.nodeId);
    if (!node) {
      sheet.overlay = null;
      els.overlay.hidden = true;
      return;
    }
    els.overlayTitle.textContent = node.name;
    els.overlayBody.innerHTML = node.modules.length
      ? `<div class="overlay-apps">${node.modules.map((module) => renderAppTile(node, module, { overlay: true })).join("")}</div>`
      : '<div class="empty eco-empty">No app pages available on this machine.</div>';
    els.overlay.hidden = false;
    bindAppIcons(els.overlayBody);
  }

  function emptyMessage() {
    if (sheet.nodesError) {
      return `Could not read machines. ${truncate(sheet.nodesError)}`;
    }
    if (sheet.inventoryError) {
      return "Module inventory unavailable. Update Orqella or check the daemon.";
    }
    if (sheet.loading || !sheet.loadedAt) return "Reading machines…";
    return "No machines reported.";
  }

  function renderSummary(nodes, summary) {
    const els = mounted.els;
    if (sheet.status?.text && !sheet.layout.foot) {
      els.summary.textContent = sheet.status.text;
      els.summary.className = `eco-summary${sheet.status.bad ? " bad" : ""}`;
      els.summary.title = sheet.status.text;
      return;
    }
    let text;
    let tone = "";
    if (!nodes.length && sheet.nodesError) {
      text = "Machine list unavailable";
      tone = "bad";
    } else if (!nodes.length && sheet.inventoryError) {
      text = "Module inventory unavailable";
      tone = "bad";
    } else if (!nodes.length && (sheet.loading || !sheet.loadedAt)) {
      text = "Reading the ecosystem…";
    } else if (!nodes.length) {
      text = "No machines reported";
    } else if (sheet.inventoryError) {
      text = `${summary.online.length}/${nodes.length} online · inventory unavailable`;
      tone = "warn";
    } else {
      const parts = [
        `${summary.online.length}/${nodes.length} online`,
        `${summary.apps} ${plural(summary.apps, "app")}`,
      ];
      if (summary.pinned.length) parts.push(`${summary.pinned.length} pinned`);
      text = parts.join(" · ");
    }
    els.summary.textContent = text;
    els.summary.className = `eco-summary${tone ? ` ${tone}` : ""}`;
    els.summary.title = [text, sheet.nodesError, sheet.inventoryError]
      .filter(Boolean)
      .join("\n");
  }

  function renderUpdated() {
    if (!mounted) return;
    mounted.els.updated.textContent = sheet.loading
      ? "refreshing…"
      : sheet.loadedAt
        ? `updated ${clock(sheet.loadedAt)}`
        : "";
  }

  function render() {
    if (!mounted || !sheet.layout) return;
    if (sheet.status?.until && Date.now() > sheet.status.until) {
      sheet.status = null;
    }
    applyLayout();
    const nodes = buildNodes();
    const summary = summarize(nodes);
    renderSummary(nodes, summary);
    renderUpdated();
    renderPinned(summary);
    renderOffline(nodes);
    renderFoot(summary);
    renderMachines(nodes);
    renderOverlay(nodes);
    mounted.els.refresh.disabled = sheet.loading;
    mounted.els.refresh.classList.toggle("is-loading", sheet.loading);
    mounted.els.machines.setAttribute(
      "aria-busy",
      sheet.loading || Boolean(sheet.opening) ? "true" : "false",
    );
  }

  function setStatus(text, bad = false, ttl = 0) {
    global.clearTimeout(sheet.statusTimer);
    sheet.status = text
      ? { text, bad, until: ttl ? Date.now() + ttl : 0 }
      : null;
    if (sheet.status && ttl) {
      sheet.statusTimer = global.setTimeout(() => {
        sheet.status = null;
        render();
      }, ttl);
    }
    render();
  }

  // ---------------------------------------------------------------------------
  // Loading
  // ---------------------------------------------------------------------------

  async function fetchInventory() {
    const rawNodes = await api("/api/v1/nodes");
    const nodes = Array.isArray(rawNodes) ? rawNodes : [];
    const modules = [];
    const errors = [];
    await Promise.all(
      nodes
        .filter((node) => node && typeof node.id === "string" && node.online !== false)
        .map(async (node) => {
          try {
            const list = await api(
              `/api/v1/nodes/${encodeURIComponent(node.id)}/modules`,
            );
            for (const module of Array.isArray(list) ? list : []) {
              if (module && typeof module.id === "string") {
                modules.push({ ...module, node: node.id, node_name: node.name });
              }
            }
          } catch (error) {
            errors.push({
              node: node.id,
              name: node.name || node.id,
              error: errorText(error),
            });
          }
        }),
    );
    return { nodes, modules, errors };
  }

  async function load() {
    if (sheet.loading) return;
    if (
      mounted
      && (mounted.els.machines.contains(document.activeElement)
        || mounted.els.overlay.contains(document.activeElement))
    ) {
      schedule();
      return;
    }
    sheet.loading = true;
    sheet.status = null;
    global.clearTimeout(sheet.statusTimer);
    render();
    const token = ++sheet.loadToken;
    try {
      const result = await fetchInventory();
      if (token !== sheet.loadToken) return;
      sheet.nodes = result.nodes;
      sheet.nodesError = "";
      sheet.inventory = result.modules;
      sheet.errors = result.errors;
      sheet.inventoryError = "";
    } catch (error) {
      if (token !== sheet.loadToken) return;
      sheet.nodesError = errorText(error);
      sheet.inventory = [];
      sheet.errors = [];
      sheet.inventoryError = sheet.nodesError;
    } finally {
      if (token === sheet.loadToken) {
        sheet.loading = false;
        sheet.loadedAt = new Date();
        sheet.lastLoadAt = Date.now();
        const nodes = buildNodes();
        if (!sheet.nodesError && !sheet.inventoryError) persistCache(nodes);
        render();
        schedule();
      }
    }
  }

  function schedule() {
    global.clearTimeout(sheet.timer);
    sheet.timer = global.setTimeout(() => {
      if (!mounted || !mounted.root.isConnected || $("coreView").hidden) {
        schedule();
        return;
      }
      if (document.hidden) {
        schedule();
        return;
      }
      load();
    }, REFRESH_SECONDS * 1000);
  }

  // ---------------------------------------------------------------------------
  // Interactions
  // ---------------------------------------------------------------------------

  function nodeById(id) {
    return buildNodes().find((node) => node.id === id) || null;
  }

  function moduleFor(node, id) {
    return node?.modules.find((module) => module.id === id) || null;
  }

  async function openModule(node, module) {
    if (!node || !module || sheet.opening) return;
    const wake = !node.online;
    sheet.opening = pinKey(node.id, module.id);
    setStatus(wake ? `Waking ${node.name}…` : `Opening ${module.name}…`);
    try {
      await openModuleOnNode({
        module: module.id,
        node: node.id,
        node_name: node.name,
        path: "/",
        wake,
      });
      setStatus(`Opened ${module.name} on ${node.name}`, false, 2500);
    } catch (error) {
      setStatus(`Could not open ${module.name}: ${errorText(error)}`, true);
    } finally {
      sheet.opening = "";
      render();
    }
  }

  function togglePin(node, module) {
    const key = pinKey(node.id, module.id);
    const next = { ...sheet.pins };
    if (Object.prototype.hasOwnProperty.call(next, key)) delete next[key];
    else next[key] = Date.now();
    sheet.pins = next;
    sheet.pinsRevision += 1;
    render();
    savePinsLocal();
    void syncPins();
  }

  function closeOverlay() {
    if (!sheet.overlay) return;
    sheet.overlay = null;
    render();
  }

  function handleClick(event) {
    const target = event.target;
    if (!(target instanceof Element)) return;
    const pin = target.closest("[data-pin-module]");
    if (pin) {
      event.preventDefault();
      const node = nodeById(pin.dataset.node);
      const module = moduleFor(node, pin.dataset.pinModule);
      if (node && module) togglePin(node, module);
      return;
    }
    const open = target.closest("[data-open-module]");
    if (open) {
      event.preventDefault();
      const node = nodeById(open.dataset.node);
      const module = moduleFor(node, open.dataset.openModule);
      if (node && module) void openModule(node, module);
      return;
    }
    const machineOverflow = target.closest("[data-machine-overlay]");
    if (machineOverflow) {
      sheet.overlay = {
        nodeId: machineOverflow.dataset.machineOverlay,
      };
      render();
      return;
    }
    if (target.closest("[data-overlay-close]")) {
      closeOverlay();
    }
  }

  function measure() {
    if (!mounted || !mounted.root.isConnected) return;
    const next = layoutFor(mounted.root.clientWidth, mounted.root.clientHeight);
    const previous = sheet.layout;
    const sizeChanged = Boolean(previous)
      && (Math.abs(next.width - previous.width) >= 8
        || Math.abs(next.height - previous.height) >= 8);
    const changed = !previous
      || next.room !== previous.room
      || next.mobile !== previous.mobile
      || next.pinned !== previous.pinned
      || next.wall !== previous.wall
      || next.foot !== previous.foot
      || sizeChanged;
    sheet.layout = next;
    applyLayout();
    if (changed) render();
  }

  function scheduleMeasure() {
    if (measureFrame) return;
    measureFrame = global.requestAnimationFrame(() => {
      measureFrame = 0;
      measure();
    });
  }

  // ---------------------------------------------------------------------------
  // Mounting
  // ---------------------------------------------------------------------------

  const markup = `
    <section class="eco" id="ecosystem" aria-label="Ecosystem">
      <header class="eco-head">
        <p class="eco-summary" id="ecoSummary">Reading machines…</p>
        <div class="eco-tools">
          <span class="eco-updated" id="ecoUpdated"></span>
          <button class="icon-button eco-refresh" id="ecoRefresh" type="button" title="Refresh ecosystem" aria-label="Refresh ecosystem">↻</button>
        </div>
      </header>
      <section class="pinned" id="ecoPinned" hidden aria-label="Pinned modules"></section>
      <section class="machines" id="ecoMachines" aria-live="polite" aria-busy="true">
        <div class="empty eco-empty">Reading machines…</div>
      </section>
      <section class="offline" id="ecoOffline" hidden>
        <button class="offline-toggle" id="ecoOfflineToggle" type="button" aria-expanded="false">
          <span class="status-dot"></span>
          <span>Offline machines</span>
          <span class="offline-count" id="ecoOfflineCount"></span>
          <span class="offline-chevron" aria-hidden="true">›</span>
        </button>
        <div class="offline-body" id="ecoOfflineBody" hidden></div>
      </section>
      <footer class="eco-foot" id="ecoFoot" hidden>
        <span class="eco-status" id="ecoStatus"></span>
        <span class="eco-cadence" id="ecoCadence"></span>
      </footer>
      <div class="eco-overlay" id="ecoOverlay" hidden>
        <div class="eco-sheet" role="dialog" aria-modal="true" aria-labelledby="ecoOverlayTitle">
          <header class="eco-sheet-head">
            <div>
              <p class="eyebrow">Modules</p>
              <h2 id="ecoOverlayTitle">All modules</h2>
            </div>
            <button class="icon-button" id="ecoOverlayClose" type="button" aria-label="Close">×</button>
          </header>
          <div class="eco-sheet-body" id="ecoOverlayBody"></div>
        </div>
      </div>
    </section>`;

  function mount() {
    if (mounted?.observer) mounted.observer.disconnect();
    const core = $("coreView");
    core.classList.add("is-ecosystem");
    core.innerHTML = markup;
    const els = {
      root: document.getElementById("ecosystem"),
      summary: document.getElementById("ecoSummary"),
      updated: document.getElementById("ecoUpdated"),
      refresh: document.getElementById("ecoRefresh"),
      pinned: document.getElementById("ecoPinned"),
      machines: document.getElementById("ecoMachines"),
      offline: document.getElementById("ecoOffline"),
      offlineToggle: document.getElementById("ecoOfflineToggle"),
      offlineCount: document.getElementById("ecoOfflineCount"),
      offlineBody: document.getElementById("ecoOfflineBody"),
      foot: document.getElementById("ecoFoot"),
      status: document.getElementById("ecoStatus"),
      cadence: document.getElementById("ecoCadence"),
      overlay: document.getElementById("ecoOverlay"),
      overlayTitle: document.getElementById("ecoOverlayTitle"),
      overlayBody: document.getElementById("ecoOverlayBody"),
      overlayClose: document.getElementById("ecoOverlayClose"),
    };
    const measure = document.createElement("span");
    measure.className = "app-name host-measure";
    measure.setAttribute("aria-hidden", "true");
    els.root.appendChild(measure);
    els.measure = measure;
    mounted = { root: els.root, els, observer: null };

    els.refresh.addEventListener("click", () => {
      if (!sheet.loading) load();
    });
    els.offlineToggle.addEventListener("click", () => {
      sheet.offlineExpanded = !sheet.offlineExpanded;
      render();
    });
    els.overlayClose.addEventListener("click", closeOverlay);
    let overlayBackdropPress = false;
    els.overlay.addEventListener("pointerdown", (event) => {
      overlayBackdropPress = event.target === els.overlay;
    });
    els.overlay.addEventListener("pointercancel", () => {
      overlayBackdropPress = false;
    });
    els.overlay.addEventListener("click", (event) => {
      const shouldClose = overlayBackdropPress && event.target === els.overlay;
      overlayBackdropPress = false;
      if (shouldClose) closeOverlay();
    });
    els.root.addEventListener("click", handleClick);

    if (typeof ResizeObserver === "function") {
      mounted.observer = new ResizeObserver(() => scheduleMeasure());
      mounted.observer.observe(els.root);
    }

    sheet.cache = normalizeCache(readJson(CACHE_KEY, { nodes: {} }));
    sheet.pins = normalizePins(readJson(PINS_KEY, {}));
    sheet.layout = layoutFor(els.root.clientWidth, els.root.clientHeight);
    applyLayout();
    render();
    void loadPins();
    schedule();
    if (!sheet.loadedAt || Date.now() - sheet.lastLoadAt > REFRESH_SECONDS * 1000) {
      load();
    }
  }

  function renderView() {
    const core = $("coreView");
    core.classList.add("is-ecosystem");
    if (mounted && mounted.root.isConnected) {
      applyLayout();
      render();
      if (!sheet.loadedAt || Date.now() - sheet.lastLoadAt > REFRESH_SECONDS * 1000) {
        load();
      }
      return;
    }
    mount();
  }

  global.OrqellaEcosystem = { install, render: renderView };
})(typeof window !== "undefined" ? window : globalThis);
