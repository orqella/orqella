import { createInventory, createPreferences, createSession, machineLabels, shellReady, watchShell } from "./runtime/kit.js";
import { buildWorkshop, moduleAdmin, settingsFields, saveModuleSettings, themeCatalog, themeAdmin, reloadTheme } from "./runtime/admin.js";
import { presentApp } from "./runtime/apps.js";
import { createDownload, createFullscreen, createMicrophone, mount, openExternal, permissionReview,
  createInstanceHost, matchesInstance, reviewInstances } from "./runtime/surfaces.js";
import { cardKey, dashboardCards, downloadDraft, draftShelf, prepareEdit, readWorkspace, retryDashboardSync, saveEdit, syncDashboard, syncFleetDashboard, visibleCard } from "./runtime/workspace.js";

const machine = document.querySelector("select");
const main = document.querySelector("main");
const line = document.querySelector("[role=status]");
const nav = document.querySelector("nav");
const views = new Set();
const microphone = createMicrophone();
const fullscreen = createFullscreen();
let info, nodes, node, modules, pending;
let activePage, preferences;
let palette, stopWatching;
function activeTheme() {
  return { ...palette.themes.find(theme => theme.id === palette.selected), stamp: palette.stamp };
}
let generation = 0;
const shelves = new Map();
const hub = createSession({ onState(state) {
  if (["locked", "closed", "incompatible"].includes(state.phase)) {
    stopWatching?.();
    clear();
    machine.disabled = true;
    nav.replaceChildren();
    line.textContent = state.code === "dashboard_disabled" ? "Dashboard disabled. Choose a hub with dashboard serving enabled."
      : `Session ${state.phase}. Reopen the dashboard from your hub.`;
    if (state.code === "reconnect_required") location.reload();
    else if (state.phase !== "closed") {
      button(main, "Retry", () => location.reload());
      shellReady();
    }
  }
} });
const selection = createInventory(hub);
if (hub.adapter.documentUrl) {
  for (const link of document.querySelectorAll("a[href]")) link.href = hub.adapter.documentUrl(link.href);
}
function add(parent, tag, text) {
  const el = document.createElement(tag);
  el.textContent = text;
  parent.append(el);
  return el;
}
function button(parent, label, run) {
  const el = add(parent, "button", label);
  el.onclick = async () => {
    const active = generation;
    el.disabled = true;
    try { await run(); }
    catch (error) { if (active === generation) line.textContent = error.message; }
    finally { el.disabled = false; }
  };
  return el;
}
function clientControls(adapter) {
  if (!adapter.settings && !adapter.openConnectionSettings && !adapter.switchHub && !adapter.disconnect) return;
  const panel = add(document.querySelector("header"), "details", "");
  add(panel, "summary", "Client");
  const controls = add(panel, "footer", "");
  if (adapter.settings) button(controls, "Desktop settings", async () => {
    const signal = pending?.signal;
    try {
      if (await adapter.settings(signal)) return;
    } catch { /* Leave the dashboard and recovery usable. */ }
    if (!signal?.aborted) line.textContent = "Desktop settings unavailable.";
  });
  if (adapter.openConnectionSettings) button(controls, "Connection settings", () => adapter.openConnectionSettings());
  for (const [method, label] of [["switchHub", "Switch hub"], ["disconnect", "Disconnect"]]) {
    if (adapter[method]) button(controls, label, () => {
      if (!confirm(`${label}? Unsaved work in this view will be lost.`)) return;
      hub.close();
      adapter[method]();
    });
  }
}
clientControls(hub.adapter);

