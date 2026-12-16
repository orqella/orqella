// Test-only parent, intentionally independent of the kit and official UI.
const statusLine = document.querySelector("output");
async function request(path, init = {}) {
  const response = await fetch(path, {
    headers: { "X-Orqella": "1", "Content-Type": "application/json" }, ...init,
  });
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  return response.json();
}

export function publicModule(module, target) {
  const { id, name, version, api_version, description, node_scope, permissions, granted_permissions, pending_permissions } = module;
  return { id, name, version, api_version, description, node_scope, permissions, granted_permissions, pending_permissions,
    ...(target !== "local" && { remote_node: target }) };
}

function mount(target, machine, surface, module) {
  const nonce = crypto.randomUUID();
  const frame = document.createElement("iframe");
  const prefix = target === "local" ? "" : `/n/${target}`;
  frame.title = `${target}-${surface}`;
  frame.sandbox = "allow-scripts";
  frame.src = `${prefix}/m/sample/${surface === "page" ? "" : surface}#__orqella_frame=${nonce}`;
  const button = document.createElement("button");
  button.textContent = frame.title;
  button.disabled = true;
  function announce(event) {
    if (event.source !== frame.contentWindow || event.origin !== "null" ||
        event.data?.type !== "orqella:frame-ready" || event.data.nonce !== nonce) return;
    window.removeEventListener("message", announce);
    button.disabled = false;
    button.onclick = () => {
      button.disabled = true;
      const { port1, port2 } = new MessageChannel();
      port1.onmessage = async ({ data }) => {
        if (data?.type !== "orqella:request" || data.nonce !== nonce || data.method !== "module.info") return;
        try {
          const { result } = await request(`/api/v1/nodes/${target}/modules/sample/rpc`, {
            method: "POST", body: JSON.stringify({ method: data.method, params: {} }),
          });
          port1.postMessage({ type: "orqella:response", id: data.id, ok: true, result });
        } catch {
          port1.postMessage({ type: "orqella:response", id: data.id, ok: false, error: "RPC failed" });
        }
      };
      frame.contentWindow.postMessage({ type: "orqella:init" }, "*", [port2]);
      const node = { id: "local", name: machine.name, online: machine.online };
      port1.postMessage({ type: "orqella:context", context: {
        module: publicModule(module, target), surface, node, nodes: [node],
        client: "browser", config: module.config, origin: location.origin, theme: "dark", theme_id: "nocturne", ws_token: "",
      } });
      window.addEventListener("pagehide", () => port1.close(), { once: true });
    };
  }
  window.addEventListener("message", announce);
  document.body.append(button, frame);
}

async function start() {
  const proof = new URLSearchParams(location.hash.slice(1)).get("orqella_bootstrap");
  history.replaceState(null, "", location.pathname + location.search);
  const adapter = window.OrqellaClient ?? { version: 1, client: "browser" };
  if (adapter.version !== 1 || !["browser", "desktop", "android", "ios", "connect"].includes(adapter.client)) return "adapter";
  if (proof) await request("/__orqella/bootstrap", { method: "POST", headers: { "X-Orqella-Bootstrap": proof } });
  const session = await request("/__orqella/session");
  if (!session.privileged || session.dashboard === false) return "locked";
  const info = await request("/api/v1/info");
  if (info.api.current !== "1.1") return "incompatible";
  const nodes = await request("/api/v1/nodes");
  const isolated = new URLSearchParams(location.search).has("isolated");
  if (isolated && (info.platform.local.broker !== 1 || info.platform.local.sdk !== 1)) return "incompatible";
  for (const target of ["local", "peer"]) {
    const inventory = await request(`/api/v1/nodes/${target}/modules`);
    const module = inventory.find(entry => entry.id === "sample");
    if (!module?.enabled) return `missing ${target}`;
    const node = nodes.find(n => n.id === target);
    if (isolated) {
      const { isolatedProbe } = await import("./isolated.js");
      isolatedProbe(adapter, node, module, request, publicModule(module, target));
    } else {
      for (const surface of ["page", "overview", "settings"]) mount(target, node, surface, module);
    }
  }
  return "mounted";
}
start().then(state => {
  statusLine.textContent = state;
  window.dispatchEvent(new Event("orqella:shell-ready"));
}, error => { statusLine.textContent = error.message; });
