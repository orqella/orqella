// @ts-check
// Read-only browser consumer. Load as a module one directory below kit.js.
import { createInventory, createSession, machineLabels, shellReady, recovery, HubError } from "../kit.js";

const status = document.createElement("p");
const menu = document.createElement("select");
const list = document.createElement("ul");
const link = document.createElement("a");
link.href = recovery;
link.textContent = "Shells and recovery";
menu.setAttribute("aria-label", "Machine");
menu.disabled = true;
status.setAttribute("role", "status");
document.body.append(status, menu, list, link);

const hub = createSession({ onState(state) {
  if (state.phase === "authorized") return;
  menu.disabled = true;
  menu.replaceChildren();
  list.replaceChildren();
  status.textContent = state.code || state.phase;
  if (state.code === "reconnect_required") location.reload();
} });
const inventory = createInventory(hub);
if (hub.adapter.documentUrl) link.href = hub.adapter.documentUrl(link.href);

async function show() {
  const id = menu.value;
  list.replaceChildren();
  status.textContent = `Loading ${id}`;
  try {
    const { modules, target, signal } = await inventory.select(id);
    if (signal.aborted) return;
    for (const item of modules) {
      const row = document.createElement("li");
      row.textContent = `${item.name} · ${item.version}`;
      list.append(row);
    }
    status.textContent = `Showing ${target.id}`;
  } catch (error) {
    if (hub.state.phase !== "authorized" || menu.value !== id ||
        (error instanceof HubError && ["cancelled", "stale"].includes(error.code))) return;
    status.textContent = error instanceof HubError ? error.code : "Unavailable";
  }
}

async function start() {
  if ((await hub.connect()).phase !== "authorized") return;
  await hub.describe();
  const nodes = await hub.nodes();
  for (const node of machineLabels(nodes)) menu.add(new Option(node.label, node.id));
  menu.onchange = show;
  menu.disabled = false;
  await show();
}
window.addEventListener("pagehide", () => { inventory.close(); hub.close(); }, { once: true });
window.addEventListener("pageshow", event => { if (event.persisted) location.reload(); });
window.addEventListener("focus", () => { void hub.check(); });
start().catch(() => { status.textContent = "Unable to read hub"; }).finally(shellReady);
