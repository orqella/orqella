import { destinationPath } from "./destinations.js";

// Shared by module pages and board cards. Every operation keeps the caller's
// signal and exact machine; nothing falls back to the hub's filesystem.
export function createServices({ hub, destination, offer, offerApp, external }) {
  const machine = node => node === "local" ? destination.hub
    : node === destination.node ? destination.machine : node;
  function target(node, module) {
    const value = { version: 1, hub: destination.hub, kind: "module", node, machine: machine(node), module };
    destinationPath(value); // Strict identifier and local-identity validation.
    return value;
  }
  async function openModule(payload, context) {
    const descriptor = target(payload.node, payload.module);
    const { signal } = context;
    const prepared = await hub.request("/api/v1/views/module/entry", {
      method: "POST", signal, body: {
        target: { node: descriptor.node, machine: descriptor.machine, module: descriptor.module },
        path: payload.path || "/",
        ...(payload.expected && { expected: { instance: payload.expected.instance, grants: payload.expected.grants } }),
      },
    });
    signal.throwIfAborted();
    if (!/^[a-f0-9]{32}$/.test(prepared.code)) throw new Error("Could not prepare module entry.");
    offer(`Open ${payload.module}`, `${destinationPath(descriptor)}#orqella_module_launch=${prepared.code}`, signal);
    return { ok: true };
  }
  async function pick({ node, title, start, verify }, { signal: caller }) {
    if (document.querySelector("dialog[open]")) throw new Error("Dismiss the previous dialog first.");
    caller.throwIfAborted();
    const controller = new AbortController();
    const signal = AbortSignal.any([caller, controller.signal]);
    const modal = document.createElement("dialog");
    modal.className = "folder-picker";
    modal.setAttribute("aria-labelledby", "folderTitle");
    const heading = document.createElement("h2");
    heading.id = "folderTitle";
    heading.textContent = title || "Choose a folder";
    const computer = document.createElement("p");
    computer.textContent = `Computer: ${machine(node)}`;
    const form = document.createElement("form");
    const label = document.createElement("label");
    label.textContent = "Folder path";
    const input = document.createElement("input");
    input.name = "folder"; input.autocomplete = "off";
    input.value = start || "~";
    label.append(input);
    function button(text, type = "button") {
      const value = document.createElement("button");
      value.type = type; value.textContent = text;
      return value;
    }
    const go = button("Go", "submit"), up = button("Parent folder");
    const select = button("Choose this folder"), cancel = button("Cancel");
    const note = document.createElement("p");
    note.setAttribute("role", "status");
    const list = document.createElement("div");
    list.className = "folder-list";
    form.append(label, go, up);
    modal.append(heading, computer, form, note, list, select, cancel);
    document.body.append(modal);
    let current, busy = false;
    const root = `/api/v1/nodes/${encodeURIComponent(node)}/fs/dirs`;
    async function listing(path) {
      await verify(signal);
      const value = await hub.request(`${root}?${new URLSearchParams({ path, expected_machine: machine(node) })}`, { signal });
      signal.throwIfAborted();
      if (typeof value.path !== "string" || !Array.isArray(value.entries)) throw new Error("Invalid folder response.");
      return value;
    }
    return new Promise((resolve, reject) => {
      function finish(result, error) {
        caller.removeEventListener("abort", aborted);
        controller.abort();
        modal.close(); modal.remove();
        if (error) reject(error); else resolve(result);
      }
      function aborted() { finish(null, caller.reason); }
      caller.addEventListener("abort", aborted, { once: true });
      async function load(path, choosing = false) {
        if (busy || signal.aborted) return;
        busy = true; input.disabled = select.disabled = up.disabled = go.disabled = true;
        list.inert = true;
        note.textContent = "Checking folder…";
        try {
          const value = await listing(path);
          if (choosing) {
            if (value.path !== current.path) throw new Error("Folder changed.");
            await verify(signal);
            signal.throwIfAborted();
            finish({ path: value.path });
            return;
          }
          current = value;
          input.value = value.path;
          list.replaceChildren();
          for (const entry of value.entries) {
            if (typeof entry.name !== "string" || typeof entry.path !== "string") continue;
            const child = button(entry.name);
            child.onclick = () => void load(entry.path);
            list.append(child);
          }
          note.textContent = value.entries.length ? "" : "No visible subfolders.";
        } catch {
          if (!signal.aborted) {
            current = undefined;
            list.replaceChildren();
            note.textContent = "Cannot verify this folder on the selected computer. Check the path, connection and access, then choose Go.";
          }
        } finally {
          busy = false;
          select.disabled = !current;
          up.disabled = !current?.parent;
          input.disabled = go.disabled = false; list.inert = false;
        }
      }
      form.onsubmit = event => { event.preventDefault(); void load(input.value); };
      input.oninput = () => { select.disabled = !current || input.value !== current.path; };
      up.onclick = () => { if (current?.parent) void load(current.parent); };
      select.onclick = () => { if (current) void load(current.path, true); };
      cancel.onclick = () => finish({ cancelled: true });
      modal.oncancel = event => { event.preventDefault(); finish({ cancelled: true }); };
      modal.showModal();
      void load(input.value);
    });
  }
  return {
    "system.pick_directory": pick,
    "modules.open": openModule,
    "module.open": (payload, context) => openModule({ ...payload, node: context.target, module: context.module }, context),
    "hook.open": (payload, context) => payload.app
      ? offerApp(payload.app, context) : payload.external === true
        ? external(payload, context) : openModule(payload, context),
  };
}