// Only the read-only module list can be pulled to refresh. Never intercept
// gestures in a frame or reload a form with an unsaved edit.
let allowRefresh = false, lastRefresh;
function refreshGesture(allowed) {
  allowRefresh = allowed;
  if (!hub.adapter.setPullToRefresh) return;
  const atTop = allowed && window.scrollY <= 0;
  if (lastRefresh?.refreshable === allowed && lastRefresh.atTop === atTop) return;
  try {
    hub.adapter.setPullToRefresh({ refreshable: allowed, atTop });
    lastRefresh = { refreshable: allowed, atTop };
  } catch { /* The native connection may already be closed. */ }
}
refreshGesture(false);
if (hub.adapter.setPullToRefresh) window.addEventListener("scroll", () => refreshGesture(allowRefresh), { passive: true });
// The chooser replaces the history entry on reload. Keep only a tab-scoped
// marker; never save the private route, an app URL or a handoff.
function rememberPage(module, kind) {
  if (module) preferences.setItem("page", JSON.stringify({ node: module.remote_node || "local", module: module.id, kind }));
  else preferences?.removeItem("page");
}
function clear() {
  generation++;
  refreshGesture(false);
  activePage = undefined;
  pending?.abort();
  if (hub.state.phase !== "closed") rememberPage();
  pending = new AbortController();
  for (const view of views) view.dispose();
  views.clear();
  main.replaceChildren();
}
function article(title, detail) {
  const root = add(main, "article", "");
  add(root, "h2", title);
  if (detail) add(root, "small", detail);
  return root;
}
function peerEnded(reason) {
  const { name, id } = node;
  clear();
  modules = [];
  nodes = nodes.filter(n => n.id !== id);
  node = nodes.find(n => n.id === "local");
  machine.value = "local";
  for (const option of [...machine.options]) if (option.value === id) option.remove();
  line.textContent = "Machine access ended";
  const root = article(name, reason === "denied" ? "This machine denied access." : "This machine was removed from the hub.");
  const url = new URL(location.href);
  url.searchParams.delete("module");
  history.replaceState(null, "", url);
  button(root, "Open this hub", async () => {
    const { signal } = pending;
    const current = await hub.nodes(signal);
    if (signal.aborted) return;
    nodes = current;
    machine.replaceChildren();
    for (const entry of nodes) add(machine, "option", `${entry.name} · ${entry.id}`).value = entry.id;
    machine.value = "local";
    await machine.onchange();
  }).focus();
}
async function launch(payload, module, surface, dashboardId) {
  if (hub.adapter.appWindows && hub.adapter.openApp) {
    const { signal } = pending;
    try {
      await presentApp(payload, { hub, info, adapter: hub.adapter, signal });
    } catch (error) {
      if (!signal.aborted) line.textContent = error.message;
      throw error;
    }
    return;
  }
  clear();
  rememberPage(module, "app");
  const { signal } = pending;
  const root = article(payload.title || payload.mount, `${payload.node} · application`);
  root.classList.add("expanded");
  const notice = add(root, "p", "Opening application…");
  try {
    await presentApp(payload, {
      hub, info, adapter: hub.adapter, signal, show: () => add(root, "iframe", ""),
      onNative() { line.textContent = "Application open. Close it to return to Atlas."; },
      onReturn() {
        if (signal.aborted) return;
        if (surface === "overview") return void show(dashboardId ? "Dashboards" : "Cards", dashboardId);
        clear();
        rememberPage(module, "app");
        const closed = article("Application closed", module.name);
        if (module.has_page) button(closed, "Reopen module", () => chooseSurface(module, "page"));
        button(closed, "Home", () => show("Cards")).focus();
        line.textContent = "Application closed";
      },
    });
    notice.remove();
  } catch (error) {
    if (signal.aborted) return;
    root.querySelector("iframe")?.remove();
    notice.textContent = error.message;
    button(root, dashboardId ? "Back to dashboard" : "Retry", () => dashboardId ? show("Dashboards", dashboardId)
      : chooseSurface(module, module.has_page ? "page" : surface)).focus();
  }
}
async function wakeDestination({ node: id, start }, { signal }) {
  const destination = nodes.find(entry => entry.id === id);
  if (!destination || destination.access_denied) throw new Error("Select an available machine manually.");
  const controller = new AbortController();
  const notice = document.createElement("article");
  notice.textContent = `Waking ${destination.name} · ${id}… `;
  main.before(notice);
  const previous = document.activeElement;
  button(notice, "Cancel wake", () => controller.abort()).focus();
  try {
    const result = await start(AbortSignal.any([controller.signal, signal]));
    if (result?.ok !== true || result.node !== id || result.online !== true) throw new Error("Machine did not come online.");
    return true;
  } catch (error) {
    if (!signal.aborted) line.textContent = controller.signal.aborted ? "Wake cancelled." : error.message;
    return false;
  } finally {
    if (notice.contains(document.activeElement)) previous?.focus();
    notice.remove();
  }
}
async function ensureOnline(id, signal) {
  if (id === "local") return false;
  const target = hub.target(id);
  const status = machineLabels(await target.probe(signal)).find(entry => entry.id === id);
  signal.throwIfAborted();
  if (!status || status.access_denied || typeof status.online !== "boolean") throw new Error("Machine unavailable or access denied.");
  if (status.online) return false;
  if (!status.wake) throw new Error(status.error || "Machine offline. No verified wake route.");
  if (!await wakeDestination({ node: id, start: target.wake }, { signal })) return null;
  signal.throwIfAborted();
  return true;
}
async function chooseSurface(module, surface) {
  const { signal } = pending;
  if (!node.local) {
    if (await ensureOnline(node.id, signal) === null) return;
    const { modules: inventory } = await selection.select(node.id, signal);
    signal.throwIfAborted();
    module = inventory.find(entry => entry.id === module.id && entry.remote_node === node.id);
    if (!module?.enabled || !module[`has_${surface}`]) throw new Error("Module unavailable on this machine.");
    modules = inventory;
  }
  draw(module, surface, true);
}
async function openPage(link, caller, dashboardId) {
  const { signal } = caller;
  const destination = nodes.find(entry => entry.id === link.node);
  if (!destination) throw new Error("Select the destination machine manually.");
  if (link.wake && !destination.local) {
    const woke = await ensureOnline(destination.id, signal);
    if (woke === null) throw new Error("Wake cancelled or machine still offline.");
    link = { ...link, woke };
  }
  const { modules: inventory } = await selection.select(destination.id, signal);
  signal.throwIfAborted();
  const viewer = inventory.find(item => item.id === link.module && item.has_page && item.enabled);
  if (!viewer || !matchesInstance(viewer, link.expected)) throw new Error("Module page unavailable on this machine.");
  machine.value = destination.id;
  node = destination;
  modules = inventory;
  draw(viewer, "page", true, link.path || "/", dashboardId);
  line.textContent = `${destination.name} · ${viewer.name}`;
  return { ok: true, module: viewer.id, node: destination.id, path: link.path || "/", woke: !!link.woke };
}
function draw(module, surface, expanded = false, path = "/", dashboardId, replace, owner = node, onUnavailable) {
  if (expanded && !replace) clear();
  const root = article(module.name, `${dashboardId ? owner.label : owner.name} · ${surface}`);
  replace?.replaceWith(root);
  root.classList.toggle("expanded", expanded);
  if (expanded) {
    if (dashboardId) button(root, "Back to dashboard", () => show("Dashboards", dashboardId));
    else button(root, "Back to modules", () => show("Modules"));
    if (surface === "page" && module.enabled && module.has_page && info.platform.features.includes("modules.home") &&
        hub.adapter.resolveApp && hub.adapter.openApp) {
      const target = { machine: info.config.machine_id, node: owner.id, module: module.id };
      button(root, "Add to Home Screen", async () => {
        const choice = module.instances?.navigation === 1 && info.platform.features.includes("instances.home")
          ? await reviewInstances(hub.request, target, pending.signal) : "single";
        if (!choice || !root.isConnected) return;
        const signal = AbortSignal.timeout(15000);
        const grant = choice.grant || await hub.request("/api/v1/pages/access", { method: "POST", body: target, signal });
        const host = new URL(grant.origin).hostname;
        if (grant.origin !== `http://${host}` || !/^[a-f0-9]{48}\.pages\.orqella\.invalid$/.test(host) ||
            !/^[a-f0-9]{32}$/.test(grant.code)) throw new Error("Invalid page grant");
        const base = await hub.adapter.resolveApp({ host, node: choice.grant ? "local" : target.node, mount: choice.mount || module.id }, signal);
        if (!root.isConnected || node.id !== target.node) return;
        if (!await hub.adapter.openApp({ title: choice.grant ? module.name : `${grant.title} · ${target.node}`,
          url: `${base}/?__orqella_access=${grant.code}` })) throw new Error("Could not open the module");
      });
    }
    const heading = root.querySelector("h2");
    heading.tabIndex = -1;
    heading.focus();
  }
  const open = !expanded && dashboardId && module.has_page && button(root, "Open", () =>
    openPage({ node: owner.id, module: module.id }, pending, dashboardId));
  const loading = add(root, "p", "Connecting…");
  let fullscreenOwner;
  async function openWindow(payload, caller) {
    if (hub.adapter.appWindows && fullscreenOwner && !fullscreenOwner.aborted) {
      await fullscreen.request({ enabled: false }, { signal: fullscreenOwner });
    }
    caller.signal.throwIfAborted();
    return launch(payload, module, surface, dashboardId);
  }
  let paused;
  let offered;
  function external({ url }, { signal }) {
    return openExternal(url, { signal, frame: root.querySelector("iframe"), offer(prompt) {
      if (offered) throw new Error("Dismiss the previous external link first.");
      offered = prompt;
      const row = add(root, "footer", `External link · ${prompt.host} `);
      button(row, "Open", () => {
        if (!prompt.open()) line.textContent = "Could not open link. Check browser settings.";
      });
      button(row, "Dismiss", prompt.dismiss);
      return () => {
        offered = null;
        if (!signal.aborted && row.contains(document.activeElement)) root.querySelector("iframe")?.focus();
        row.remove();
      };
    } });
  }
  try {
    const view = mount(root, {
      hub, node: owner, module, surface, path, microphone, theme: activeTheme(),
      onEvent(event) {
        if (event.type === "paused" && !paused) {
          paused = add(root, "p", "Connection interrupted. Module access paused while reconnecting…");
          paused.setAttribute("role", "status");
          loading.before(paused);
        }
        if (["resumed", "closed", "replaced"].includes(event.type)) {
          paused?.remove();
          paused = null;
        }
        if (event.type === "loading" || event.type === "ready") {
          loading.textContent = "Connecting…";
          loading.hidden = event.type === "ready";
        }
        if (event.type === "height") view.frame.style.height = `${event.height}px`;
        if (event.type === "timeout" || event.type === "error") {
          loading.hidden = false;
          loading.textContent = event.type === "timeout" ? "Module hasn’t responded yet. " : "Module couldn’t load. ";
          button(loading, "Retry", () => {
            if (confirm(`Restart ${module.name} at its entry page? Unsaved work in this view will be lost.`)) view.navigate("/");
          });
        }
        if (event.type === "unavailable") {
          if (event.withdrawal && !dashboardId) return peerEnded(event.withdrawal);
          if (expanded) { activePage = undefined; rememberPage(); }
          loading.hidden = false;
          loading.textContent = event.withdrawal ? "Machine access ended." : "Module disabled or removed.";
          if (open) open.remove();
          views.delete(view);
          onUnavailable?.(root);
        }
        if (event.type === "replaced") {
          if (expanded) { activePage = undefined; rememberPage(); }
          loading.hidden = false;
          loading.textContent = `Disconnected · ${module.name} ${event.version} available. Copy any unsaved work. `;
          button(loading, "Reopen", async () => {
            if (!confirm(`Open ${module.name} ${event.version}? Unsaved work in this view will be lost.`)) return;
            const next = await event.review(pending.signal);
            if (!root.isConnected) return;
            view.dispose();
            views.delete(view);
            if (owner.id === node.id) modules = modules.map(item => item.id === next.id ? next : item);
            draw(next, surface, expanded, "/", dashboardId, root, owner, onUnavailable);
          });
        }
      },
      handlers: {
        download: createDownload(),
        instances: surface === "page" && info.platform.features.includes("modules.instances") ?
          createInstanceHost(hub.request, (link, caller) => openPage(link, caller, dashboardId)) : undefined,
        "module.open": ({ path }, caller) => {
          if (dashboardId) return openPage({ node: owner.id, module: module.id, path }, caller, dashboardId);
          draw(module, "page", true, path);
          return { ok: true };
        },
        "modules.wake": wakeDestination,
        "modules.open": (link, caller) => openPage(link, caller, dashboardId),
        "external.open": external,
        "shell.fullscreen": (params, caller) => {
          fullscreenOwner = caller.documentSignal;
          return fullscreen.request(params, caller);
        },
        "app.open": openWindow,
        "hook.open": async (open, caller) => {
          if (open.external) return external(open, caller);
          if (open.app) return openWindow(open.app, caller);
          if (!open.module) return false;
          await openPage({ node: open.node || owner.id, module: open.module, path: open.path }, caller, dashboardId);
          return true;
        },
      },
    });
    views.add(view);
    if (expanded && surface === "page") {
      activePage = module.id;
      rememberPage(module, path && path !== "/" ? "private" : "root");
    }
  } catch (error) { loading.textContent = error.message; }
}
function inventory() {
  for (const module of modules) {
    const root = article(module.name, `${module.id} · ${module.version}`);
    add(root, "p", module.enabled ? module.description : "Disabled");
    const actions = add(root, "footer", "");
    for (const surface of ["page", "overview", "settings"]) {
      if (module.enabled && module[`has_${surface}`]) button(actions, surface, () => chooseSurface(module, surface));
    }
    button(actions, "Manage", () => manage(module));
  }
}
function settings(module) {
  const fields = settingsFields(module);
  const changes = module.config_changes;
  if (!module.config_schema?.fields?.length && !changes?.removed?.length) return;
  const root = article("Settings", `${module.name} · ${node.name}`);
  for (const key of ["reset", "removed", "restored"]) {
    if (changes?.[key]?.length) add(root, "p", `Last update · ${key}: ${changes[key].join(", ")}`);
  }
  if (fields.length !== module.config_schema?.fields?.length) add(root, "p", "Some settings need a newer dashboard.");
  if (!fields.length) return;
  const inputs = fields.map(field => {
    const label = add(root, "label", field.label);
    const input = add(label, field.type === "select" ? "select" : "input", "");
    input.name = field.key;
    if (field.type === "select") {
      for (const item of field.options) add(input, "option", item.label).value = item.value;
    } else {
      input.type = field.type === "boolean" ? "checkbox" : field.type;
      if (field.type === "number") {
        input.min = field.min ?? "";
        input.max = field.max ?? "";
        input.step = field.step ?? "any";
      }
    }
    input.disabled = !module.config_revision;
    const set = value => {
      if (field.type === "boolean") input.checked = value;
      else input.value = value;
    };
    set(module.config[field.key] ?? field.default);
    if (field.help) add(root, "small", field.help);
    const read = () => field.type === "boolean" ? input.checked :
      field.type === "number" ? input.valueAsNumber : input.value;
    return { field, set, read, initial: read() };
  });
  if (!module.config_revision) return add(root, "p", "Update Orqella on this machine to edit settings.");
  const footer = add(root, "footer", "");
  button(footer, "Defaults", () => inputs.forEach(({ field, set }) => set(field.default)));
  button(footer, "Save settings", async () => {
    const active = generation;
    const patch = Object.fromEntries(inputs.filter(item => item.read() !== item.initial)
      .map(({ field, read }) => [field.key, read()]));
    root.inert = true;
    try {
      const saved = await saveModuleSettings(hub.target(node.id), module, patch, pending.signal);
      if (generation !== active) return;
      await show("Modules");
      if (saved.sidecar_error && generation === active + 1) line.textContent = saved.sidecar_error;
    } finally { root.inert = false; }
  });
}
function manage(module) {
  clear();
  const active = generation;
  const root = article(module.name, `${node.name} · ${module.version}`);
  const admin = moduleAdmin(hub, node.id);
  const review = permissionReview(hub.target(node.id), module);
  if (review.readOnly) add(root, "p", review.readOnly);
  if (review.backendNotice) add(root, "p", review.backendNotice);
  if (review.removed.length) add(root, "p", `Removed: ${review.removed.join(", ")}`);
  if (review.policyChanged) add(root, "p", "Backend policy changed. Review its access again.");
  if (review.unsandboxed) add(root, "p", "Backend may run as you outside the sandbox.");
  if (review.command.length) add(root, "p", `Command: ${review.command.join(" ")}`);
  if (review.readPaths.length) add(root, "p", `Read paths: ${review.readPaths.join(", ")}`);
  if (review.networkRequested) add(root, "p", "Network access requested.");
  for (const tool of review.tools) {
    add(root, "p", `MCP · ${tool.name} (${tool.mutating ? "changes state" : "read-only"}): ${tool.description}`);
  }
  const fields = review.rows.map(row => {
    const label = add(root, "label", "");
    const field = add(label, "input", "");
    field.type = "checkbox";
    field.checked = row.granted && !row.unavailable;
    field.disabled = !!review.readOnly || row.unavailable;
    field.value = row.name;
    label.append(`${row.name}${row.added ? " · new" : ""}${row.pending ? " · pending" : ""} — ${row.description}`);
    return field;
  });
  const actions = add(root, "footer", "");
  if (fields.length && !review.readOnly) button(actions, "Save permissions", async () => {
    const permissions = fields.filter(field => field.checked).map(field => field.value);
    const unsandboxed = permissions.includes("backend") && review.unsandboxed;
    const warning = unsandboxed ? "\nThis backend can run commands outside the sandbox as you." : "";
    if (!confirm(`Save permissions for ${module.id} on ${node.name} (${node.id})?${warning}`)) return;
    const result = await review.save(permissions, { acknowledgeUnsandboxed: unsandboxed, signal: pending.signal });
    if (active !== generation) return;
    await show("Modules");
    if (result.sidecar_error && generation === active + 1) line.textContent = result.sidecar_error;
  });
  const toggle = module.enabled ? "disable" : "enable";
  button(actions, toggle, async () => {
    if (!confirm(`${toggle} · ${module.name} on ${node.name} (${node.id})?`)) return;
    const result = await admin.setEnabled(module.id, !module.enabled, pending.signal);
    if (active !== generation) return;
    await show("Modules");
    if (result.sidecar_error) line.textContent = `Enabled, but startup failed: ${result.sidecar_error}`;
  });
  add(root, "p", `${module.source} · ${module.git?.commit_short || "No Git revision"}`);
  add(actions, "a", "Export code").href = admin.exportPath(module.id);
  if (module.backend === "sidecar") {
    const signal = pending.signal;
    const status = add(root, "p", review.backendNotice ? "Backend unsupported" : `Backend: ${module.sidecar?.state || "stopped"}`);
    const log = add(root, "pre", "");
    log.hidden = true;
    const toggleLog = button(actions, "Show log", async () => {
      if (log.hidden) log.textContent = await admin.log(module.id, signal) || "No sidecar log yet.";
      log.hidden = !log.hidden;
      toggleLog.textContent = log.hidden ? "Show log" : "Hide log";
    });
    const restart = button(actions, "Restart sidecar", async () => {
      if (!confirm(`Restart ${module.id} on ${node.name} (${node.id})?`)) return;
      const result = await admin.restart(module.id, signal);
      status.textContent = `Backend: ${result.sidecar.state}`;
      log.hidden = true;
      toggleLog.textContent = "Show log";
    });
    restart.disabled = !!review.backendNotice || !module.enabled || !module.granted_permissions.includes("backend");
  }
  if (/^(git|index):/.test(module.source)) {
    button(actions, "Review update", () => reviewChange(admin, { action: "update", id: module.id }));
  }
  button(actions, "Uninstall", async () => {
    if (!confirm(`Remove ${module.id} (${module.source}) on ${node.name} (${node.id})? Code, settings and grants are removed. Runtime and storage are kept separately.`)) return;
    await admin.remove(module, pending.signal);
    if (active === generation) await show("Modules");
  });
  settings(module);
}
async function reviewChange(admin, input) {
  clear();
  const { signal } = pending;
  line.textContent = `Checking the release on ${node.name}…`;
  const cancel = button(main, "Cancel", () => show("Modules"));
  let review;
  try { review = await admin.preview(input, signal); }
  catch (error) {
    if (!signal.aborted) line.textContent = error.message;
    return;
  }
  if (signal.aborted) return;
  cancel.remove();
  line.textContent = `Review changes on ${node.name}`;
  const { plan, approval } = review;
  const root = article(`Review ${plan.id} · ${plan.action}`, `${node.name} (${admin.node})`);
  if (approval) add(root, "p", approval === "unsigned"
    ? "Unsigned code. Only continue if you trust the source."
    : "Verified signature from an unfamiliar publisher. Approval covers this release only.");
  if (plan.customized) add(root, "p", "This replaces customized code.");
  if (plan.source_changed) add(root, "p", "Settings and grants reset. Data is retained separately.");
  if (plan.signer_changed) add(root, "p", "Git signer changed. All grants reset. Data stays and the new code can read existing settings immediately.");
  if (plan.rollback) add(root, "p", "Code rollback does not undo changes to data.");
  const { confirmation, ...details } = plan;
  add(root, "pre", JSON.stringify(details, null, 2));
  const current = pending.signal;
  button(root, "Cancel", () => show("Modules"));
  button(root, approval ? "Approve this release once" : "Apply change", async () => {
    const result = await review.apply({ approveOnce: approval, signal: current });
    if (current.aborted) return;
    await show("Modules");
    if (result.sidecar_error) line.textContent = `Installed, but startup failed: ${result.sidecar_error}`;
  });
}
function software() {
  const admin = moduleAdmin(hub, node.id);
  const root = article("Install or restore", `${node.name} (${node.id})`);
  const source = add(root, "input", "");
  source.placeholder = "Git URL or folder on this machine";
  source.setAttribute("aria-label", source.placeholder);
  button(root, "Review install", () => {
    const value = source.value.trim();
    return reviewChange(admin, { action: "install", ...(/^(https?:|ssh:|git@|git:|file:)/.test(value)
      ? { url: value } : { path: value }) });
  });
  const signal = pending.signal;
  const list = add(root, "section", "");
  button(root, "Catalog", async () => {
    const catalog = await admin.catalog(signal);
    list.replaceChildren();
    add(list, "p", `${catalog.platform} · ${catalog.index_url}`);
    for (const entry of catalog.modules) {
      add(list, "p", `${entry.name} · ${entry.publisher.name} · ${entry.latest_version || entry.incompatible_reason}`);
      if (entry.compatible) button(list, `Review ${entry.id}`, () =>
        reviewChange(admin, { action: "install", index_id: entry.id, index_version: entry.latest_version }));
    }
  });
  button(root, "History", async () => {
    const history = await admin.history(signal);
    list.replaceChildren();
    if (!history.code.length && !history.retained.length) add(list, "p", "No snapshots.");
    for (const record of history.code) {
      button(list, `Review rollback · ${record.id} ${record.version} · ${record.at}`, () =>
        reviewChange(admin, { action: "restore", id: record.id, snapshot: record.snapshot }));
    }
    for (const record of history.retained) {
      const label = `${record.id} · ${record.source} · ${record.at} on ${node.name} (${node.id})`;
      const target = modules.find(item => item.id === record.id);
      add(list, "p", label);
      if (target) button(list, "Restore data", async () => {
        if (!confirm(`Give ${target.source} access to runtime and storage from ${label}? Current data is kept separately.`)) return;
        const result = await admin.restoreData(record, target, signal);
        if (!signal.aborted) await show("Modules");
        if (result.sidecar_error) line.textContent = `Restored, but startup failed: ${result.sidecar_error}`;
      });
      button(list, "Delete data", async () => {
        if (!confirm(`Permanently delete retained runtime and storage from ${label}?`)) return;
        await admin.deleteData(record, signal);
        if (!signal.aborted) await show("Software");
      });
    }
  });
}
async function boardMachines(signal) {
  const current = machineLabels(await hub.nodes(signal));
  signal.throwIfAborted();
  // A machine may have appeared since startup. Keep page links and Wake
  // in sync with the same discovery result used to populate the board.
  const selected = machine.value;
  nodes = current;
  machine.replaceChildren();
  for (const entry of current) add(machine, "option", entry.label).value = entry.id;
  machine.value = selected;
  return current;
}

