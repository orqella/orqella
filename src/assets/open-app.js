import { createSession } from "./session.js";

const message = document.querySelector("[role=status]");
const retry = document.querySelector("button");
// A bookmarked app fragment belongs to the app, never to session bootstrap.
const fragment = location.hash;
history.replaceState(null, "", location.pathname + location.search);
const hub = createSession();
let waiting = false;

async function resume() {
  waiting = false;
  retry.hidden = true;
  try {
    const encoded = new URLSearchParams(location.search).get("to");
    const bytes = Uint8Array.from(atob(encoded.replaceAll("-", "+").replaceAll("_", "/")), c => c.charCodeAt(0));
    const { host, mount, node, path, query } = JSON.parse(new TextDecoder().decode(bytes));
    if (!path.startsWith("/") || path.startsWith("//") || /[\\?#]/.test(path) ||
        typeof query !== "string" || new URLSearchParams(query).has("__orqella_access")) throw new Error();
    const session = await hub.connect();
    if (session.code === "reconnect_required") {
      history.replaceState(null, "", location.pathname + location.search + fragment);
      location.reload();
      return;
    }
    if (session.phase !== "authorized") {
      message.textContent = "Run orqella open on this machine to unlock the dashboard, then return to this tab.";
      waiting = true;
      retry.hidden = false;
      return;
    }
    const { origin, code } = await hub.request("/api/v1/apps/access", {
      method: "POST", body: { host, mount, node },
    });
    const url = new URL(path, origin);
    if (url.origin !== origin || url.hostname !== host || url.pathname !== path) throw new Error();
    url.search = `?__orqella_access=${code}${query ? "&" + query : ""}`;
    url.hash = fragment;
    message.textContent = "Opening application…";
    location.replace(url);
  } catch {
    message.textContent = "Could not open this link. Check the application and machine in Orqella.";
    retry.hidden = false;
  }
}
retry.onclick = resume;
window.addEventListener("focus", () => { if (waiting) resume(); });
resume();
