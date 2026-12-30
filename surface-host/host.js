import { createSession, shellReady } from "./kit.js";
import { readDestination, destinationPath } from "./destinations.js";
import { mount, createMicrophone, createFullscreen, createDownload, createInstanceHost, openExternal } from "./surfaces.js";
import { createBoard } from "./board.js";
import { createApp } from "./app.js";
import { createServices } from "./services.js";

// Private, single-use launch envelopes never survive in history or storage.
function takeEntry(key) {
  const fragment = new URLSearchParams(location.hash.slice(1));
  const entry = fragment.get(key);
  if (entry !== null) {
    fragment.delete(key);
    history.replaceState(null, "", location.pathname + location.search + (fragment.size ? `#${fragment}` : ""));
  }
  return entry;
}
let appEntry = takeEntry("orqella_launch");
let moduleEntry = takeEntry("orqella_module_launch");
let modulePath = "/", moduleBinding, moduleLaunchFailed = false;

const main = document.querySelector("main");
const status = document.querySelector("#status");
const notice = document.querySelector("aside");
const retry = document.querySelector("#retry");
const dialog = document.querySelector("dialog");
const microphone = createMicrophone();
const fullscreen = createFullscreen();
let view, board, app, services, destination, starting = false, ended = false, launchExpiry, retireOffer;

function message(text, action = "") {
  notice.hidden = !text;
  status.textContent = text;
  retry.textContent = action;
  retry.hidden = !action;
}
function closeView() {
  app?.dispose();
  app = undefined;
  appEntry = undefined;
  moduleEntry = undefined;
  modulePath = "/";
  moduleBinding = undefined;
  retireOffer?.();
  clearTimeout(launchExpiry);
  document.querySelector("#appLaunch").hidden = true;
  document.querySelector("#appLaunch").removeAttribute("href");
  board?.dispose();
  board = undefined;
  view?.dispose();
  view = undefined;
  main.replaceChildren();
  microphone.cancelAll();
}

function offer(title, url, signal) {
  signal?.throwIfAborted();
  retireOffer?.();
  const link = document.querySelector("#appLaunch");
  link.textContent = title; link.href = url; link.hidden = false;
  const clear = () => {
    clearTimeout(launchExpiry);
    signal?.removeEventListener("abort", clear);
    link.hidden = true; link.removeAttribute("href");
  };
  retireOffer = clear;
  signal?.addEventListener("abort", clear, { once: true });
  launchExpiry = setTimeout(clear, 30000);
}

async function offerApp(payload, { signal }) {
  const info = await hub.describe();
  const machine = payload.node === "local" ? info.config.machine_id : payload.node;
  const descriptor = { version: 1, hub: info.config.machine_id, kind: "app", node: payload.node, machine, mount: payload.mount };
  const path = destinationPath(descriptor);
  const prepared = await hub.request("/api/v1/apps/entry", {
    method: "POST", body: { node: payload.node, machine, mount: payload.mount,
      path: payload.path_template ?? payload.path ?? "", handoff: payload.handoff || "" }, signal,
  });
  if (!/^[a-f0-9]{32}$/.test(prepared.code)) throw new Error("Could not prepare app entry.");
  offer(`Open ${payload.title || payload.mount}`, `${path}#orqella_launch=${prepared.code}`, signal);
  return { ok: true };
}