async function boardInventories(owners, signal) {
  const result = new Map();
  const queue = owners.filter(owner => !owner.access_denied && owner.online !== false);
  async function load() {
    while (queue.length && !signal.aborted) {
      const owner = queue.shift();
      try { result.set(owner.id, await hub.target(owner.id).modules(signal)); }
      catch { /* Show unavailable slots without substituting another owner. */ }
    }
  }
  await Promise.all(Array.from({ length: Math.min(4, queue.length) }, load));
  return result;
}

function viewDashboard(dashboard, cards, owners) {
  clear();
  const { signal } = pending;
  const missing = new Map();
  let timer, loading = false;
  function attach(item, module, owner, slot) {
    draw(module, "overview", false, "/", dashboard.id, slot, owner, root => {
      if (signal.aborted) return;
      missing.set(item, root);
      if (!loading && !timer) timer = setTimeout(reconnect, 10000);
    });
  }
  for (const item of cards) {
    const owner = owners.find(n => n.id === item.node);
    if (item.module) {
      attach(item, item.module, owner);
      continue;
    }
    const slot = article(item.id, `${owner?.label || item.node} · Card unavailable`);
    if (!item.id || !item.node || cardKey(item.node, item.id) !== item.key) continue;
    missing.set(item, slot);
    if (owner?.wake && !owner.online && !owner.access_denied) button(slot, "Wake", async () => {
      if (await ensureOnline(item.node, signal) !== null) await reconnect();
    });
  }
  line.textContent = `${dashboard.name} · ${cards.length} cards`;
  // Share discovery and one inventory per machine across missing cards.
  // Live documents monitor their own grants and reconnect independently.
  async function reconnect() {
    if (loading || signal.aborted || !missing.size) return;
    clearTimeout(timer);
    timer = undefined;
    loading = true;
    try {
      if (document.hidden) return;
      const wanted = new Set([...missing.keys()].map(item => item.node));
      const live = (await boardMachines(signal)).filter(n => wanted.has(n.id));
      const inventories = await boardInventories(live, signal);
      if (signal.aborted) return;
      for (const [item, slot] of missing) {
        const next = inventories.get(item.node)?.find(m => m.id === item.id && m.enabled && m.has_overview);
        if (!next || !slot.isConnected) continue;
        missing.delete(item);
        attach(item, next, live.find(n => n.id === item.node), slot);
      }
    } catch { /* Keep the authored slots during discovery failures. */ }
    finally {
      loading = false;
      if (missing.size && !signal.aborted) timer = setTimeout(reconnect, 10000);
    }
  }
  if (missing.size) timer = setTimeout(reconnect, 10000);
  signal.addEventListener("abort", () => clearTimeout(timer), { once: true });
}

