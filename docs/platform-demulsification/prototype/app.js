"use strict";
// Presentation study only. No fetch, credentials, module SDK or production data.
const $ = id => document.getElementById(id);
const pages = [
  ["general", "General", "Your experience", "This device", "Choose how Orqella opens.", "startup windows resume"],
  ["appearance", "Appearance", "Your experience", "Studio · shared appearance", "Make your workspace feel right.", "theme colors font"],
  ["apps", "Apps", "Workspace", "Studio", "Manage the apps installed on this computer.", "modules permissions install"],
  ["boards", "Boards", "Workspace", "Studio · shared boards", "Arrange and open your dashboards.", "dashboard cards layout"],
  ["agents", "Agents", "Workspace", "Studio", "Choose what handles builds and conversations.", "ai model build default"],
  ["computers", "Computers", "System", "Connected through Studio", "Your computers and their availability.", "machines fleet pairing"],
  ["access", "Access & devices", "System", "Studio", "See who and what can connect.", "permissions remote tailscale private login"],
  ["updates", "Updates", "System", "Studio", "Keep your workspace up to date.", "version upgrade fleet"],
  ["backups", "Backups", "System", "Studio", "Keep a recoverable copy of your workspace.", "restore export"],
  ["advanced", "Advanced", "System", "Studio", "Tools for troubleshooting and development.", "logs events diagnostics hashes shell recovery"]
];
const mock = new Map();
const row = (title, detail, control) => `<div class="setting-row"><div><strong>${title}</strong>${detail ? `<p>${detail}</p>` : ""}</div>${control}</div>`;
const link = (text, page) => `<a class="text-link" href="#settings/${page}">${text} →</a>`;
const select = (id, label, options) => `<select id="${id}" aria-label="${label}" data-setting>${options.map(x => `<option>${x}</option>`).join("")}</select>`;
const toggle = (id, label, checked = true) => `<input id="${id}" type="checkbox" aria-label="${label}" ${checked ? "checked" : ""} data-setting>`;
const group = (title, content) => `<section class="setting-group"><h3>${title}</h3>${content}</section>`;
const contents = {
  general: () => group("On launch",
    row("Start with", "", select("startup", "Start with", ["Home", "Last workspace"])) +
    row("Restore open views", "Reopen supported app views when this device restarts.", toggle("restore", "Restore open views"))) +
    group("Opening apps", row("Apps and boards", "Your work opens alongside the launcher.", '<span class="badge">Independent views</span>')) +
    '<details><summary>What can be restored?</summary><p>Supported apps can restore saved drafts and locations. Live terminal processes and third-party app state depend on the app and hub.</p></details>',
  appearance: () => group("Theme", row("Workspace theme", "Shared with everyone connected to Studio.", select("theme", "Workspace theme", ["Nocturne", "Daybreak"]))) +
    '<p class="muted">Selecting a theme previews it here.</p><button class="primary" id="applyTheme">Apply to Studio (demo)</button>' +
    '<details><summary>Custom themes</summary><p>Theme creation, imports and CSS overrides would live here.</p></details>',
  apps: () => group("Installed apps",
    row("Files", "Browse and preview your documents.", link("Manage", "files")) +
    row("Terminal", "Work in a shell on Studio.", '<span class="badge">Ready</span>') +
    row("System", "See live readings.", '<span class="badge">Ready</span>')) +
    '<div class="notice"><strong>Add an app</strong><p>The full catalog belongs in its own destination in the core window. Settings links to it.</p></div>',
  files: () => link("All apps", "apps") + group("Files on Studio",
    row("Enabled", "", toggle("filesEnabled", "Files enabled")) +
    row("App preferences", "The module’s own settings appear here.", '<span class="muted">Preview only</span>') +
    row("Access", "Background program allowed · runs as your OS user.", link("Review access", "access"))) +
    '<a class="text-link" href="index.html#surface/files" target="_blank" rel="noopener">Open Files in a new tab ↗</a>' +
    '<details><summary>Source & diagnostics</summary><p>Release, publisher, repository, helper logs and exact revision. Shown when needed.</p></details>',
  boards: () => group("Your boards", row("Overview", "2 sample cards · Studio", '<a class="text-link" href="index.html#surface/board" target="_blank" rel="noopener">Open in a new tab ↗</a>')) +
    '<p class="muted">Board layout editing stays with the board. Names, copies and removal live here.</p>',
  agents: () => group("Defaults",
    row("Build agent", "Used for building and editing apps.", select("buildAgent", "Build agent", ["Configured agent", "Ask each time"])) +
    row("Conversation app", "Where conversations open.", select("conversation", "Conversation app", ["Agent Harness"]))) +
    '<details><summary>Agent configuration</summary><p>Provider and executable details stay with the agent’s editor.</p></details>',
  computers: () => group("Computers",
    row("Studio", "This workspace’s hub.", '<span class="badge">Online</span>') +
    row("Laptop", "Last seen 10 minutes ago.", '<span class="muted">Offline</span>')) +
    link("Manage remote access", "access") +
    '<details><summary>Connection details</summary><p>Route information, stable identity and manual pairing are available here.</p></details>',
  access: () => group("Who can connect",
    row("Network access", "Controlled by your private-network rules. Orqella cannot list every person allowed by those rules.", '<span class="muted">Enabled</span>') +
    row("Approved devices", "Review devices and remove their access.", '<span class="muted">2 sample devices</span>')) +
    group("Independent apps", row("Files · phone", "Approved for Files on Studio.", '<span class="badge">Remembered</span>')) +
    '<div class="notice"><strong>Design proposal</strong><p>A remembered app approval would renew its own scoped session. This is not implemented by the demo.</p></div>',
  updates: () => '<div class="notice"><strong>You’re up to date</strong><p>Sample state. No update check has been made.</p></div>' +
    group("Update preferences", row("Check automatically", "", toggle("updatesAuto", "Check for updates automatically"))) +
    '<details><summary>Installed versions</summary><p>Client, hub, interface and app versions appear here. A pending update would show its version and impact in the review.</p></details>' +
    link("Interface recovery", "advanced"),
  backups: () => '<div class="notice"><strong>No backup in this sample workspace</strong><p>A full backup includes private hub data. Store it somewhere you trust.</p></div>' +
    group("Recovery", row("Create a backup", "Archive the hub’s settings, apps and data.", '<span class="muted">Prototype</span>') +
    row("Restore a backup", "Review its contents and destination before replacing data.", '<span class="muted">Prototype</span>')),
  advanced: () => group("Troubleshooting",
    row("Connection diagnostics", "Inspect recent connection events.", '<span class="muted">On demand</span>') +
    row("Interface recovery", "Choose or repair an installed interface.", '<span class="muted">Separate recovery page</span>') +
    row("Record activity", "", toggle("audit", "Record activity"))) +
    '<details><summary>Developer details</summary><p>API versions, origin, build hashes, raw event history and module sources are available here.</p></details>',
  about: () => '<p>Orqella brings your apps and computers together.</p><details><summary>Technical information</summary><p>This is a local design prototype. All names, states and data are samples.</p></details>'
};
let currentPage = "";
function renderNav() {
  const q = $("settingsSearch").value.toLowerCase().trim();
  const visible = pages.filter(p => `${p[1]} ${p[5]}`.toLowerCase().includes(q));
  $("settingsNav").innerHTML = [...new Set(visible.map(p => p[2]))].map(groupName =>
    `<div class="nav-group"><h2>${groupName}</h2>${visible.filter(p => p[2] === groupName).map(p =>
      `<a href="#settings/${p[0]}" ${p[0] === currentPage || currentPage === "files" && p[0] === "apps" ? 'aria-current="page"' : ""}>${p[1]}</a>`
    ).join("")}</div>`).join("");
  $("noSettings").hidden = visible.length > 0;
}
function settingsPage(key, focus) {
  if (!contents[key]) key = "general";
  currentPage = key;
  const info = pages.find(p => p[0] === key) || [key, key === "files" ? "Files" : "About Orqella", "", "Studio", ""];
  $("scope").textContent = info[3];
  $("pageTitle").textContent = info[1];
  $("pageIntro").textContent = info[4];
  $("settingsPage").innerHTML = contents[key]();
  $("saveStatus").textContent = "";
  for (const field of document.querySelectorAll("[data-setting]")) {
    if (mock.has(field.id)) {
      if (field.type === "checkbox") field.checked = mock.get(field.id);
      else field.value = mock.get(field.id);
    }
    field.addEventListener("change", () => {
      mock.set(field.id, field.type === "checkbox" ? field.checked : field.value);
      if (field.id === "theme") {
        document.documentElement.toggleAttribute("data-light", field.value === "Daybreak");
        $("saveStatus").textContent = "Previewing on this page.";
      } else $("saveStatus").textContent = "Changed in the demo only.";
    });
  }
  if ($("applyTheme")) $("applyTheme").onclick = () => { $("saveStatus").textContent = "Demo applied. No hub setting was changed."; };
  renderNav();
  if (focus) $("pageTitle").focus({ preventScroll:true });
}
function route(focus = false) {
  const [root, key] = location.hash.slice(1).split("/");
  const independent = root === "surface";
  $("surface").hidden = !independent;
  $("topbar").hidden = independent;
  $("control").hidden = independent;
  $("settings").hidden = root !== "settings";
  $("home").hidden = root === "settings";
  if (independent) {
    const board = key === "board";
    $("filesView").hidden = board;
    $("boardView").hidden = !board;
    $("surfaceTitle").textContent = board ? "Overview" : "Files";
    $("launchTitle").textContent = `Opening ${board ? "Overview" : "Files"}`;
    document.title = `${board ? "Overview" : "Files"} · Studio · Concept`;
  } else if (root === "settings") {
    $("settings").toggleAttribute("data-page", !!key);
    settingsPage(key || "general", focus && !!key);
    document.title = `Settings · ${$("pageTitle").textContent} · Concept`;
  } else document.title = "Orqella · Home · Concept";
}
$("settingsSearch").addEventListener("input", renderNav);
$("launcherSearch").addEventListener("input", event => {
  const q = event.target.value.toLowerCase();
  let count = 0;
  for (const card of $("launchGrid").children) {
    card.hidden = !card.dataset.name.toLowerCase().includes(q);
    if (!card.hidden) count++;
  }
  $("noApps").hidden = count > 0;
});
const timers = new Set();
function later(run, ms) {
  const timer = setTimeout(() => { timers.delete(timer); run(); }, ms);
  timers.add(timer);
}
function clearTimers() { for (const timer of timers) clearTimeout(timer); timers.clear(); }
function resetSurface() {
  clearTimers();
  $("accessGate").hidden = true;
  $("surfaceBody").hidden = false;
  $("launchCover").hidden = true;
  $("connectionStatus").textContent = "";
  $("submitDraft").disabled = false;
}
$("interrupt").onclick = () => {
  resetSurface();
  const node = $("draft");
  const before = node.value;
  const boardBefore = $("boardDraft").value;
  $("submitDraft").disabled = true;
  $("scenarioResult").textContent = "Connection paused. The draft remains editable.";
  later(() => { $("connectionStatus").textContent = "Reconnecting · your work stays here"; }, 800);
  later(() => {
    $("connectionStatus").textContent = "";
    $("submitDraft").disabled = false;
    $("scenarioResult").textContent = node === $("draft") && node.value === before && $("boardDraft").value === boardBefore
      ? "Resumed the same view. Draft unchanged. No page reload or submission."
      : "Resumed the same view, including edits made during the interruption. Nothing was submitted.";
  }, 3000);
};
function gate(revoked) {
  resetSurface();
  $("surfaceBody").hidden = true;
  $("accessGate").hidden = false;
  $("gateTitle").textContent = revoked ? "Access to Studio ended" : "Sign in to Studio";
  $("gateText").textContent = revoked
    ? "This app’s approval was removed. Ask the owner to approve it again. Retrying a connection cannot restore that approval."
    : "Your draft is held in this tab. Continue here to verify access to the same workspace.";
  $("signIn").hidden = revoked;
  $("scenarioResult").textContent = revoked ? "Revocation blocks automatic recovery. Reset demo to continue." : "In-place sign-in proposal. No authentication is performed.";
}
$("expire").onclick = () => gate(false);
$("revoke").onclick = () => gate(true);
$("signIn").onclick = () => { resetSurface(); $("scenarioResult").textContent = "Simulated same-workspace sign-in. Draft retained; no automatic submission."; };
$("cold").onclick = () => {
  resetSurface();
  $("launchCover").hidden = false;
  later(() => { $("launchCover").hidden = true; $("scenarioResult").textContent = "One opening canvas. This demonstrates presentation, not startup performance."; }, 1400);
};
$("reset").onclick = () => { resetSurface(); $("scenarioResult").textContent = "Demo reset. Draft retained."; };
$("submitDraft").onclick = () => { $("draftStatus").textContent = "Sample saved in memory. Nothing sent to a server."; };
window.addEventListener("hashchange", () => route(true));
route();