window.addEventListener("hashchange", () => {
  const appCode = takeEntry("orqella_launch");
  const moduleCode = takeEntry("orqella_module_launch");
  const entry = appCode ?? moduleCode;
  if (entry === null || ended) return;
  if (!/^[a-f0-9]{32}$/.test(entry)) return;
  // A fragment-only navigation must not replace an existing unsaved document.
  offer("Open new app view", location.pathname + location.search +
    `#${appCode !== null ? "orqella_launch" : "orqella_module_launch"}=${entry}`);
});
const hub = createSession({
  transport(path, options) {
    // Bind initial inventory and every permission/continuity refresh to the
    // same bookmark identity. A reconnect never adopts a replacement machine.
    if (destination?.kind === "board") {
      const url = new URL(path, location.origin);
      const match = url.pathname.match(/^\/api\/v1\/nodes\/([^/]+)\/(?:modules|module-access)$/);
      if (match) {
        const node = decodeURIComponent(match[1]);
        url.searchParams.set("expected_machine", node === "local" ? destination.hub : node);
        path = url.pathname + url.search;
      }
    } else if (destination?.kind === "module") {
      const root = `/api/v1/nodes/${encodeURIComponent(destination.node)}`;
      const url = new URL(path, location.origin);
      if ([`${root}/modules`, `${root}/module-access`].includes(url.pathname)) {
        url.searchParams.set("expected_machine", destination.machine);
        path = url.pathname + url.search;
      }
    }
    return fetch(path, options);
  },
  onState({ phase, code }) {
    if (phase === "reconnecting") message("Connection interrupted. Your app is paused.", "Check connection");
    if (["locked", "incompatible"].includes(phase)) {
      closeView();
      document.title = "App unavailable · Orqella";
      document.querySelector("h1").textContent = "App unavailable";
      message(code === "dashboard_disabled" ? "App hosting is disabled on this hub."
        : phase === "incompatible" ? "This client needs an update before opening the app."
        : "Sign in to this hub to open the app. On this computer, use Orqella’s local sign-in.", "Try again");
    }
  },
});

function external({ url }, { signal }, frame = view?.frame) {
  if (document.querySelector("dialog[open]")) throw new Error("Dismiss the previous link first.");
  return openExternal(url, {
    signal, frame, adapter: hub.adapter,
    offer(prompt) {
      const open = dialog.querySelector("#externalOpen");
      const cancel = dialog.querySelector("#externalCancel");
      const error = dialog.querySelector("[role=alert]");
      dialog.querySelector("#destination").textContent = `Open ${prompt.host} in your browser?`;
      error.hidden = true;
      open.onclick = () => { if (!prompt.open()) error.hidden = false; };
      cancel.onclick = dialog.oncancel = prompt.dismiss;
      dialog.showModal();
      return () => {
        open.onclick = cancel.onclick = dialog.oncancel = null;
        dialog.close();
      };
    },
  });
}