function syncControls(root, doc, dashboard, signal) {
  const details = add(root, "details", "");
  add(details, "summary", "Sync");
  if (!info.platform.features.includes("dashboards.sync.checked")) {
    add(details, "p", "Update this hub to sync a saved dashboard.");
    return;
  }
  const fleet = info.platform.features.includes("dashboards.sync.fleet");
  add(details, "p", `${fleet ? "Sync keeps machine assignments." : "Update this hub to sync machine assignments."} Use local modules projects a template instead. Both replace matching dashboards on other machines.`);
  const results = add(details, "section", "");
  results.setAttribute("aria-live", "polite");
  const start = button(details, "Sync to all machines", () => send());
  start.hidden = !fleet;
  const template = button(details, "Use local modules", () => send(null, true));
  async function send(previous, local = false) {
    template.disabled = start.disabled = true;
    results.textContent = "Syncing…";
    try {
      const report = previous ? await retryDashboardSync(hub, dashboard.id, previous, signal)
        : await (local ? syncDashboard : syncFleetDashboard)(hub, doc, dashboard.id, signal);
      if (signal.aborted) return;
      results.replaceChildren();
      if (!report.peers.length) add(results, "p", "No other machines to sync.");
      for (const peer of report.peers) {
        const outcome = peer.ok ? "Saved" : peer.error || "Save not confirmed";
        add(results, "p", `${peer.name} (${peer.id}) · ${outcome}`);
        if (peer.omitted?.length) add(results, "small", `Omitted: ${peer.omitted.join(", ")}`);
      }
      if (report.retry && report.peers.some(peer => !peer.ok)) {
        button(results, "Retry failed machines", () => send(report));
      }
    } catch (error) {
      if (!signal.aborted) results.textContent = error.status === 409
        ? "The saved dashboard changed. Reopen Dashboards and review it before syncing again."
        : "Sync not confirmed. Check the destinations before trying again.";
    } finally { template.disabled = start.disabled = false; }
  }
}

