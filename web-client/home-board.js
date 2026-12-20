import { mount, createFullscreen, createMicrophone } from "./surfaces.js";

// A layout change must not navigate a document (including by reparenting
// its iframe). Update CSS order and size; retire only withdrawn cards.
export async function openBoard(hub, theme, message, external) {
  const main = document.querySelector("main");
  main.className = "board";
  main.innerHTML = `<section class="stack"><h1></h1><p role="status"></p><div class="cards"></div></section>
    <section class="detail" hidden><button type="button">‹ Back</button><div></div></section>`;
  const stack = main.querySelector(".stack");
  const detail = main.querySelector(".detail");
  const back = detail.querySelector("button");
  const cards = new Map();
  const fullscreen = createFullscreen();
  const microphone = createMicrophone();
  let active, timer, stopped = false, loading = false;

  function closePage() {
    if (!active) return;
    const { card, view } = active;
    active = null;
    view.dispose();
    detail.hidden = true;
    stack.hidden = false;
    card.button.focus({ preventScroll: true });
  }
  function showPage(card, path = "/") {
    if (active || cards.get(card.key) !== card || !card.module.has_page) return;
    const view = surface(card, detail.querySelector("div"), "page", path);
    active = { card, view };
    back.textContent = `‹ ${document.title}`;
    stack.hidden = true;
    detail.hidden = false;
    back.focus();
  }
  back.onclick = closePage;

  function surface(card, container, kind, path) {
    let view;
    view = mount(container, {
      standalone: true,
      hub, node: card.node, module: card.module, surface: kind, path, theme, microphone,
      handlers: {
        "external.open": (request, context) => external(request, context, view.frame),
        "shell.fullscreen": fullscreen.request,
        "module.open"({ path }) {
          if (!card.module.has_page) throw new Error("This card has no page.");
          setTimeout(() => {
            if (!view.frame.isConnected) return;
            if (kind === "page") view.navigate(path);
            else showPage(card, path);
          }, 0);
          return { ok: true };
        },
      },
      onEvent({ type }) {
        if (["ready", "resumed"].includes(type)) card.status.textContent = "";
        if (type === "paused") card.status.textContent = "Connection paused";
        if (["error", "timeout", "replaced", "unavailable"].includes(type)) {
          card.status.textContent = "Unavailable · reopen in Orqella";
          if (active?.view === view) closePage();
        }
      },
    });
    return view;
  }

  function add(item, module, node) {
    const el = document.createElement("article");
    el.innerHTML = `<header><button type="button"></button><small role="status"></small></header><div></div>`;
    const button = el.querySelector("button");
    button.disabled = !module.has_page;
    button.textContent = `${module.name} · ${node.name || node.id}${module.has_page ? " ›" : ""}`;
    const card = { key: item.key, el, button, module, node, status: el.querySelector("small") };
    button.onclick = () => showPage(card);
    stack.querySelector(".cards").append(el);
    try {
      card.view = surface(card, el.querySelector("div"), "overview");
      cards.set(item.key, card);
    } catch (error) {
      el.remove();
      throw error;
    }
  }

  async function refresh() {
    if (loading || stopped || document.hidden) return;
    clearTimeout(timer);
    loading = true;
    try {
      const board = await hub.request("/api/v1/home-dashboard");
      if (stopped) return;
      document.title = stack.querySelector("h1").textContent = board.name;
      for (const [key, card] of cards) {
        if (board.cards.some(item => item.key === key)) continue;
        if (active?.card === card) closePage();
        cards.delete(key);
        card.view.dispose();
        card.el.remove();
      }
      const missing = board.cards.filter(item => !cards.has(item.key));
      if (missing.length) {
        const nodes = await hub.nodes();
        await Promise.allSettled([...new Set(missing.map(item => item.node))].map(async id => {
          const node = nodes.find(n => n.id === id && n.online && !n.access_denied);
          if (!node) return;
          const modules = await hub.target(id).modules();
          if (stopped) return;
          for (const item of missing.filter(item => item.node === id)) {
            const module = modules.find(m => m.id === item.module && m.enabled && m.has_overview);
            if (module) add(item, module, node);
          }
        }));
      }
      board.cards.forEach(({ key, height }, i) => {
        const card = cards.get(key);
        if (!card) return;
        card.el.style.order = i;
        const rows = Math.max(1, Math.min(24, height || card.module.overview_height || 3));
        card.el.style.height = `${rows * 90 + (rows - 1) * 12}px`;
      });
      stack.querySelector("p").textContent = board.limited || cards.size !== board.cards.length
        ? "Some cards are unavailable. Use Add to Home Screen in Orqella to review new or changed cards." : "";
      message("");
    } catch {
      message("Dashboard unavailable. Check your connection or reopen it in Orqella.", true);
    } finally {
      loading = false;
      if (!stopped && !document.hidden) timer = setTimeout(refresh, 5000);
    }
  }
  document.addEventListener("visibilitychange", refresh);
  window.addEventListener("pagehide", () => { stopped = true; clearTimeout(timer); });
  await refresh();
  return { cards };
}
