// Installed test host for the two sample pages in the public runner. The
// daemon chooser handles sign-in before it serves this privileged document.
import { isolatedProbe } from "./isolated.js";

async function start() {
  const adapter = window.OrqellaClient ?? { version: 1, client: "browser" };
  const { product } = window.OrqellaShell.descriptor;
  if (product.id !== "org.example.wire-check" || adapter.version !== product.adapter ||
      !product.clients.includes(adapter.client)) return "Unsupported client.";
  for (const link of document.links) link.href = adapter.documentUrl?.(link.pathname) ?? link.pathname;
  // The test broker only knows the disposable fleet's origin suffix.
  if (adapter.client !== "browser" && (adapter.moduleOriginSuffix !== ".modules.orqella.localhost" ||
      typeof adapter.registerFrame !== "function")) return "Module isolation unavailable.";

  const options = { cache: "no-store", redirect: "error", credentials: "same-origin" };
  const response = await fetch("/__orqella/session", options);
  if (!response.ok) return "Cannot verify sign-in.";
  const session = await response.json();
  if (!session.privileged || session.dashboard === false ||
      !/^[a-f0-9]{64}$/.test(session.session_revision)) return "Sign in again.";
  async function request(path, init = {}) {
    const result = await fetch(path, {
      ...options, ...init,
      headers: { "X-Orqella": "1", "X-Orqella-Session-Revision": session.session_revision,
        "Content-Type": "application/json" },
    });
    if (!result.ok) throw new Error("Request failed");
    return result.json();
  }
  const { api, platform } = await request("/api/v1/info");
  if (api.current !== "1.1" || platform.adapter !== product.adapter ||
      !product.profiles.every(profile => platform.profiles.includes(profile))) return "Incompatible hub.";
  const nodes = await request("/api/v1/nodes");
  const client = ["android", "ios"].includes(adapter.client) ? "mobile" : adapter.client;
  const registerFrame = options => adapter.registerFrame?.(options);
  for (const target of ["local", "peer"]) {
    const machines = nodes.filter(node => node.id === target);
    if (machines.length !== 1) return "Missing test machine.";
    const base = `/api/v1/nodes/${target}`;
    const { node, state, support } = await request(`${base}/capabilities`);
    if (node !== target || state !== "known" || support.api !== "1.1" ||
        support.sdk !== product.sdk || support.broker !== product.broker ||
        !support.features.includes("modules.rpc")) return "Incompatible test machine.";
    const samples = (await request(`${base}/modules`)).filter(item => item.id === "sample");
    if (samples.length !== 1 || !samples[0].enabled || !samples[0].instance_id) return "Missing sample.";
    const { id, name, version, api_version, description, node_scope, permissions,
      granted_permissions, pending_permissions } = samples[0];
    isolatedProbe({ client, registerFrame }, machines[0], samples[0], request, {
      id, name, version, api_version, description, node_scope, permissions, granted_permissions,
      pending_permissions, ...(target === "peer" && { remote_node: target }),
    });
  }
  return "Test pages mounted.";
}

document.querySelector("output").textContent = await start().catch(() => "Check the test hubs or open recovery.");
window.dispatchEvent(new Event("orqella:shell-ready"));