function buildRequest(builds, options, signal) {
  const root = article("New module", `${node.name} (${node.id})`);
  if (!options) return add(root, "p", "Update this machine for reviewed builds.");
  if (!options.configured || !options.available) {
    return add(root, "p", "Configure an available Build agent in Official UI → Settings → Agents on this machine.");
  }
  add(root, "p", `${options.agent} will work in a staging folder. Review the changes before installing.`);
  const prompt = add(add(root, "label", "What should the module do?"), "textarea", "");
  prompt.name = "request";
  prompt.rows = 4;
  const progress = add(root, "p", "");
  progress.setAttribute("aria-live", "polite");
  const start = button(root, "Start reviewed build", async () => {
    if (!prompt.value.trim()) return prompt.focus();
    prompt.readOnly = true;
    progress.textContent = "Starting…";
    try {
      const job = await builds.start({ prompt: prompt.value, review: true }, signal);
      if (signal.aborted) return;
      start.remove();
      progress.textContent = "Build accepted. Waiting for changes…";
      const refresh = async () => {
        const current = (await builds.list(signal)).find(item => item.id === job.id);
        if (signal.aborted) return;
        if (!current || !["running", "queued"].includes(current.status)) return show("Build review");
        timer = setTimeout(() => refresh().catch(() => {
          if (!signal.aborted) progress.textContent = "Build status unavailable. Reopen Build review to check.";
        }), 1000);
      };
      let timer;
      signal.addEventListener("abort", () => clearTimeout(timer), { once: true });
      await refresh();
    } catch (error) {
      prompt.readOnly = false;
      progress.textContent = "Check Build review before starting another job.";
      throw error;
    }
  });
}

