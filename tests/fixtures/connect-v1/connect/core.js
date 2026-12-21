// Pure helpers for the Tailscale browser spike. Kept free of DOM and WASM so
// they can be tested with `node --test`.

export const TAILNET_STATES = [
  "NoState",
  "InUseOtherUser",
  "NeedsLogin",
  "NeedsMachineAuth",
  "Stopped",
  "Starting",
  "Running",
];

export function normalizeHubUrl(value, { allowHttp = false } = {}) {
  const text = String(value || "").trim();
  if (!text) throw new Error("a hub URL is required");
  let url;
  try {
    url = new URL(text);
  } catch {
    throw new Error("the hub URL is not valid");
  }
  if (!["http:", "https:"].includes(url.protocol)) {
    throw new Error("the hub URL must use http or https");
  }
  if (url.username || url.password) {
    throw new Error("the hub URL must not contain credentials");
  }
  if (!url.hostname) throw new Error("the hub URL has no host");
  if (url.pathname && url.pathname !== "/") {
    throw new Error("the hub URL must not include a path");
  }
  const hostname = url.hostname.replace(/^\[|\]$/g, "");
  if (url.protocol === "http:" && !allowHttp && !["localhost", "127.0.0.1", "::1"].includes(hostname)) {
    throw new Error("use https for a remote hub");
  }
  url.search = "";
  url.hash = "";
  return url.toString().replace(/\/$/, "");
}

export function stateLabel(state) {
  switch (state) {
    case "Running":
      return "running";
    case "Starting":
      return "starting…";
    case "NeedsLogin":
      return "needs Tailscale login";
    case "NeedsMachineAuth":
      return "waiting for tailnet approval";
    case "Stopped":
      return "stopped";
    case "InUseOtherUser":
      return "in use by another user";
    case "NoState":
    case "":
    case undefined:
      return "not started";
    default:
      return String(state);
  }
}

// A page link can only accompany the named, already verified hub. Keep the
// outer Connect URL and transport credentials out of the inner document.
export function focusIntent(params) {
  const fields = ["hub", "focus", "focusNode", "focusHub"];
  if (!fields.slice(1).some(key => params.has(key))) return null;
  const id = /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,95}$/;
  if (fields.some(key => params.getAll(key).length > 1) || !params.has("hub") ||
      !params.has("focus") || !params.has("focusHub") ||
      fields.slice(1).some(key => params.has(key) && !id.test(params.get(key)))) return { invalid: true };
  try {
    const address = new URL(params.get("hub"));
    if (address.protocol !== "https:" || address.search || address.hash) return { invalid: true };
    const hub = normalizeHubUrl(address.href);
    const query = new URLSearchParams();
    for (const key of fields.slice(1)) if (params.has(key)) query.set(key, params.get(key));
    return { hub, query: query.toString() };
  } catch { return { invalid: true }; }
}

// Rebuild from the connected Serve address and three identifiers. The shell
// never supplies a URL or any of the tab's internal navigation parameters.
export function focusBookmark(origin, connectedHub, target) {
  if (![target?.hub, target?.module, target?.node].every(id => typeof id === "string")) return null;
  const url = new URL("/connect/", origin);
  url.search = new URLSearchParams({ hub: connectedHub, focus: target.module,
    focusNode: target.node, focusHub: target.hub });
  const intent = focusIntent(url.searchParams);
  return intent?.hub === connectedHub ? url.href : null;
}

export function parseNetMap(value) {
  if (!value) return null;
  if (typeof value === "string") {
    try {
      return JSON.parse(value);
    } catch {
      return null;
    }
  }
  return value;
}

export function summarizeNetMap(value) {
  const netMap = parseNetMap(value);
  if (!netMap) return { self: "", peerCount: 0, onlineCount: 0 };
  const selfAddresses = Array.isArray(netMap.self?.addresses) ? netMap.self.addresses : [];
  const peers = Array.isArray(netMap.peers) ? netMap.peers : [];
  return {
    self: netMap.self?.name || selfAddresses[0] || "",
    selfAddress: selfAddresses[0] || netMap.selfAddress || "",
    peerCount: peers.length,
    onlineCount: peers.filter((peer) => peer.online !== false).length,
    peers: peers.map((peer) => ({
      name: String(peer.name || "").replace(/\.$/, ""),
      online: peer.online !== false,
      addresses: Array.isArray(peer.addresses) ? peer.addresses : [],
    })),
  };
}

/**
 * Derive candidate Orqella hub URLs from an IPN netmap. The browser gateway
 * probes each candidate's /healthz before showing a Connect button.
 */
export function hubCandidates(value, port = 9443) {
  const summary = summarizeNetMap(value);
  const seen = new Set();
  const candidates = [];
  for (const peer of summary.peers || []) {
    const name = String(peer.name || "").replace(/\.$/, "");
    if (!name || peer.online === false) continue;
    const url = `https://${name}:${port}`;
    if (seen.has(url)) continue;
    seen.add(url);
    candidates.push({ name, url });
  }
  return candidates;
}

// Earlier hubs omitted dashboard and api_version. A successful HTTP request
// alone (or an unrelated service's health JSON) never identifies a hub.
export async function probeHub(transport, url, { focus = false } = {}) {
  let response;
  try {
    response = await transport.request(`${url}/healthz`);
  } catch {
    return "unavailable";
  }
  if (!response.ok) return "unavailable";
  let health;
  try {
    health = await response.json();
  } catch {
    return "invalid";
  }
  if (health?.ok !== true || health.name !== "Orqella") return "invalid";
  if (health.dashboard === false) return "api-only";
  if (health.dashboard !== undefined && health.dashboard !== true) return "invalid";
  if (focus && health.focus_entry !== 1) return "update-required";
  const api = health.api_version;
  if (api !== undefined && api !== 1 && !(typeof api === "string" && /^1(?:\.\d+)*$/.test(api))) {
    return "update-required";
  }
  return "ready";
}

export async function discoverHubs(transport, candidates, onCheck) {
  const checks = await Promise.all(candidates.map(async (entry) => {
    const result = { ...entry, status: await probeHub(transport, entry.url) };
    onCheck?.(result);
    return result;
  }));
  return {
    hubs: checks.filter(({ status }) => status === "ready"),
    incompatible: checks.filter(({ status }) => status === "api-only" || status === "update-required"),
  };
}

export function hubCheckLabel(result) {
  if (!result) return "not checked";
  if (typeof result.status !== "number") return "unknown response";
  return `HTTP ${result.status}${result.statusText ? ` ${result.statusText}` : ""}`;
}
