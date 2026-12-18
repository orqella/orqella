import { createSession } from "./kit.js";
import { mount, createMicrophone, createFullscreen } from "./surfaces.js";

const status = document.querySelector("aside");
const retry = status.querySelector("button");
// The bridge supplies one cookie-protected origin, with opaque module
// frames. It has no wildcard bootstrap listener or service worker.
const hub = createSession({ adapter: { version: 1, client: /Android/.test(navigator.userAgent) ? "android" : "ios" } });
let view;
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
  const { node: id, module: key } = info.page;
  const node = (await hub.nodes()).find(n => n.id === id && n.online && !n.access_denied);
  if (!node) return closed();
  const [module] = await hub.target(id).modules();
  if (!module?.enabled || !module.has_page || module.id !== key) return closed();
  document.title = module.name;
  const fullscreen = createFullscreen();
  view = mount(document.querySelector("main"), {
    hub, module, node, theme: info.theme, microphone: createMicrophone(),
    handlers: {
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
window.addEventListener("pagehide", () => hub.close());
window.addEventListener("pageshow", e => { if (e.persisted) closed(); });
document.addEventListener("visibilitychange", () => { if (!document.hidden && view) void hub.check(); });
start().catch(closed);
