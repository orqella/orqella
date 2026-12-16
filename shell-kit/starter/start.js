import { createSession, shellReady } from "./kit.js";

const status = document.querySelector('[role="status"]');
const link = document.querySelector("a");
const hub = createSession({ onState(state) {
  if (state.code === "reconnect_required") location.reload();
  else if (state.phase === "locked") status.textContent = "Locked. Run orqella open on the hub.";
} });
if (hub.adapter.documentUrl) link.href = hub.adapter.documentUrl(link.href);
async function start() {
  const session = await hub.connect();
  if (session.phase === "reconnecting") throw new Error("Cannot reach the hub. Check your connection.");
  if (session.phase !== "authorized") return false;
  const info = await hub.describe();
  status.textContent = `Connected to ${info.node.name}.`;
  return true;
}
start().catch(error => {
  if (hub.state.phase !== "locked") status.textContent = error.message;
  return false;
}).then(connected => {
  if (!connected) {
    const retry = document.createElement("button");
    retry.className = "button";
    retry.textContent = "Retry";
    retry.onclick = () => location.reload();
    link.after(retry);
  }
  shellReady();
});
window.addEventListener("focus", () => {
  if (["authorized", "reconnecting"].includes(hub.state.phase)) hub.check();
});
window.addEventListener("pagehide", () => hub.close(), { once: true });
