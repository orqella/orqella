import { createSession, shellReady } from "./kit.js";
import { readDestination } from "./destinations.js";
import { mount, createMicrophone, createFullscreen, createDownload, openExternal } from "./surfaces.js";
import { createBoard } from "./board.js";

const main = document.querySelector("main");
const status = document.querySelector("#status");
const notice = document.querySelector("aside");
const retry = document.querySelector("#retry");
const dialog = document.querySelector("dialog");
const microphone = createMicrophone();
const fullscreen = createFullscreen();
let view, board, destination, starting = false, ended = false;

function message(text, action = "") {
  notice.hidden = !text;
  status.textContent = text;
  retry.textContent = action;
  retry.hidden = !action;
}
function closeView() {
  board?.dispose();
  board = undefined;
  view?.dispose();
  view = undefined;
  main.replaceChildren();
  microphone.cancelAll();
}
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
  if (dialog.open) throw new Error("Dismiss the previous link first.");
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
  if (starting || ended || view || board) return;
  starting = true;
  try {
    // connect consumes one-time bootstrap fragments before parsing bookmarks.
    if ((await hub.connect()).phase !== "authorized" || ended) return;
    destination = readDestination(location.href);
    // Land one surface at a time. Do not advertise views.destinations.v1 until
    // board and forwarded-app entry plus host services are complete.
    if (!["module", "board"].includes(destination.kind)) {
      message("This destination is not supported by the built-in host yet.");
      return;
    }
    const info = await hub.describe();
    if (destination.hub !== info.config.machine_id) {
      message("This bookmark belongs to a different hub. Open it on the original computer.");
      return;
    }
    if (ended || hub.state.phase !== "authorized") return;
    if (destination.kind === "board") {
      board = createBoard({
        root: main, hub, id: destination.board, message, ready: shellReady,
        mountCard(container, { node, module, surface, path, open, event }) {
          let cardView;
          cardView = mount(container, {
            hub, node, module, surface, path, standalone: true, microphone,
            theme: { ...info.themes.find(theme => theme.id === info.config.theme), stamp: info.theme_stamp },
            handlers: {
              "external.open": (request, context) => external(request, context, cardView?.frame),
              "shell.fullscreen": fullscreen.request,
              download: createDownload(),
              "module.open"({ path }) {
                if (!module.has_page) throw new Error("This card has no page.");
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
    const [nodes, modules] = await Promise.all([hub.nodes(), hub.target(destination.node).modules()]);
    if (ended || hub.state.phase !== "authorized") return;
    const node = nodes.find(node => node.id === destination.node && !node.access_denied);
    const module = modules.find(module => module.id === destination.module && module.enabled && module.has_page &&
      (destination.node === "local" || module.node_scope !== "hub"));
    if (!node || !module) {
      message("This app is unavailable on this computer. Check its installation and access.", "Try again");
      return;
    }
    document.title = `${module.name} · Orqella`;
    document.querySelector("h1").textContent = `${module.name} · ${node.name}`;
    view = mount(main, {
      hub, module, node, standalone: true, microphone,
      theme: { ...info.themes.find(theme => theme.id === info.config.theme), stamp: info.theme_stamp },
      handlers: {
        "external.open": external,
        "shell.fullscreen": fullscreen.request,
        download: createDownload(),
        "module.open"({ path }) {
          const current = view;
          setTimeout(() => { if (view === current) current?.navigate(path); }, 0);
          return { ok: true };
        },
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
  if (board) { await hub.check(); await board?.refresh(); return; }
  if (view && retry.textContent === "Check connection") {
    await hub.check();
    return;
  }
  if (!view || confirm("Reopen the app? Copy any unsaved work first.")) {
    // A fresh document is required after terminal authorization loss.
    if (ended || hub.state.phase === "locked") location.reload();
    else { closeView(); void start(); }
  }
};
document.addEventListener("visibilitychange", () => {
  if (!document.hidden && !ended) {
    if (board) void hub.check().then(() => board?.refresh());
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
