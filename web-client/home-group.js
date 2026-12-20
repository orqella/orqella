// Trusted host for a reviewed set of independently installed module pages.
import { createFullscreen, createInstanceHost, createMicrophone, matchesInstance, mount, pickInstance } from "./surfaces.js";

function label(row, rows) {
  return rows.some(other => other !== row && other.name === row.name) ? `${row.name} · ${row.node}` : row.name;
}

function button(title, text, click) {
  const el = document.createElement("button");
  el.textContent = text;
  el.setAttribute("aria-label", title);
  el.onclick = event => { if (event.isTrusted) click(); };
  return el;
}

export async function openGroup(hub, { group, theme }, message, external, bind) {
  const main = document.querySelector("main");
  const status = document.querySelector("aside");
  const choose = document.createElement("button");
  choose.textContent = "Choose machine";
  const dismiss = button("Dismiss", "Dismiss", () => message(""));
  dismiss.hidden = true;
  status.append(" ", choose, dismiss);
  const preference = `instance.${group.id}`;
  const fullscreen = createFullscreen();
  const microphone = createMicrophone();
  const panes = new Map();
  const lifetime = new AbortController();
  const bar = document.createElement("header");
  bar.className = "instance-bar";
  const strip = document.createElement("div");
  strip.setAttribute("role", "tablist");
  strip.setAttribute("aria-label", `${group.module} tabs`);
  const plus = button("New tab", "＋", newTab);
  plus.setAttribute("aria-haspopup", "dialog");
  const menu = button("Tab actions", "⋯", () => send(current, "menu"));
  bar.append(strip, plus, menu);
  let current, pending, order = [];
  function unavailable() {
    dismiss.hidden = true;
    choose.hidden = false;
    message("Machine unavailable. Retry or choose another machine.", true);
  }
  function failure(text) {
    const usable = current?.ready && !current.paused;
    dismiss.hidden = !usable;
    choose.hidden = !!usable;
    message(text, !usable);
  }
  const roster = async signal => {
    try {
      return (await hub.request("/api/v1/home-instances", { signal })).members;
    } catch {
      if (!signal.aborted) failure("Cannot reach the issuing hub. Check the connection and unlock Orqella.");
      return null;
    }
  };
  function send(pane, type, id) {
    if (pane?.ready && !pane.paused && hub.state.phase === "authorized") pane.port.postMessage({ type, id });
  }
  function render() {
    if (![...panes.values()].some(pane => pane.ready)) return bar.remove();
    if (!bar.isConnected) main.prepend(bar);
    menu.disabled = !current?.ready || !!current.paused;
    strip.replaceChildren();
    for (const { pane, id } of order) {
      const tab = pane.tabs.find(tab => tab.id === id);
      const title = pane.paused ? "Disconnected" : tab.title;
      const name = `${pane.label} · ${title}`;
      const cell = document.createElement("div");
      const pick = button(name, "", () => select(pane, id));
      const machine = document.createElement("bdi");
      machine.textContent = pane.label;
      const detail = document.createElement("bdi");
      detail.textContent = title;
      pick.append(machine, " · ", detail);
      pick.setAttribute("role", "tab");
      pick.setAttribute("aria-selected", String(current === pane && pane.selected === id));
      const close = button(`Close ${name}`, "×", () => select(pane, id, true));
      pick.disabled = close.disabled = !!pane.paused;
      cell.append(pick, close);
      strip.append(cell);
    }
    strip.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }
  function show(pane) {
    current = pane;
    for (const other of panes.values()) if (other.view) other.view.frame.hidden = other !== pane;
    document.title = `${pane.module.name} · ${pane.label}`;
    message("");
    try { localStorage.setItem(preference, pane.node.id); } catch { /* optional hint */ }
    render();
  }
  function select(pane, id, close = false) {
    if (pane.paused || !pane.ready || !pane.tabs.some(tab => tab.id === id)) return;
    pending?.abort();
    pane.selected = id;
    show(pane);
    send(pane, close ? "close" : "select", id);
  }
  function drop(pane) {
    if (panes.get(pane.node.id) !== pane) return;
    panes.delete(pane.node.id);
    if (current === pane) current = undefined;
    order = order.filter(tab => tab.pane !== pane);
    pane.control.abort();
    pane.port?.close();
    pane.view?.dispose();
    pane.release();
    render();
  }
  // The private port is presentation only. IDs are local to the sending
  // document; a message can ask for a chooser, never name a destination.
  function listen(pane, data) {
    if (!data || pane.control.signal.aborted || !pane.view.frame.isConnected) return;
    if (data.type === "joined" && !pane.ready) {
      pane.ready = true;
      pane.joined?.();
      return render();
    }
    if (!pane.ready || pane.paused) return;
    if (data.type === "choose" && pane === current) return newTab();
    if (data.type !== "tabs" || !Array.isArray(data.tabs) || data.tabs.length > 64) return;
    const ids = new Set();
    for (const tab of data.tabs) {
      if (typeof tab?.id !== "string" || !tab.id || tab.id.length > 128 || ids.has(tab.id) ||
          typeof tab.title !== "string" || tab.title.length > 160) return;
      ids.add(tab.id);
    }
    const emptied = pane.tabs.length && !ids.size;
    pane.tabs = data.tabs;
    pane.selected = ids.has(data.selected) ? data.selected : null;
    order = order.filter(item => item.pane !== pane || ids.has(item.id));
    for (const id of ids) {
      if (!order.some(item => item.pane === pane && item.id === id)) order.push({ pane, id });
    }
    if (emptied && current === pane) {
      const last = order.findLast(item => !item.pane.paused);
      if (last) select(last.pane, last.id);
    }
    if (emptied && current !== pane) return drop(pane);
    render();
  }
  window.addEventListener("message", event => {
    if (event.origin !== "null" || event.data?.type !== "orqella:instance-tabs" || !event.ports[0]) return;
    for (const pane of panes.values()) {
      const frame = pane.view?.frame;
      if (pane.port || !frame?.isConnected || frame.contentWindow !== event.source) continue;
      const nonce = new URLSearchParams(new URL(frame.src).hash.slice(1)).get("__orqella_frame");
      if (!nonce || event.data.nonce !== nonce) return;
      pane.port = event.ports[0];
      pane.port.onmessage = e => listen(pane, e.data);
      pane.port.postMessage({ type: "join", secondary: pane.secondary });
    }
  }, { signal: lifetime.signal });

  async function open(row, signal, secondary) {
    const next = await hub.request("/api/v1/home-instances", {
      method: "POST", body: { node: row.node, revision: row.revision }, signal,
    });
    if (!/^[a-f0-9]{32}$/.test(next.view) || next.node !== row.node) throw new Error("Invalid view");
    // Switching releases the old view before mounting the next one.
    // Opening a tab keeps the previous grants, operations and sockets alive.
    if (!secondary) {
      for (const pane of panes.values()) {
        if (!pane.ready || pane.node.id === row.node) drop(pane);
        else pane.view.frame.hidden = true;
      }
      message("Opening module…");
    }
    const node = { id: next.node, name: next.name, online: true, local: next.node === "local" };
    const entry = { node, secondary, release: bind(node.id, next.view),
      label: row.label || node.name, revision: row.revision, control: new AbortController(), tabs: [] };
    panes.set(node.id, entry);
    if (!secondary) current = entry;
    try {
      // A normal switch disposes the calling frame, aborting its signal.
      const loading = secondary ? signal : lifetime.signal;
      const [module] = await hub.target(node.id).modules(loading);
      loading.throwIfAborted();
      if (!module?.enabled || !module.has_page || module.id !== group.module ||
          module.instances?.navigation !== 1 || !matchesInstance(module, row.expected)) throw new Error();
      entry.module = module;
      entry.view = mount(main, {
        hub, module, node, theme, microphone, standalone: true, instanceTabs: true,
        path: secondary ? "/?__orqella_pane=1" : "/",
        handlers: {
          instances: createInstanceHost(hub.request, (link, caller) => {
            if (entry !== current || entry.port) throw new Error();
            return activate(link, caller);
          }, { approved: true }),
          "external.open": (args, caller) => {
            if (entry !== current) throw new Error();
            return external(args, caller, entry.view.frame);
          },
          "shell.fullscreen": fullscreen.request,
          "module.open"({ path }) {
            if (entry !== current || entry.port) throw new Error();
            setTimeout(() => { if (current === entry) entry.view.navigate(path); }, 0);
            return { ok: true };
          },
        },
        onEvent({ type }) {
          if (entry.control.signal.aborted) return;
          if (type === "ready" || type === "resumed") {
            entry.paused = false;
            if (entry === current) show(entry);
            else render();
          } else if (type === "paused") {
            entry.paused = true;
            render();
            if (entry === current) unavailable();
          } else if (["error","timeout","closed","replaced","unavailable"].includes(type) ||
                     (type === "loading" && entry.port)) {
            if (entry === current) unavailable();
            drop(entry);
          }
        },
      });
      if (secondary) {
        entry.view.frame.hidden = true;
        await new Promise((resolve, reject) => {
          const stop = AbortSignal.any([loading, entry.control.signal, AbortSignal.timeout(15000)]);
          stop.throwIfAborted();
          const fail = () => reject(new Error("Tab host unavailable"));
          stop.addEventListener("abort", fail, { once: true });
          entry.joined = () => { stop.removeEventListener("abort", fail); resolve(); };
        });
      }
      return entry;
    } catch (error) {
      drop(entry);
      throw error;
    }
  }
  async function newTab() {
    if (pending || !current?.ready) return;
    const source = current;
    const control = pending = new AbortController();
    const signal = AbortSignal.any([control.signal, source.control.signal, AbortSignal.timeout(60000)]);
    plus.disabled = true;
    try {
      const rows = await roster(signal);
      if (!rows) return;
      const row = await pickInstance(rows, null, signal);
      if (!row) return;
      signal.throwIfAborted();
      let pane = panes.get(row.node);
      if (pane) {
        const latest = await roster(signal);
        if (pane.revision !== row.revision || !latest?.some(r => r.node === row.node && r.revision === row.revision)) throw new Error();
      } else {
        pane = await open({ ...row, label: label(row, rows) }, signal, true);
      }
      signal.throwIfAborted();
      if (!pane.ready || pane.paused || pane.control.signal.aborted || current !== source) throw new Error();
      show(pane);
      send(pane, "new");
    } catch {
      if (!signal.aborted || signal.reason?.name === "TimeoutError") failure("Could not open tab. Check the machine and its module version.");
    } finally {
      plus.disabled = false;
      pending = null;
    }
  }
  async function activate(row, { signal }) {
    if (pending || !row || row.state === "unavailable") throw new Error("No destination");
    pending = new AbortController();
    try {
      await open(row, AbortSignal.any([signal, lifetime.signal, pending.signal]), false);
    } catch (error) {
      unavailable();
      throw error;
    } finally { pending = null; }
  }
  choose.onclick = async () => {
    const signal = AbortSignal.timeout(120000);
    try {
      const rows = await roster(signal);
      if (!rows) return;
      const row = await pickInstance(rows, null, signal);
      if (!row) return;
      const existing = panes.get(row.node);
      if (existing?.ready && !existing.paused && existing.revision === row.revision) show(existing);
      else await activate({ ...row, label: label(row, rows) }, { signal });
    } catch { unavailable(); }
  };
  try {
    const signal = AbortSignal.timeout(30000);
    const rows = await roster(signal);
    let saved;
    try { saved = localStorage.getItem(preference); } catch { /* optional hint */ }
    if (rows) {
      const target = saved ? rows.find(m => m.node === saved) : rows.find(m => m.state === "online");
      if (target?.review_required || (!target && rows.some(row => row.review_required))) {
        failure("Installation changed. In Orqella, open this module → Add to Home Screen → Manage to review changes, or choose another machine.");
        return;
      }
      if (target) target.label = label(target, rows);
      await activate(target, { signal });
    }
  } catch { unavailable(); }
  return {
    get frame() { return current?.view?.frame; },
    dispose() {
      lifetime.abort();
      for (const pane of panes.values()) drop(pane);
    },
  };
}
