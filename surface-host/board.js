import { dashboardCards, readWorkspace } from "./workspace.js";

const integer = (value, min, max, fallback) =>
  Number.isInteger(value) ? Math.max(min, Math.min(max, value)) : fallback;

// Project the saved desktop grid without writing a viewport-specific layout.
// CSS placement/order changes preserve iframe documents on older WebViews too.
function place(cards, layout, width, compact) {
  const authored = integer(layout.columns, 1, 12, 4);
  const columns = compact ? 1 : Math.max(1, Math.min(authored, Math.floor((width + 13) / 109)));
  const placed = [];
  const overlaps = rect => placed.some(other => rect.x < other.x + other.width &&
    rect.x + rect.width > other.x && rect.y < other.y + other.height && rect.y + rect.height > other.y);
  for (const card of cards) {
    const stored = layout.sizes?.[card.key] || {};
    const full = stored.width === "full" || layout.fullWidth?.includes(card.key);
    const span = integer(stored.width ?? card.module?.overview_width, 1, authored, Math.min(2, authored));
    const size = {
      width: compact || full ? columns : Math.max(1, Math.round(span * columns / authored)),
      height: integer(stored.height ?? card.module?.overview_height, 1, 24, 3),
    };
    const saved = layout.positions?.[card.key];
    let rect = !compact && Number.isInteger(saved?.x) && saved.x >= 0 &&
      Number.isInteger(saved?.y) && saved.y >= 0
      ? { ...size, x: Math.round(saved.x * columns / authored), y: Math.min(saved.y, 10000) } : null;
    if (!rect || rect.x + rect.width > columns || overlaps(rect)) {
      search: for (let y = 0; ; y++) {
        for (let x = 0; x <= columns - size.width; x++) {
          rect = { ...size, x, y };
          if (!overlaps(rect)) break search;
        }
      }
    }
    placed.push({ ...rect, key: card.key });
  }
  return { columns, placed };
}

