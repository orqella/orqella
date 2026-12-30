import { createInstanceHost, matchesInstance, sameModuleDocument } from "./surfaces.js";
import { mountRecoverable } from "./recovery.js";

// The presentation port carries local tab IDs/titles and UI gestures only.
// Each machine keeps its own document, RPC channel, grants and sockets.
export function mountTabbed(container, options) {
  if ((options.surface || "page") !== "page" || options.module.instances?.navigation !== 1) {
    return mountRecoverable(container, options);
  }
  const { hub } = options;
  const life = new AbortController();
  const panes = new Map();
  let active, pending, disposed = false, presented = true, order = [];
  let selectedByUser = false;
  function element(tag, text) {
    const el = document.createElement(tag);
    if (text) el.textContent = text;
    return el;
  }
  function button(label, action) {
    const el = element("button", label);
    el.type = "button";
    el.onclick = event => { if (event.isTrusted) action(); };
    return el;
  }
  const bar = element("nav");
  bar.className = "instance-bar";
  bar.setAttribute("aria-label", "App instance tabs");
  bar.hidden = true;
  const strip = element("div");
  strip.className = "instance-strip";
  strip.setAttribute("role", "tablist");
  strip.setAttribute("aria-label", `${options.module.name} tabs`);
  const plus = button("New tab", () => void newTab());
  const menu = button("Tab actions", () => send(active, "menu"));
  plus.setAttribute("aria-haspopup", "dialog");
  const status = element("p");
  status.className = "instance-status";
  status.setAttribute("role", "status");
  status.hidden = true;
  bar.append(strip, plus, menu, status);

  function report(text = "") {
    status.textContent = text;
    status.hidden = !text;
  }
  const usable = pane => !disposed && pane && !pane.paused && !pane.terminal &&
    pane.ready && pane.view.frame.isConnected && hub.state.phase === "authorized";
  function send(pane, type, id) {
    if (!usable(pane)) return false;
    pane.port.postMessage({ type, ...(id !== undefined && { id }) });
    return true;
  }
  function select(pane, id) {
    if (disposed || !pane.view.frame.isConnected || !pane.tabs.some(tab => tab.id === id)) return;
    pending?.control.abort();
    selectedByUser = true;
    active = pane;
    options.recovery?.select(pane.node.id);
    for (const other of panes.values()) other.view.frame.hidden = other !== pane;
    if (usable(pane)) pane.selected = id;
    report(pane.terminal ? "This installation changed. Copy your retained work before reopening."
      : pane.paused ? "This machine is disconnected. Your document is retained." : "");
    render();
    send(pane, "select", id);
    options.onEvent?.({ type: pane.terminal ? "replaced" : pane.paused ? "paused" : "ready", node: pane.node });
  }
  function render() {
    strip.replaceChildren();
    for (const { pane, id } of order) {
      const tab = pane.tabs.find(tab => tab.id === id);
      if (!tab) continue;
      const suffix = pane.terminal ? " · Unavailable" : pane.paused ? " · Disconnected" : "";
      const label = `${pane.node.name} · ${pane.node.id} · ${tab.title}${suffix}`;
      const group = element("span");
      group.className = "instance-tab";
      const pick = button(label, () => select(pane, id));
      pick.setAttribute("role", "tab");
      pick.setAttribute("aria-selected", String(active === pane && pane.selected === id));
      const close = button(`Close ${label}`, () => {
        select(pane, id);
        send(pane, "close", id);
      });
      close.setAttribute("aria-label", `Close ${label}`);
      close.textContent = "×";
      close.className = "instance-close";
      // A retained document remains selectable for copying unsaved work.
      pick.disabled = !pane.view.frame.isConnected;
      close.disabled = !usable(pane);
      group.append(pick, close);
      strip.append(group);
    }
    plus.disabled = !!pending || !usable(active);
    menu.disabled = !usable(active);
  }
  function retirePort(pane) {
    pane.port?.close();
    pane.port = undefined;
    pane.ready = false;
  }
  function event(pane, value) {
    const { type } = value;
    if (type === "loading" && pane.port) {
      retirePort(pane);
      pane.tabs = [];
      order = order.filter(item => item.pane !== pane);
      if (pending?.from === pane || pending?.to === pane) pending.control.abort();
    }
    if (type === "paused" || type === "resumed") pane.paused = type === "paused";
    if (["closed", "unavailable", "replaced", "error", "timeout"].includes(type)) {
      pane.terminal = true;
      retirePort(pane);
      pane.rejectReady?.(new Error("Instance became unavailable."));
    }
    if ((pane.paused || pane.terminal) && (pending?.from === pane || pending?.to === pane)) pending.control.abort();
    if (pane === active) options.onEvent?.({ ...value, node: pane.node });
    render();
  }
  function attach(pane, port) {
    pane.port = port;
    port.onmessage = ({ data }) => {
      if (disposed || pane.port !== port || pane.paused || pane.terminal ||
          !pane.view.frame.isConnected || hub.state.phase !== "authorized" || !data) return;
      if (data.type === "joined" && !pane.ready) {
        pane.ready = true;
        bar.hidden = false;
        pane.resolveReady?.();
        render();
        return;
      }
      if (!pane.ready) return;
      if (data.type === "choose" && pane === active && presented) { void newTab(); return; }
      if (data.type !== "tabs" || !Array.isArray(data.tabs) || data.tabs.length > 64) return;
      const ids = new Set();
      for (const tab of data.tabs) {
        if (!tab || typeof tab.id !== "string" || !tab.id || tab.id.length > 128 || ids.has(tab.id) ||
            typeof tab.title !== "string" || tab.title.length > 160) return;
        ids.add(tab.id);
      }
      pane.tabs = data.tabs.map(({ id, title }) => ({ id, title }));
      pane.selected = ids.has(data.selected) ? data.selected : null;
      order = order.filter(item => item.pane !== pane || ids.has(item.id));
      for (const id of ids) if (!order.some(item => item.pane === pane && item.id === id)) order.push({ pane, id });
      if (!selectedByUser && pane.tabs.length && options.recovery?.activeMachine === pane.node.id) {
        active = pane;
        for (const other of panes.values()) other.view.frame.hidden = other !== pane;
        options.onEvent?.({ type: "ready", node: pane.node });
      }
      // An empty or unavailable remote pane never reveals a local prompt.
      render();
    };
    port.postMessage({ type: "join", secondary: pane.secondary });
  }
  window.addEventListener("message", event => {
    if (disposed || hub.state.phase !== "authorized" || event.data?.type !== "orqella:instance-tabs" || !event.ports[0]) return;
    const pane = [...panes.values()].find(p => p.view?.frame.contentWindow === event.source);
    if (!pane || pane.paused || pane.terminal || pane.port) return;
    const frame = pane.view.frame;
    const nonce = new URLSearchParams(new URL(frame.src).hash.slice(1)).get("__orqella_frame");
    const origin = frame.sandbox.contains("allow-same-origin") ? new URL(frame.src).origin : "null";
    if (!nonce || event.origin !== origin || event.data.nonce !== nonce) return;
    attach(pane, event.ports[0]);
  }, { signal: life.signal });

  function add(node, module, secondary = false) {
    const pane = { node, module, secondary, tabs: [], paused: false, terminal: false, ready: false };
    panes.set(node.id, pane);
    if (!active) active = pane;
    const handlers = { ...options.handlers, instances: createInstanceHost(hub.request, options.handlers["modules.open"]) };
    for (const [name, handler] of Object.entries(handlers)) {
      if (typeof handler !== "function") continue;
      handlers[name] = (payload, context) => {
        if ((!presented || pane !== active) && !(name === "instances" && payload.op === "query")) {
          throw new Error("Select this machine's tab first.");
        }
        return handler(payload, context);
      };
    }
    try {
      pane.view = mountRecoverable(container, {
        ...options, node, module, handlers, instanceTabs: true,
        ...(secondary && { path: "/?__orqella_pane=1" }),
        onEvent: value => event(pane, value),
      });
      pane.view.frame.hidden = pane !== active;
      return pane;
    } catch (error) { panes.delete(node.id); throw error; }
  }
  async function currentModule(pane, signal) {
    const rows = await hub.target(pane.node.id).modules(signal);
    signal.throwIfAborted();
    const module = rows.find(row => row.id === options.module.id && row.enabled && row.has_page && row.instances?.navigation === 1);
    if (pane.terminal || pane.paused || !sameModuleDocument(pane.module, module)) throw new Error("Instance changed.");
    pane.module = module;
    return module;
  }
  function choose(rows, owner, signal) {
    signal.throwIfAborted();
    if (document.querySelector("dialog[open]")) throw new Error("Dismiss the previous dialog first.");
    const dialog = element("dialog");
    dialog.className = "instance-menu";
    dialog.setAttribute("aria-label", "New tab on machine");
    dialog.append(element("h2", "New tab on"));
    const source = rows.find(row => row.node === owner);
    return new Promise(resolve => {
      const finish = row => {
        signal.removeEventListener("abort", cancel);
        dialog.close(); dialog.remove();
        resolve(row);
      };
      const cancel = () => finish(null);
      for (const row of rows) {
        const name = `${row.name} · ${row.node}`;
        const pick = button(name, () => finish(row));
        pick.disabled = row.state !== "online";
        if (row.node !== owner && (!/^ml-dsa-65:[a-f0-9]{64}$/.test(source?.signer) || source.signer !== row.signer)) {
          pick.append(element("small", row.signer ? "Different publisher" : "Private installation"));
        }
        dialog.append(pick);
      }
      dialog.append(button("Cancel", cancel));
      dialog.oncancel = event => { event.preventDefault(); cancel(); };
      signal.addEventListener("abort", cancel, { once: true });
      document.body.append(dialog); dialog.showModal();
    });
  }
  async function newTab() {
    if (!presented || pending || !usable(active)) return;
    const operation = pending = { from: active, control: new AbortController() };
    const signal = AbortSignal.any([life.signal, operation.control.signal, AbortSignal.timeout(45000)]);
    render();
    try {
      const source = await currentModule(operation.from, signal);
      let destination, selected, expected;
      const picker = createInstanceHost(hub.request, async link => {
        const rows = await hub.target(link.node).modules(signal);
        const module = rows.find(row => row.id === link.module && row.enabled && row.has_page);
        if (!matchesInstance(module, link.expected)) throw new Error("Selection changed.");
        expected = link.expected;
        const existing = panes.get(link.node);
        if (existing) {
          if (!usable(existing) || !sameModuleDocument(existing.module, module)) throw new Error("Instance changed.");
          existing.module = module;
          destination = existing;
          return;
        }
        if (panes.size >= 17) throw new Error("Too many machines.");
        const nodes = await hub.nodes(signal);
        const node = nodes.find(node => node.id === link.node && !node.access_denied);
        signal.throwIfAborted();
        if (!node) throw new Error("Machine unavailable.");
        destination = operation.to = add(node, module, true);
        await new Promise((resolve, reject) => {
          const aborted = () => reject(signal.reason);
          destination.resolveReady = () => { signal.removeEventListener("abort", aborted); resolve(); };
          destination.rejectReady = error => { signal.removeEventListener("abort", aborted); reject(error); };
          signal.addEventListener("abort", aborted, { once: true });
          if (signal.aborted) aborted();
          if (destination.ready) destination.resolveReady();
        });
      }, { choose: async (rows, owner) => {
        selected = await choose(rows, owner, signal);
        if (selected?.node === owner) { destination = operation.from; return null; }
        return selected;
      } });
      await picker({ op: "pick", params: {}, module: source, nonce: crypto.randomUUID() },
        { signal, target: operation.from.node.id });
      signal.throwIfAborted();
      if (!selected || !destination || !usable(destination)) return;
      const sourceExpected = { instance: source.instance_id, grants: source.grant_ids };
      const sourceNow = await currentModule(operation.from, signal);
      if (!matchesInstance(sourceNow, sourceExpected)) throw new Error("Source changed.");
      if (destination !== operation.from && !matchesInstance(await currentModule(destination, signal), expected)) {
        throw new Error("Selection changed.");
      }
      if (!send(destination, "new")) throw new Error("Could not create tab.");
      operation.committed = true;
      selectedByUser = true;
      active = destination;
      options.recovery?.select(destination.node.id);
      for (const pane of panes.values()) pane.view.frame.hidden = pane !== active;
      report();
      options.onEvent?.({ type: "ready", node: destination.node });
    } catch {
      if (!disposed) report("Could not create a tab on the selected machine. Check its connection and access, then try again.");
    } finally {
      if (operation.to && !operation.committed) {
        operation.to.view.dispose();
        panes.delete(operation.to.node.id);
        order = order.filter(item => item.pane !== operation.to);
      }
      operation.control.abort();
      if (pending === operation) pending = undefined;
      render();
    }
  }
  container.classList.add("instance-host");
  const primary = add(options.node, options.module);
  primary.view.frame.before(bar);
  if (options.recovery) void options.recovery.members(options.module.id, options.node.id, life.signal, options.recoverySlot).then(members => {
    if (disposed) return;
    for (const member of members) if (!panes.has(member.node.id)) add(member.node, member.module, true);
  }).catch(() => { if (!disposed) report("Some saved machines could not be restored. Their checkpoints are retained."); });
  return Object.freeze({
    get frame() { return active?.view.frame || primary.view.frame; },
    present(value) { presented = value; if (!value) pending?.control.abort(); },
    navigate(path) { primary.view.navigate(path); },
    update(changes) { primary.view.update(changes); },
    dispose() {
      if (disposed) return;
      disposed = true;
      life.abort(); pending?.control.abort();
      for (const pane of panes.values()) { retirePort(pane); pane.view.dispose(); }
      panes.clear(); bar.remove(); container.classList.remove("instance-host");
    },
  });
}