async function show(tab, dashboardId, prepared, pageId) {
  clear();
  const active = generation;
  const signal = pending.signal;
  for (const item of nav.children) item.setAttribute("aria-pressed", String(item.textContent === tab));
  line.textContent = `Loading ${node.name}…`;
  try {
    const items = tab === "Dashboards" ? [] : prepared ?? (await selection.select(node.id, signal)).modules;
    if (active !== generation) return;
    modules = items;
    if (pageId && tab === "Cards") {
      const page = items.find(item => item.id === pageId && item.enabled && item.has_page);
      if (page) {
        line.textContent = `${node.name} · ${page.name}`;
        return draw(page, "page", true);
      }
    }
    if (tab === "Modules") {
      inventory();
      refreshGesture(true);
    }
    if (tab === "Software") software();
    if (tab === "Cards") {
      for (const item of modules.filter(m => m.enabled && m.has_overview)) draw(item, "overview");
    }
    if (tab === "Dashboards") {
      if (!shelves.has(node.id)) shelves.set(node.id, draftShelf({
        hub: info.config.machine_id, product: "io.orqella.examples.atlas", target: node.id,
      }));
      const shelf = shelves.get(node.id);
      const submit = async record => {
        if (shelf.get(record.id)?.token !== record.token) return show(tab);
        const saved = await saveEdit(hub, record.data, signal);
        shelf.clear(record);
        if (active !== generation) return;
        await show(tab);
        if (saved.copy) line.textContent = `Both edits kept. Your changes are in ${saved.copy.name}.`;
      };
      function offer(record, detail) {
        const row = article(`Local draft · ${record.data.dashboard.name}`, detail);
        button(row, "Download private draft", () => downloadDraft(record));
        button(row, "Retry save", () => submit(record));
      }
      for (const record of shelf.list()) offer(record, "Save not confirmed. Free space on the hub before retrying if the list is full.");
      const doc = await readWorkspace(hub, signal);
      const owners = await boardMachines(signal);
      const inventories = await boardInventories(owners, signal);
      if (active !== generation) return;
      modules = inventories.get(node.id) || [];
      const commit = async (id, change) => {
        const edit = prepareEdit(doc, id, change);
        const { record, durable } = shelf.save(edit.copyId, edit);
        try { await submit(record); }
        catch (error) {
          if (active !== generation) return;
          offer(record, durable ? "Saved on this device only." : "Only in this tab. Download before leaving.");
          throw error;
        }
      };
      const create = article("New dashboard", "Shared on this hub");
      const name = add(add(create, "label", "Dashboard name"), "input", "");
      name.name = "dashboard";
      button(create, "Create dashboard", () => commit(`dashboard-${crypto.randomUUID()}`, {
        create: true, name: name.value,
      }));
      for (const dashboard of doc.dashboards) {
        const root = article(dashboard.name, "Shared on this hub");
        const profile = matchMedia("(max-width: 680px)").matches ? "mobile" : "desktop";
        const cards = dashboardCards(dashboard, owners.map(n => [n.id, inventories.get(n.id) || []]), doc.layouts[dashboard.id]?.[profile]);
        const viewCards = () => viewDashboard(dashboard, cards, owners);
        if (dashboardId === dashboard.id) return viewCards();
        button(root, "View cards", viewCards);
        button(root, "Rename", async () => {
          const name = prompt("New dashboard name", dashboard.name)?.trim();
          if (!name || dashboard.name === name) return;
          await commit(dashboard.id, { name });
        });
        const editor = add(root, "details", "");
        add(editor, "summary", "Cards on all machines");
        const search = add(editor, "input", "");
        search.placeholder = "Search cards and machines";
        search.type = "search";
        const toggles = [];
        function toggle(key, text, checked) {
          const label = add(editor, "label", "");
          const input = add(label, "input", "");
          input.type = "checkbox";
          input.value = key;
          input.checked = checked;
          label.append(text);
          toggles.push({ input, label, original: checked });
        }
        for (const owner of owners) {
          for (const module of inventories.get(owner.id) || []) {
            if (module.enabled && module.has_overview) toggle(cardKey(owner.id, module.id),
              `${owner.label} · ${module.name} · ${module.id}`, visibleCard(dashboard, owner.id, module));
          }
        }
        for (const item of cards) if (!item.module) toggle(item.key, `${item.key} · unavailable`, true);
        search.oninput = () => {
          for (const { label, input } of toggles) {
            label.hidden = !`${label.textContent} ${input.value}`.toLowerCase().includes(search.value.trim().toLowerCase());
          }
        };
        if (!toggles.length) add(editor, "p", "No enabled cards.");
        else button(editor, "Save cards", () => {
          const changes = toggles.filter(({ input, original }) => input.checked !== original);
          if (changes.length) return commit(dashboard.id, {
            visible: Object.fromEntries(changes.map(({ input }) => [input.value, input.checked])),
          });
        });
        syncControls(root, doc, dashboard, signal);
        if (cards.length > 1) {
          for (const item of cards.slice(1)) {
            const label = `${item.module?.name || item.id}${item.node === "local" ? "" : ` (${item.node})`}`;
            button(root, `Move ${label} first · ${profile}`, () => {
              const moved = [item, ...cards.filter(card => card !== item)].map(card => card.key);
              return commit(dashboard.id, { profile, layout: { order: moved } });
            });
          }
        }
      }
    }
    if (tab === "Build review") {
      const builds = buildWorkshop(hub, node.id);
      const [options, jobs] = await Promise.all([builds.options(signal), builds.list(signal)]);
      if (active !== generation) return;
      buildRequest(builds, options, signal);
      for (const job of jobs) {
        const root = article(job.module_id || job.kind, job.status);
        if (job.error) add(root, "p", `${job.installed ? "Installed, check backend: " : ""}${job.error}`);
        if (!options || job.installed || !["review", "interrupted", "failed"].includes(job.status)) continue;
        const preview = add(root, "section", "");
        button(root, "Review changes", async () => {
          preview.replaceChildren();
          const { data, apply } = await builds.compare(job, signal);
          if (active !== generation) return;
          const { comparison } = data;
          if (comparison.truncated || comparison.files?.some(file => file.omitted)) {
            add(preview, "p", `Some content was omitted. Inspect ${job.workspace} on ${node.name}.`);
          }
          add(preview, "pre", JSON.stringify(data, null, 2));
          if (apply) button(preview, "Apply reviewed build", async () => {
            if (!confirm(`Install ${job.module_id} on ${node.name} (${node.id})? Existing grants may still apply.`)) return;
            try { await apply(); }
            finally { if (!signal.aborted) await show(tab); }
          });
        });
      }
      if (!jobs.length) {
        line.textContent = `No build review jobs on ${node.name}.`;
        return;
      }
    }
    line.textContent = tab === "Dashboards" ? "Dashboards · All machines"
      : main.children.length ? `${tab} · ${node.name}` : `No ${tab.toLowerCase()} on ${node.name}.`;
  } catch (error) {
    if (active !== generation) return;
    line.textContent = `${node.name}: ${error.message}`;
    button(main, "Retry", () => show(tab, dashboardId, undefined, pageId));
  }
}
async function start() {
  const session = await hub.connect();
  if (session.phase === "reconnecting") throw new Error("Cannot reach the hub. Check your connection.");
  if (session.phase !== "authorized") return;
  info = await hub.describe();
  preferences = createPreferences({ product: "io.orqella.examples.atlas", hub: info.config.machine_id, area: "session" });
  palette = themeCatalog(info);
  const themes = themeAdmin(hub);
  stopWatching = themes.watch(() => palette, async signal => {
    const next = await themes.catalog(signal);
    await reloadTheme(document.querySelector("#palette"), signal);
    palette = next;
    const theme = activeTheme();
    document.documentElement.style.colorScheme = theme.color_scheme;
    for (const view of views) view.update({ theme });
  });
  nodes = machineLabels(await hub.nodes());
  for (const entry of nodes) add(machine, "option", `${entry.name} · ${entry.id}`).value = entry.id;
  machine.disabled = false;
  for (const tab of ["Cards", "Modules", "Software", "Dashboards", "Build review"]) button(nav, tab, () => show(tab));
  let selecting;
  machine.onchange = async () => {
    selecting?.abort();
    const destination = nodes.find(entry => entry.id === machine.value);
    if (!destination) return;
    let prepared;
    if (!destination.local) {
      const attempt = selecting = new AbortController();
      const signal = AbortSignal.any([attempt.signal, pending.signal]);
      // Keep the old view alive for cancellation, but never let a quick
      // navigation abort verification and run against the previous machine.
      nav.inert = main.inert = true;
      const notice = document.createElement("div");
      main.before(notice);
      add(notice, "span", `Checking ${destination.name} · ${destination.id}… `).role = "status";
      button(notice, "Cancel switch", () => attempt.abort());
      try {
        if (await ensureOnline(destination.id, signal) === null || signal.aborted) return;
        prepared = (await selection.select(destination.id, signal)).modules;
        signal.throwIfAborted();
      } catch (error) {
        if (!signal.aborted) line.textContent = error.message;
        return;
      } finally {
        if (notice.contains(document.activeElement)) machine.focus();
        notice.remove();
        if (selecting === attempt) {
          nav.inert = main.inert = false;
          machine.value = node.id;
          selecting = undefined;
        }
      }
    }
    machine.value = destination.id;
    node = destination;
    if (!activePage && nav.querySelector('[aria-pressed="true"]')?.textContent === "Dashboards") {
      modules = prepared || [];
      return;
    }
    return show("Cards", undefined, prepared, activePage);
  };
  const url = new URL(location.href);
  const requested = url.searchParams.get("module");
  if (url.searchParams.has("module")) {
    url.searchParams.delete("module");
    history.replaceState(history.state, "", url);
  }
  machine.value = "local";
  node = nodes.find(entry => entry.id === "local");
  shellReady();
  watchShell(hub, info, notice => {
    const panel = document.querySelector("aside");
    panel.replaceChildren();
    panel.hidden = !notice;
    if (!notice) return;
    const text = add(panel, "span", `Next dashboard: ${notice.label}`);
    button(panel, "Reload", async () => {
      if (!confirm(`Reload to open ${notice.label}?\nUnsaved work in this tab may be lost.`)) return;
      if (!await notice.reload()) text.textContent = `Could not verify ${notice.label}. Check the hub connection and try again.`;
    });
    button(panel, "Later", notice.later);
  });
  let saved;
  try { saved = JSON.parse(preferences.getItem("page")); } catch { rememberPage(); }
  if (requested === null && saved && typeof saved.module === "string" &&
      typeof saved.node === "string" && ["private", "root", "app"].includes(saved.kind)) {
    const destination = nodes.find(item => item.id === saved.node);
    if (!destination || destination.access_denied) {
      node = destination ?? { name: saved.node, id: saved.node };
      return peerEnded(destination ? "denied" : "removed");
    }
    node = destination;
    machine.value = node.id;
    if (saved.kind === "root") return show("Cards", undefined, undefined, saved.module);
    pending = new AbortController();
    line.textContent = saved.kind === "app" ? "Application closed" : "The private page wasn’t saved";
    const root = article(line.textContent, `${node.name} · ${saved.module}`);
    button(root, "Reopen module", async () => {
      const { signal } = pending;
      if (!node.local && await ensureOnline(node.id, signal) === null) return;
      const { modules: inventory } = await selection.select(node.id, signal);
      signal.throwIfAborted();
      const page = inventory.find(item => item.id === saved.module && item.enabled && item.has_page);
      if (!page) throw new Error("Module page unavailable on this machine.");
      modules = inventory;
      draw(page, "page", true);
      line.textContent = `${node.name} · ${page.name}`;
    });
    button(root, "Home", () => show("Cards")).focus();
    return;
  }
  await show("Cards", undefined, undefined, requested);
}
window.addEventListener("pagehide", () => { hub.close(); preferences?.close(); fullscreen.dispose(); }, { once: true });
window.addEventListener("pageshow", event => { if (event.persisted) location.reload(); });
function resume() {
  if (!document.hidden && ["authorized", "reconnecting"].includes(hub.state.phase)) hub.check();
}
window.addEventListener("focus", resume);
window.addEventListener("online", resume);
document.addEventListener("visibilitychange", resume);
start().catch(error => {
  if (!["authorized", "reconnecting"].includes(hub.state.phase)) return;
  line.textContent = error.message;
  button(main, "Retry", () => location.reload());
  shellReady();
});