export function createBoard({ root, hub, id, mountCard, message, ready }) {
  const cards = new Map();
  const details = new Map();
  const grid = document.createElement("section");
  grid.className = "board-grid";
  grid.setAttribute("aria-label", "Board cards");
  const refreshButton = document.querySelector("#refreshBoard");
  let disposed = false, running, timer, snapshot, detail;
  root.classList.add("board");
  root.setAttribute("aria-label", "Board");
  root.append(grid);
  refreshButton.hidden = false;

  function closeDetail(remember = false) {
    if (detail) {
      detail.element.hidden = true;
      detail.view?.present?.(false);
    }
    detail = undefined;
    grid.hidden = false;
    if (remember) history.pushState({ ...history.state, orqellaDetail: null }, "");
  }
  function removeDetail(key) {
    const cached = details.get(key);
    if (detail === cached) closeDetail();
    cached?.view?.dispose(); cached?.element.remove(); details.delete(key);
  }
  function openDetail(card, path = "/", remember = true) {
    if (!card.module?.has_page) throw new Error("This card has no page.");
    const cached = details.get(card.key);
    if (cached && path !== "/" && cached.path !== path) {
      if (!confirm("Open a different app page? Copy any unsaved work first.")) return;
      removeDetail(card.key);
    }
    closeDetail();
    if (remember) history.pushState({ ...history.state, orqellaDetail: card.key }, "");
    if (details.has(card.key)) {
      detail = details.get(card.key);
      detail.element.hidden = false; detail.view?.present?.(true);
      grid.hidden = true;
      return;
    }
    const element = document.createElement("section");
    element.className = "board-detail";
    const back = document.createElement("button");
    back.textContent = "Back to board";
    const status = document.createElement("p");
    status.setAttribute("role", "status");
    const body = document.createElement("div");
    element.append(back, status, body);
    root.append(element);
    grid.hidden = true;
    detail = { key: card.key, element, path };
    details.set(card.key, detail);
    back.onclick = () => { closeDetail(true); cards.get(card.key)?.open.focus(); };
    detail.view = mountCard(body, {
      node: card.node, module: card.module, surface: "page", path,
      recoverySlot: `detail:${card.key}`,
      open: next => openDetail(card, next),
      event: type => showStatus(status, type),
    });
  }
  function showStatus(status, type) {
    const messages = {
      paused: "Connection interrupted. This card is paused.",
      replaced: "This app changed. Copy unsaved work before reopening the board.",
      error: "This card could not open.", timeout: "This card could not finish opening.",
      unavailable: "This card is no longer available.", closed: "This card is closed.",
      ready: "", resumed: "",
    };
    if (Object.hasOwn(messages, type)) {
      status.textContent = messages[type];
      status.hidden = !messages[type];
    }
    if (type === "ready" || type === "resumed") ready();
  }
  function layout() {
    if (!snapshot || disposed) return;
    const compact = matchMedia("(max-width: 680px)").matches;
    const profile = snapshot.layouts[compact ? "mobile" : "desktop"] || {};
    const ordered = dashboardCards(snapshot.board, snapshot.inventories, profile);
    const { columns, placed } = place(ordered, profile, root.clientWidth - 26, compact);
    grid.style.gridTemplateColumns = `repeat(${columns}, minmax(0, 1fr))`;
    placed.forEach((position, index) => {
      const element = cards.get(position.key)?.element;
      if (!element) return;
      element.style.order = index;
      element.style.gridColumn = `${position.x + 1} / span ${position.width}`;
      element.style.gridRow = `${position.y + 1} / span ${position.height}`;
    });
  }
  async function update() {
    // Confirm the board before any module reads. A failed read is never deletion.
    const workspace = await readWorkspace(hub);
    if (disposed || hub.state.phase !== "authorized") return;
    const board = workspace.dashboards.find(board => board.id === id);
    if (!board) {
      closeDetail();
      for (const key of details.keys()) removeDetail(key);
      for (const card of cards.values()) card.view?.dispose();
      cards.clear();
      grid.replaceChildren();
      snapshot = undefined;
      message("This board is no longer available. Check the bookmark or open Home.");
      return;
    }
    const owners = new Set();
    if (board.id === "dashboard-default" && board.fixedCards !== true) owners.add("local");
    for (const [key, shown] of Object.entries(board.visible)) {
      if (shown) owners.add(key.includes(":") ? key.split(":")[0] : "local");
    }
    const nodes = await hub.nodes();
    const failed = new Set();
    const inventories = new Map(await Promise.all([...owners].map(async owner => {
      const node = nodes.find(node => node.id === owner && !node.access_denied);
      if (!node) { failed.add(owner); return [owner, []]; }
      try {
        return [owner, (await hub.target(owner).modules()).filter(module => owner === "local" || module.node_scope !== "hub")];
      } catch {
        // Keep known cards in the layout while their Kit permission watch pauses
        // the document. No cached inventory is used to mount a new document.
        failed.add(owner);
        return [owner, []];
      }
    })));
    if (disposed || hub.state.phase !== "authorized") return;
    const next = dashboardCards(board, inventories);
    // Preserve implicit default cards if inventory was temporarily unavailable.
    for (const [key, card] of cards) {
      if (!next.some(item => item.key === key) && board.id === "dashboard-default" &&
          board.fixedCards !== true && card.node?.id === "local" &&
          !Object.hasOwn(board.visible, key) && failed.has("local")) {
        next.push({ key, node: "local", id: card.module.id, module: null });
      }
    }
    const keys = new Set(next.map(card => card.key));
    for (const [key, card] of cards) {
      if (keys.has(key)) continue;
      removeDetail(key);
      card.view?.dispose();
      card.element.remove();
      cards.delete(key);
    }
    for (const entry of next) {
      let card = cards.get(entry.key);
      if (!card) {
        const element = document.createElement("article");
        element.dataset.card = entry.key;
        const heading = document.createElement("header");
        const name = document.createElement("h2");
        const open = document.createElement("button");
        open.textContent = "Open";
        open.hidden = true;
        const status = document.createElement("p");
        status.setAttribute("role", "status");
        const body = document.createElement("div");
        body.className = "card-body";
        heading.append(name, open);
        element.append(heading, status, body);
        grid.append(element);
        card = { element, name, open, status, body };
        cards.set(entry.key, card);
      }
      card.open.disabled = !entry.module;
      if (card.view && entry.module) card.module = entry.module;
      if (!card.view) {
        const node = nodes.find(node => node.id === entry.node && !node.access_denied);
        card.name.textContent = `${entry.module?.name || entry.id} · ${node?.name || entry.node}`;
        card.status.hidden = false;
        card.status.textContent = "This card is unavailable. Check its computer and access.";
        if (entry.module && node) {
          card.module = entry.module;
          card.node = node;
          card.key = entry.key;
          card.open.hidden = !entry.module.has_page;
          card.open.onclick = () => openDetail(card);
          card.status.textContent = "Opening card…";
          card.view = mountCard(card.body, {
            node, module: entry.module, surface: "overview",
            open: path => openDetail(card, path),
            event: type => showStatus(card.status, type),
          });
        }
      }
    }
    // Retained default cards need a layout slot even during failed inventory.
    const visible = { ...board.visible };
    for (const entry of next) visible[entry.key] = true;
    snapshot = { board: { ...board, visible }, inventories, layouts: workspace.layouts[id] || {} };
    document.title = `${board.name} · Orqella`;
    document.querySelector("h1").textContent = board.name;
    message(next.length ? "" : "This board has no cards. Add cards in Home’s board settings.");
    layout();
    if (!detail && typeof history.state?.orqellaDetail === "string") {
      const card = cards.get(history.state.orqellaDetail);
      if (card?.module?.has_page) openDetail(card, "/", false);
    }
    ready();
  }
  function refresh() {
    if (disposed) return Promise.resolve();
    if (running) return running;
    clearTimeout(timer);
    running = update().catch(() => {
      if (!disposed && hub.state.phase === "authorized") message("Could not refresh the board. Your open cards are retained.", "Check connection");
    }).finally(() => {
      running = undefined;
      if (!disposed) timer = setTimeout(refresh, 3000);
    });
    return running;
  }
  refreshButton.onclick = refresh;
  window.addEventListener("resize", layout);
  const historyChanged = () => {
    const card = cards.get(history.state?.orqellaDetail);
    if (card?.module?.has_page) openDetail(card, "/", false);
    else closeDetail();
  };
  window.addEventListener("popstate", historyChanged);
  return {
    refresh,
    dispose() {
      disposed = true;
      clearTimeout(timer);
      window.removeEventListener("resize", layout);
      window.removeEventListener("popstate", historyChanged);
      refreshButton.hidden = true;
      refreshButton.onclick = null;
      closeDetail();
      for (const key of details.keys()) removeDetail(key);
      for (const card of cards.values()) card.view?.dispose();
      cards.clear();
      grid.remove();
      root.classList.remove("board");
    },
  };
}
