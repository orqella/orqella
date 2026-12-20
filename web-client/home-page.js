import { createSession } from "./kit.js";
import { mount, createMicrophone, createFullscreen, openExternal } from "./surfaces.js";

const status = document.querySelector("aside");
const retry = status.querySelector("button");
// iOS can pan the layout viewport as well as resize the visible area
// when focusing an input in the sandbox. Leave pinch zoom to the browser.
const viewport = window.visualViewport;
function fitPage() {
  if (!viewport || viewport.scale !== 1 || !viewport.height || !viewport.width) return;
  Object.assign(document.body.style, {
    top: `${viewport.offsetTop}px`, left: `${viewport.offsetLeft}px`,
    width: `${viewport.width}px`, height: `${viewport.height}px`,
  });
}
function resync() {
  requestAnimationFrame(fitPage);
  setTimeout(fitPage, 350);
}
viewport?.addEventListener("resize", fitPage);
viewport?.addEventListener("scroll", fitPage);
window.addEventListener("orientationchange", resync);
window.addEventListener("pageshow", resync);
fitPage();
// Sandboxed frames have opaque origins; their own subresources cannot
// depend on the top-level document's worker or cookie.
const adapter = { version: 1, client: /Android/.test(navigator.userAgent) ? "android" : "ios" };
const { assets, hub: direct } = document.documentElement.dataset;
let { endpoint } = document.documentElement.dataset;
let instanceView, sessionRevision;
const linked = endpoint && /^[a-f0-9]{32}$/.test(assets);
adapter.documentUrl = path => (linked ? endpoint : "") + path.replace(/^(\/(?:n\/[\w.-]+\/)?m\/[\w.-]+\/)/,
  `$1${linked ? `~oq-link-${assets}/` : ""}${instanceView ? `~oq-view-${instanceView}/` : ""}`);
const hub = createSession({ adapter, async transport(path, options) {
  if (instanceView && path.startsWith("/api/")) {
    options.headers["X-Orqella-View"] = instanceView;
    sessionRevision = options.headers["X-Orqella-Session-Revision"];
  }
  const response = await fetch(path, options);
  if (endpoint && response.ok && ["/api/v1/home-dashboard", "/api/v1/home-instances"].includes(path)) {
    const selected = response.headers.get("X-Orqella-Frame-Endpoint");
    // The worker supplies only the original hub or the local bridge. CSP
    // restricts frames to these same two origins.
    if (selected && (selected === location.origin || selected === direct)) endpoint = selected;
  }
  return response;
} });
let view;
const dialog = document.querySelector("dialog");
function external({ url }, { signal }, frame = view.frame) {
  if (dialog.open) throw new Error("Dismiss the previous link first.");
  return openExternal(url, { signal, frame, offer(prompt) {
    const open = dialog.querySelector("#open");
    const dismiss = dialog.querySelector("#dismiss");
    const error = dialog.querySelector("[role=alert]");
    dialog.querySelector("#destination").textContent = `Open ${prompt.host} in your browser?`;
    error.hidden = true;
    open.onclick = () => { if (!prompt.open()) error.hidden = false; };
    dismiss.onclick = dialog.oncancel = prompt.dismiss;
    dialog.showModal();
    return () => {
      open.onclick = dismiss.onclick = dialog.oncancel = null;
      dialog.close();
    };
  } });
}
function message(text, allowRetry = false) {
  status.hidden = !text;
  status.querySelector("span").textContent = text;
  retry.hidden = !allowRetry;
}
retry.onclick = () => {
  if (!view || confirm("Reopen the page? Copy any unsaved work first.")) location.reload();
};
const closed = () => message("Page unavailable. Check the machine, unlock Orqella and reopen the module.", true);
async function start() {
  if ((await hub.connect()).phase !== "authorized") return closed();
  const info = await hub.describe();
  if (info.group) {
    const { openGroup } = await import("./group.js");
    view = await openGroup(hub, info, message, external, token => { instanceView = token; });
    return;
  }
  if (info.board) {
    const { openBoard } = await import("./board.js");
    view = await openBoard(hub, info.theme, message, external);
    return;
  }
  const { node: id, module: key } = info.page;
  const node = (await hub.nodes()).find(n => n.id === id && n.online && !n.access_denied);
  if (!node) return closed();
  const [module] = await hub.target(id).modules();
  if (!module?.enabled || !module.has_page || module.id !== key) return closed();
  document.title = module.name;
  const fullscreen = createFullscreen();
  view = mount(document.querySelector("main"), {
    hub, module, node, theme: info.theme, microphone: createMicrophone(), standalone: true,
    handlers: {
      "external.open": external,
      "shell.fullscreen": fullscreen.request,
      "module.open"({ path }) {
        setTimeout(() => { if (view.frame.isConnected) view.navigate(path); }, 0);
        return { ok: true };
      },
    },
    onEvent({ type }) {
      if (type === "ready" || type === "resumed") message("");
      if (type === "paused") message("Connection interrupted. Module access paused.", true);
      if (["error", "timeout", "closed", "replaced", "unavailable"].includes(type)) closed();
    },
  });
}
window.addEventListener("pagehide", () => {
  if (instanceView && sessionRevision) {
    void fetch("/api/v1/home-instances", { method: "DELETE", keepalive: true, redirect: "error",
      headers: { "X-Orqella": "1", "X-Orqella-View": instanceView, "X-Orqella-Session-Revision": sessionRevision },
    }).catch(() => {});
  }
  hub.close();
});
window.addEventListener("pageshow", e => { if (e.persisted) closed(); });
document.addEventListener("visibilitychange", () => { if (!document.hidden && view) void hub.check(); });
start().catch(closed);