async function start() {
  if (starting || ended || view || board || app || moduleLaunchFailed) return;
  starting = true;
  try {
    // connect consumes one-time bootstrap fragments before parsing bookmarks.
    if ((await hub.connect()).phase !== "authorized" || ended) return;
    destination = readDestination(location.href);
    // Land one surface at a time. Do not advertise views.destinations.v1 until
    // board and forwarded-app entry plus host services are complete.
    if (!["module", "board", "app"].includes(destination.kind)) {
      message("This destination is not supported by the built-in host yet.");
      return;
    }
    const info = await hub.describe();
    if (destination.hub !== info.config.machine_id) {
      message("This bookmark belongs to a different hub. Open it on the original computer.");
      return;
    }
    if (ended || hub.state.phase !== "authorized") return;
    services = createServices({ hub, destination, offer, offerApp, external });
    if (destination.kind === "app") {
      const entry = appEntry;
      appEntry = undefined;
      app = createApp({ root: main, hub, info, destination, entry, message, ready: shellReady });
      await app.start();
      return;
    }
    if (destination.kind === "board") {
      board = createBoard({
        root: main, hub, id: destination.board, message, ready: shellReady,
        mountCard(container, { node, module, surface, path, open, event }) {
          let cardView;
          cardView = mount(container, {
            hub, node, module, surface, path, standalone: true, microphone,
            theme: { ...info.themes.find(theme => theme.id === info.config.theme), stamp: info.theme_stamp },
            handlers: {
              ...services,
              instances: createInstanceHost(hub.request, services["modules.open"]),
              "app.open": offerApp,
              "external.open": (request, context) => external(request, context, cardView?.frame),
              "shell.fullscreen": fullscreen.request,
              download: createDownload(),
              "module.open"({ path }, context) {
                if (!module.has_page) throw new Error("This card has no page.");
                if (surface === "page") return services["module.open"]({ path }, context);
                setTimeout(() => { if (cardView?.frame.isConnected) open(path); }, 0);
                return { ok: true };
              },
            },
            onEvent({ type }) { event(type); },
          });
          return cardView;
        },
      });
      await board.refresh();
      return;
    }
    if (moduleEntry !== null && moduleEntry !== undefined) {
      const code = moduleEntry;
      moduleEntry = undefined;
      try {
        const entry = await hub.request("/api/v1/views/module/entry/consume", {
          method: "POST", body: { code, target: {
            node: destination.node, machine: destination.machine, module: destination.module,
          } },
        });
        modulePath = entry.path;
        moduleBinding = entry.binding;
      } catch {
        moduleLaunchFailed = true;
        message("This launch expired or its destination changed. Get a fresh link from the initiating app.");
        return;
      }
    }
    const [nodes, modules] = await Promise.all([hub.nodes(), hub.target(destination.node).modules()]);
    if (ended || hub.state.phase !== "authorized") return;
    const node = nodes.find(node => node.id === destination.node && !node.access_denied);
    const module = modules.find(module => module.id === destination.module && module.enabled && module.has_page &&
      (destination.node === "local" || module.node_scope !== "hub"));
    if (moduleBinding && (!module || module.instance_id !== moduleBinding.instance ||
        module.version !== moduleBinding.version || module.permission_revision !== moduleBinding.permissions ||
        Object.keys(module.grant_ids || {}).length !== Object.keys(moduleBinding.grants).length ||
        Object.entries(moduleBinding.grants).some(([name, id]) => module.grant_ids?.[name] !== id) ||
        (module.resume_id ?? null) !== moduleBinding.resume)) {
      moduleLaunchFailed = true;
      message("This launch destination changed. Get a fresh link from the initiating app.");
      return;
    }
    if (!node || !module) {
      message("This app is unavailable on this computer. Check its installation and access.", "Try again");
      return;
    }
    document.title = `${module.name} · Orqella`;
    document.querySelector("h1").textContent = `${module.name} · ${node.name}`;
    view = mount(main, {
      hub, module, node, path: modulePath, standalone: true, microphone,
      theme: { ...info.themes.find(theme => theme.id === info.config.theme), stamp: info.theme_stamp },
      handlers: {
        ...services,
        instances: createInstanceHost(hub.request, services["modules.open"]),
        "app.open": offerApp,
        "external.open": external,
        "shell.fullscreen": fullscreen.request,
        download: createDownload(),
      },
      onEvent({ type }) {
        if (["ready", "resumed"].includes(type)) { message(""); shellReady(); }
        if (type === "paused") message("Connection interrupted. Your app is paused.", "Check connection");
        if (type === "replaced") message("The app was updated. Copy any unsaved work before reopening.", "Reopen app");
        if (["error", "timeout"].includes(type)) message("The app could not finish opening.", "Reopen app");
        if (["closed", "unavailable"].includes(type)) message("This app is no longer available. Check its installation and access.", "Reopen app");
      },
    });
  } catch (error) {
    if (!ended && hub.state.phase === "authorized") message(error.code === "destination_unverified"
      ? "Cannot verify the bookmarked computer. Check its identity and connection."
      : "Could not open this destination. Check the bookmark and connection.", "Try again");
  } finally {
    starting = false;
  }
}
retry.onclick = async () => {
  if (app) { await hub.check(); await app?.check(); return; }
  if (board) { await hub.check(); await board?.refresh(); return; }
  if (view && retry.textContent === "Check connection") {
    await hub.check();
    return;
  }
  if (!view || confirm("Reopen the app? Copy any unsaved work first.")) {
    // A fresh document is required after terminal authorization loss.
    if (ended || hub.state.phase === "locked") location.reload();
    else { if (view) closeView(); void start(); }
  }
};
document.addEventListener("visibilitychange", () => {
  if (!document.hidden && !ended) {
    if (app) void hub.check().then(() => app?.check());
    else if (board) void hub.check().then(() => board?.refresh());
    else if (view) void hub.check();
    else void start();
  }
});
window.addEventListener("pagehide", () => {
  ended = true;
  closeView();
  fullscreen.dispose();
  hub.close();
});
window.addEventListener("pageshow", event => {
  if (event.persisted) message("This app view was closed. Reopen it to reconnect.", "Reopen app");
});
void start();
