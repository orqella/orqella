"use strict";

const machine = document.getElementById("machine");
const out = document.getElementById("out");
const statusLine = document.getElementById("status");
const refresh = document.getElementById("refresh");
const live = document.getElementById("live");
let context, timer, generation = 0;

async function read() {
  clearTimeout(timer);
  const request = ++generation;
  refresh.disabled = true;
  if (!context || document.hidden) return;
  if (context.paused) {
    statusLine.textContent = "Access paused. Previous readings may be out of date.";
    return;
  }
  if (context.module?.granted_permissions?.includes("node.metrics") === false) {
    out.textContent = "Metrics access is off.";
    statusLine.textContent = "Review node.metrics in Settings → Apps (formerly Modules).";
    return;
  }
  if (!live.checked) statusLine.textContent = "Reading…";
  try {
    const metrics = await window.orqella.call("system.metrics", { node: context.node?.id || "local" });
    if (request !== generation) return;
    const cpu = Number.isFinite(metrics.cpu_percent) ? `${Math.round(metrics.cpu_percent)}%` : "unavailable";
    const memory = metrics.memory_total > 0 && Number.isFinite(metrics.memory_used)
      ? `${Math.round(metrics.memory_used / metrics.memory_total * 100)}%` : "unavailable";
    out.textContent = `CPU ${cpu} · memory ${memory} · ${new Date().toLocaleTimeString()}`;
    statusLine.textContent = live.checked ? "Live" : "Snapshot";
    if (live.checked) timer = setTimeout(read, 5000);
  } catch {
    if (request !== generation) return;
    statusLine.textContent = "No fresh reading. Check access and connection, then refresh.";
  } finally {
    if (request === generation) refresh.disabled = false;
  }
}

function update(next) {
  context = next;
  if (next.node?.name) machine.textContent = next.node.name;
  // Keep the user's live selection while paused. Only repeat reads.
  read();
}

refresh.onclick = live.onchange = read;
document.addEventListener("visibilitychange", read);
window.addEventListener("pagehide", () => {
  generation++;
  clearTimeout(timer);
});
window.addEventListener("pageshow", event => { if (event.persisted) read(); });
window.orqella.ready(initial => {
  update(initial);
  window.orqella.onContext(update);
});
