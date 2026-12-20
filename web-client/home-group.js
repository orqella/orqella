// Trusted host for a reviewed set of independently installed module pages.
import { createFullscreen, createInstanceHost, createMicrophone, mount, pickInstance } from "./surfaces.js";

export async function openGroup(hub, { group, theme }, message, external, bind) {
  const main = document.querySelector("main");
  const status = document.querySelector("aside");
  const choose = document.createElement("button");
  choose.textContent = "Choose machine";
  status.append(" ", choose);
  const preference = `instance.${group.id}`;
  const fullscreen = createFullscreen();
  const microphone = createMicrophone();
  let current, pending;
  function unavailable() {
    message("Machine unavailable. Retry or choose another machine.", true);
  }
  const roster = async signal => {
    try {
      return (await hub.request("/api/v1/home-instances", { signal })).members;
    } catch {
      message("Cannot reach the issuing hub. Check the connection and unlock Orqella.", true);
      return null;
    }
  };
  async function activate(row, { signal }) {
    if (pending || !row || row.state === "unavailable") throw new Error("No destination");
    pending = true;
    try {
      const next = await hub.request("/api/v1/home-instances", {
        method: "POST", body: { node: row.node, revision: row.revision }, signal,
      });
      if (!/^[a-f0-9]{32}$/.test(next.view) || next.node !== row.node) throw new Error("Invalid view");
      // Activation revoked the old lease. The new document has its own
      // lifetime; the caller's signal is cancelled when its frame closes.
      const old = current;
      current = undefined;
      old?.view.dispose();
      bind(next.view);
      message("Opening module…");
      const node = { id: next.node, name: next.name, online: true, local: next.node === "local" };
      const [module] = await hub.target(node.id).modules();
      if (!module?.enabled || !module.has_page || module.id !== group.module || module.instances?.navigation !== 1) throw new Error();
      const entry = current = { node };
      document.title = `${module.name} · ${node.name}`;
      entry.view = mount(main, {
        hub, module, node, theme, microphone, standalone: true,
        handlers: {
          instances: createInstanceHost(hub.request, activate, { approved: true }),
          "external.open": (args, caller) => external(args, caller, entry.view.frame),
          "shell.fullscreen": fullscreen.request,
          "module.open"({ path }) {
            setTimeout(() => { if (current === entry) entry.view.navigate(path); }, 0);
            return { ok: true };
          },
        },
        onEvent({ type }) {
          if (entry !== current) return;
          if (type === "ready" || type === "resumed") {
            message("");
            try { localStorage.setItem(preference, node.id); } catch { /* storage unavailable */ }
          }
          if (["paused","error","timeout","closed","replaced","unavailable"].includes(type)) unavailable();
        },
      });
    } catch (error) {
      unavailable();
      throw error;
    } finally { pending = false; }
  }
  choose.onclick = async () => {
    const signal = AbortSignal.timeout(120000);
    try {
      const rows = await roster(signal);
      if (!rows) return;
      const row = await pickInstance(rows, null, signal);
      if (row) await activate(row, { signal });
    } catch { unavailable(); }
  };
  try {
    const signal = AbortSignal.timeout(30000);
    const rows = await roster(signal);
    let saved;
    try { saved = localStorage.getItem(preference); } catch { /* optional hint */ }
    if (rows) {
      const target = saved ? rows.find(m => m.node === saved) : rows.find(m => m.state === "online");
      await activate(target, { signal });
    }
  } catch { unavailable(); }
  return { get frame() { return current?.view?.frame; } };
}
