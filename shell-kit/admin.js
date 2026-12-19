// Hub administration is optional. Keep it out of the bootstrap dependency tree.
import { HubError } from "./kit.js";

const masked = value => typeof value === "string" && value.includes("[redacted]");

/** A review belongs to this client, product and machine. Never turn a failed
 * check into a mutation, or retry a write after an uncertain response. */
export function updateAdmin(hub, kind, info) {
  if (!["daemon", "shell"].includes(kind)) throw new HubError("field", "Expected daemon or shell.");
  const root = `/api/v1/${kind === "daemon" ? "update" : "shell"}`;
  const owned = new WeakSet(), submitted = new WeakSet();
  const digest = value => typeof value === "string" && /^[a-f0-9]{64}$/.test(value);
  const text = value => typeof value === "string" && value.length > 0 && value.length <= 256 && !/[\x00-\x1f\x7f]/.test(value);
  const unsupported = node => new HubError("unsupported", `Update Orqella on ${node} to verify signed releases.`);
  async function check(node, signal) {
    signal?.throwIfAborted();
    identifier(node);
    if (!info?.platform?.features?.includes("updates.reviewed")) throw unsupported("the serving hub");
    const value = await hub.request(`${root}/check/${node}`, { signal, timeoutMs: 100000 });
    if (value?.error === "unsupported_peer" || (node !== "local" && value?.id !== node)) throw unsupported(node);
    const data = node === "local" ? value : value?.result;
    if (value?.ok !== true || data?.ok !== true) {
      throw new HubError("check_failed", data?.error || value?.error || `Could not check ${node}.`);
    }
    if (data.available === false) {
      return Object.freeze({ kind, node, available: false, reason: data.reason || data.status || "up_to_date" });
    }
    if (data.available !== true || data.signed !== true || !digest(data.review) || !digest(data.manifest_sha256) ||
        !text(data.machine_id) || !text(data.current) || !text(data.latest) ||
        (kind === "daemon" ? !digest(data.sha256) || !digest(data.signer) || !text(data.repository) || !text(data.asset)
          : !text(data.product) || !digest(data.installation) ||
            (data.below_previous_high != null && !text(data.below_previous_high)))) throw unsupported(node);
    const item = Object.freeze({
      node, kind, machine: data.machine_id, current: data.current, latest: data.latest, available: true,
      review: data.review, manifest: data.manifest_sha256,
      ...(kind === "daemon" ? { repository: data.repository, asset: data.asset, sha256: data.sha256, signer: data.signer }
        : { product: data.product, installation: data.installation, belowPreviousHigh: data.below_previous_high ?? null }),
    });
    owned.add(item);
    return item;
  }
  async function checkFleet(nodes, signal) {
    const ids = [...new Set(nodes.map(identifier))];
    const results = [];
    for (let i = 0; i < ids.length; i += 4) {
      results.push(...await Promise.all(ids.slice(i, i + 4).map(async node => {
        try { return await check(node, signal); }
        catch (error) {
          signal?.throwIfAborted();
          return Object.freeze({ kind, node, available: false, reason: error.code || "check_failed", error: error.message });
        }
      })));
    }
    return results;
  }
  const uncertain = (item, error) => ({ node: item.node, ok: false, action: "unconfirmed",
    error: `Update not confirmed: ${error || "missing or mismatched receipt"}. Check status before trying again.` });
  function outcome(item, value) {
    const { node, review } = item;
    if (value?.node !== node || value.id !== node) return uncertain(item);
    if (value.ok === true && value.action === "skipped") return { node, ok: true, action: "skipped", reason: value.reason };
    if (value.ok === false && value.action === "failed") return { node, ok: false, action: "failed", error: value.error || "Update failed." };
    if (value.ok !== true || value.review !== review) return uncertain(item, value.error);
    if (kind === "daemon" && value.action === "accepted") return { node, ok: true, action: "accepted" };
    if (kind === "shell" && value.action === "installed" && value.shell?.version === item.latest &&
        value.shell.product?.id === item.product) return { node, ok: true, action: "installed", version: item.latest };
    return uncertain(item);
  }
  async function submit(items, fleet, signal) {
    signal?.throwIfAborted();
    if (!items.length || items.length > 256 || items.some(item => !owned.has(item) || submitted.has(item)) ||
        new Set(items.map(item => item.node)).size !== items.length) {
      throw new HubError("review", "Check each machine again before updating.");
    }
    const targets = items.map(({ node, review }) => ({ node, review }));
    const path = `${root}/reviewed${fleet ? "" : `/${targets[0].node}`}`;
    for (const item of items) submitted.add(item);
    let result;
    try {
      result = await hub.request(path, { method: "POST", signal, timeoutMs: 200000 * (1 + Math.ceil(items.length / 4)),
        body: fleet ? { targets } : { review: targets[0].review } });
    } catch (error) {
      if (error.status >= 400 && error.status < 500) throw error;
      return items.map(item => uncertain(item, error.message));
    }
    if (!fleet) return [outcome(items[0], result)];
    const peers = Array.isArray(result?.peers) ? result.peers : [];
    return items.map(item => {
      const matches = peers.filter(row => row?.id === item.node);
      if (item.node === "local") return matches.length ? uncertain(item) : outcome(item, result?.local);
      return matches.length === 1 ? outcome(item, matches[0]) : uncertain(item);
    });
  }
  const status = signal => hub.request(`${root}/status`, { signal });
  async function peers(signal) {
    const list = await hub.request(`${root}/peer-status`, { signal, timeoutMs: 60000 });
    if (!Array.isArray(list)) throw new HubError("invalid_response", "No machine list returned.");
    return list;
  }
  async function wait(item, { signal, timeoutMs = 600000, onReconnect } = {}) {
    if (kind !== "daemon" || !owned.has(item)) throw new HubError("review", "Expected a checked daemon release.");
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      signal?.throwIfAborted();
      let value;
      try {
        if (hub.state?.phase === "reconnecting") await hub.check();
        value = item.node === "local" ? await status(signal) :
          (await peers(signal)).find(row => row.id === item.node && row.ok)?.status;
      } catch (error) {
        signal?.throwIfAborted();
        if (["locked", "closed", "incompatible"].includes(hub.state?.phase) || [401, 403].includes(error.status)) throw error;
      }
      if (value?.review === item.review) {
        if (value.status === "failed") return { status: "failed", error: value.error || "Check the log on the destination." };
        if (["succeeded", "pending_restart"].includes(value.status) && value.version === item.latest &&
            value.sha256 === item.sha256) return { status: value.status, version: value.version };
      }
      if (!value) onReconnect?.();
      await new Promise((resolve, reject) => {
        const timer = setTimeout(() => { signal?.removeEventListener("abort", abort); resolve(); }, Math.min(2000, deadline - Date.now()));
        const abort = () => { clearTimeout(timer); reject(signal.reason); };
        signal?.addEventListener("abort", abort, { once: true });
        if (signal?.aborted) abort();
      });
    }
    throw new HubError("unconfirmed", "Could not confirm the update. Check the machine before trying again.");
  }
  return Object.freeze({ check, checkFleet, status, peers, wait,
    apply: async (item, signal) => (await submit([item], false, signal))[0],
    applyFleet: (items, signal) => submit([...items], true, signal) });
}

/** The theme is shared by the serving hub. Never infer an edit revision
 * from the selected ID: the user may have switched away and back. */
export function themeCatalog(info) {
  const themes = info?.themes;
  if (!Array.isArray(themes) || !themes.length || themes.some(t => !t?.id ||
      typeof t.name !== "string" || !["light", "dark"].includes(t.color_scheme))) {
    throw new HubError("invalid_response", "Invalid theme catalog.");
  }
  const checked = info.platform?.features?.includes("config.theme.checked") &&
    typeof info.theme_revision === "string" && info.theme_revision;
  const selected = themes.find(t => t.id === info.config?.theme) || themes[0];
  return Object.freeze({
    themes: Object.freeze(themes.map(t => Object.freeze({ ...t }))),
    stamp: info.theme_stamp,
    selected: selected.id, revision: checked || null, overridePath: info.theme_path || "",
  });
}

export function themeAdmin(hub) {
  const root = "/api/v1/config/theme";
  const unconfirmed = () => new HubError("unconfirmed", "Theme change not confirmed. Check the hub before trying again.");
  async function write(path, catalog, fields, signal) {
    signal?.throwIfAborted();
    if (!catalog?.revision) throw new HubError("unsupported", "Update the serving hub before changing themes.");
    try {
      return await hub.request(path, { method: "POST", body: { ...fields, theme_revision: catalog.revision }, signal });
    } catch (error) {
      if (!error.status || error.status >= 500 || error.status < 400) throw unconfirmed();
      throw error;
    }
  }
  function job(value, id) {
    if (value?.kind !== "theme" || !id || value.id !== id || !value.theme?.id ||
        !["queued", "running", "succeeded", "failed", "interrupted"].includes(value.status) ||
        (value.status === "succeeded" && !["applied", "superseded", "save_failed"].includes(value.theme.selection))) {
      throw new HubError("invalid_response", "Invalid theme job.");
    }
    return Object.freeze({ id, status: value.status, themeId: value.theme.id,
      selection: value.theme.selection ?? null, error: value.error || null });
  }
  return Object.freeze({
    async catalog(signal) {
      return themeCatalog(await hub.request("/api/v1/info", { signal }));
    },
    async select(catalog, id, signal) {
      if (!catalog.themes.some(t => t.id === id)) throw new HubError("field", "Choose a listed theme.");
      const result = await write(root, catalog, { theme: id }, signal);
      if (result?.ok !== true || result.theme !== id || typeof result.theme_revision !== "string" ||
          !result.theme_revision || result.theme_revision === catalog.revision) throw unconfirmed();
      return Object.freeze({ ...catalog, selected: id, revision: result.theme_revision, stamp: result.theme_stamp });
    },
    async generate(catalog, prompt, signal) {
      if (typeof prompt !== "string" || !prompt.trim() || new TextEncoder().encode(prompt.trim()).length > 8000) {
        throw new HubError("field", "Describe a theme in 1–8000 UTF-8 bytes.");
      }
      const result = await write(`${root}/agent`, catalog, { prompt: prompt.trim() }, signal);
      if (result?.ok !== true || result.theme_id !== result.job?.theme?.id) throw unconfirmed();
      try { return job(result.job, identifier(result.job.id)); }
      catch { throw unconfirmed(); }
    },
    async status(id, signal) {
      return job(await hub.request(`${root}/agent/${identifier(id)}`, { signal }), id);
    },
    // Compare against the last *rendered* state. A failed stylesheet swap
    // must not permanently swallow the change. No writes or job restarts.
    watch(current, changed, onError = () => {}) {
      const controller = new AbortController();
      const { signal } = controller;
      let reading = false;
      async function check() {
        if (document.hidden || signal.aborted || reading) return;
        reading = true;
        try {
          const before = current();
          if (!before?.revision || !before.stamp) return;
          const result = await hub.request(root, { signal });
          if (!result?.theme_revision || !result.theme_stamp || !result.theme) {
            throw new HubError("invalid_response", "Invalid theme status.");
          }
          if (!signal.aborted && current() === before && (before.revision !== result.theme_revision ||
              before.stamp !== result.theme_stamp || before.selected !== result.theme)) await changed(signal);
        } catch (error) {
          if (!signal.aborted) onError(error);
        } finally { reading = false; }
      }
      const timer = setInterval(check, 30000);
      const stop = () => { controller.abort(); clearInterval(timer); };
      document.addEventListener("visibilitychange", check, { signal });
      window.addEventListener("focus", check, { signal });
      window.addEventListener("pagehide", stop, { signal, once: true });
      return stop;
    },
  });
}

/** Swap an authenticated dashboard stylesheet only after a successful load.
 * Keep its place in the cascade; modules load their own public stylesheet. */
export function reloadTheme(link, signal) {
  signal?.throwIfAborted();
  if (!link?.isConnected) throw new HubError("field", "Theme stylesheet is missing.");
  const next = link.cloneNode();
  next.removeAttribute("id");
  next.href = `/assets/theme.css?v=${Date.now()}`;
  return new Promise((resolve, reject) => {
    const timeout = setTimeout(() => finish(false), 15000);
    const abort = () => finish(false);
    function finish(loaded) {
      clearTimeout(timeout);
      signal?.removeEventListener("abort", abort);
      next.onload = next.onerror = null;
      if (loaded && link.isConnected && next.isConnected && !signal?.aborted) {
        next.id = link.id;
        link.remove();
        resolve(next);
      } else {
        next.remove();
        reject(signal?.reason || new HubError("stylesheet", "Could not reload the theme stylesheet."));
      }
    }
    next.onload = () => finish(true);
    next.onerror = abort;
    signal?.addEventListener("abort", abort, { once: true });
    link.after(next);
  });
}

export async function startPairing(hub, signal) {
  const result = await hub.request("/api/v1/pairing/start", { method: "POST", body: {}, signal });
  if (typeof result?.code !== "string" || !result.code || !Number.isSafeInteger(result.expires_in_secs) ||
      result.expires_in_secs <= 0 || !result.machine_id) {
    throw new HubError("unconfirmed", "The hub did not return a valid pairing code.");
  }
  return result;
}

function pairingOrigin(value, transport) {
  let url;
  try { url = new URL(value); } catch {}
  if (!url || !(url.protocol === "https:" || (transport === "direct" && url.protocol === "http:")) ||
      url.username || url.password || url.href !== url.origin + "/" || /[\\\r\n]/.test(value)) {
    throw new HubError("field", "Enter the machine’s origin without a path or credentials. Tailnet requires HTTPS.");
  }
  return url.origin;
}

export async function connectPairing(hub, { code, target_url, source_url, transport = "direct" }, signal) {
  if (!["direct", "tailnet"].includes(transport) || typeof code !== "string" || !code.trim()) {
    throw new HubError("field", "A transport and pairing code are required.");
  }
  const body = { code: code.trim(), transport, target_url: pairingOrigin(target_url, transport) };
  if (source_url) body.source_url = pairingOrigin(source_url, transport);
  const { target } = await hub.request("/api/v1/pairing/connect", { method: "POST", body, signal }) || {};
  if (!target?.machine_id || target.transport !== transport || target.url !== body.target_url) {
    throw new HubError("unconfirmed", "Pairing not confirmed. Check the paired devices before creating another code.");
  }
  return target;
}

export async function pairedDevices(hub, signal) {
  const result = await hub.request("/api/v1/pairing", { signal });
  if (!Array.isArray(result?.devices) || result.devices.some(d => !d?.machine_id || typeof d.revoked !== "boolean")) {
    throw new HubError("unconfirmed", "Could not verify the paired device list.");
  }
  return result.devices;
}

export async function revokePairing(hub, info, device, signal) {
  if (!info?.platform?.features?.includes("pairing.disconnect") || !device?.revision) {
    throw new HubError("unsupported", "Update the serving hub before disconnecting a paired device.");
  }
  if (device.revoked !== false || !device.machine_id) throw new HubError("field", "Review the active pairing first.");
  const body = { machine_id: device.machine_id, revision: device.revision };
  const result = await hub.request("/api/v1/pairing/revoke", { method: "POST", body, signal });
  if (result?.ok !== true || result.machine_id !== body.machine_id || result.revision !== body.revision) {
    throw new HubError("unconfirmed", "Disconnection not confirmed. Refresh the paired devices.");
  }
}

export async function directStatus(hub, action = "refresh", signal) {
  if (!["refresh", "enable", "disable"].includes(action)) throw new HubError("field", "Unknown Direct action.");
  const status = action === "refresh" ? await hub.request("/api/v1/tailnet", { signal })
    : await hub.request(`/api/v1/tailnet/${action}`, { method: "POST", body: {}, timeoutMs: 60000, signal });
  if (typeof status?.enabled !== "boolean") throw new HubError("unconfirmed", "No Direct status returned.");
  const serving = status.enabled && status.running === true && status.serve_configured === true &&
    status.installed !== false && !status.error;
  return { ...status, serving };
}

/** Unknown field kinds are never silently treated as text or reset. */
export function settingsFields(module) {
  return (module.config_schema?.fields || []).filter(field =>
    ["text", "number", "boolean", "select"].includes(field.type));
}

/** Write a sparse patch against the displayed inventory, including on a peer.
 * A committed change with a failed sidecar restart is still a successful save. */
export async function saveModuleSettings(target, original, changes, signal) {
  const { id, config_revision: revision } = original;
  if ((original.remote_node || "local") !== target.id) {
    throw new HubError("target", "Module belongs to another machine.");
  }
  const unsupported = () => new HubError("unsupported", "Update Orqella on this machine before saving settings.");
  if (typeof revision !== "string" || !revision) throw unsupported();
  const fields = new Map(settingsFields(original).map(field => [field.key, field]));
  const patch = Object.create(null);
  for (const [key, value] of Object.entries(changes)) {
    const field = fields.get(key);
    if (!field) throw new HubError("field", `Unknown setting: ${key}`);
    const valid = field.type === "boolean" ? typeof value === "boolean"
      : field.type === "number" ? Number.isFinite(value) &&
        (field.min == null || value >= field.min) && (field.max == null || value <= field.max)
      : typeof value === "string" && (field.type === "text" || field.options?.some(option => option.value === value));
    if (!valid) throw new HubError("field", `Invalid value for ${field.label}.`);
    if (value !== original.config?.[key]) patch[key] = value;
  }
  if (!Object.keys(patch).length) throw new HubError("unchanged", "No settings changed.");
  signal?.throwIfAborted();
  const support = await target.capabilities(signal);
  if (support.node !== target.id || support.state !== "known" ||
      !support.support?.features?.includes("modules.config.checked")) throw unsupported();
  signal?.throwIfAborted();
  const result = await target.saveConfig(id, { config_revision: revision, changes: patch }, signal);
  const saved = result?.module;
  if (result?.ok !== true || saved?.id !== id || typeof saved.config_revision !== "string" ||
      !saved.config_revision || saved.config_revision === revision ||
      Object.keys(patch).some(key => saved.config?.[key] !== patch[key])) {
    throw new HubError("unconfirmed", "Save not confirmed. Refresh and review the module settings.");
  }
  // A peer returns a local view. Only copy settings into the hub's projection:
  // the browser origin, node, grants and socket authorization belong to it.
  return { ...result, module: { ...original, config: saved.config, config_revision: saved.config_revision } };
}

/** Save only edits to the snapshot that was actually displayed. */
export async function saveBuildAgent(hub, original, changes, signal) {
  if (typeof original?.revision !== "string" || !original.revision) {
    throw new HubError("unsupported", "Update this hub before editing Build settings.");
  }
  const switching = (changes.command !== undefined && changes.command.trim() !== original.command) ||
    (changes.preset !== undefined && changes.preset !== original.preset);
  if (switching && ((original.args?.some(masked) && !changes.args) ||
      (Object.keys(original.env || {}).length && !changes.env) ||
      changes.args?.some(masked) || Object.values(changes.env || {}).some(masked))) {
    throw new HubError("credentials", "Replace or remove hidden arguments and environment values before switching agents.");
  }
  if (changes.args?.some(masked) && JSON.stringify(changes.args) !== JSON.stringify(original.args)) {
    throw new HubError("credentials", "Replace or remove hidden arguments before editing the argument list.");
  }
  const result = await hub.request("/api/v1/config/agent/checked", {
    method: "POST", body: { revision: original.revision, changes }, signal,
  });
  if (result?.ok !== true || typeof result.agent?.revision !== "string" || !result.agent.revision ||
      typeof result.agent.command !== "string" || typeof result.agent_available !== "boolean") {
    throw new HubError("unconfirmed", result?.error || "Save not confirmed. Check Build settings before trying again.");
  }
  return result;
}

export async function installOpenCode(hub, signal) {
  const result = await hub.request("/api/v1/setup/opencode", { method: "POST", body: {}, signal, timeoutMs: 300000 });
  if (result?.ok !== true || result.opencode?.installed !== true || !Array.isArray(result.actions) ||
      !Array.isArray(result.warnings)) {
    throw new HubError("unconfirmed", result?.error || "Installation not confirmed. Check the hub before trying again.");
  }
  return result;
}

export async function setAudit(hub, enabled, signal) {
  if (typeof enabled !== "boolean") throw new HubError("field", "Expected an audit logging choice.");
  const result = await hub.request("/api/v1/config/audit", { method: "POST", body: { enabled }, signal });
  if (result?.ok !== true || result.enabled !== enabled) {
    throw new HubError("unconfirmed", result?.error || "Log setting not confirmed by the hub.");
  }
  return result;
}

export async function completeOnboarding(hub, signal) {
  const result = await hub.request("/api/v1/onboarding/complete", { method: "POST", body: {}, signal });
  if (result?.ok !== true) throw new HubError("unconfirmed", result?.error || "Could not save setup. Try again.");
}

function identifier(value) {
  if (typeof value !== "string" || !/^[A-Za-z0-9][A-Za-z0-9._-]{0,95}$/.test(value)) {
    throw new HubError("identifier", "Invalid module or machine identifier.");
  }
  return value;
}

function changeRequest(request) {
  const { action, id, snapshot, index_id, index_version, url, path, branch } = request;
  const text = value => typeof value === "string" && value.trim().length > 0;
  if (action === "restore" && text(snapshot)) return { action, id: identifier(id), snapshot };
  if (action === "update") return { action, id: identifier(id), index_version, review_git: true };
  if (action === "install" && [index_id, url, path].filter(text).length === 1) {
    if (text(index_id)) return { action, index_id: identifier(index_id), index_version };
    if (text(url)) return { action, url, branch, review_git: true };
    return { action, path };
  }
  throw new HubError("field", "Choose one install source, update or code snapshot.");
}

function freezePlan(value) {
  if (value && typeof value === "object") {
    for (const item of Object.values(value)) freezePlan(item);
    Object.freeze(value);
  }
  return value;
}

function reviewPlan(plan, request) {
  const digest = value => typeof value === "string" && /^[a-f0-9]{64}$/.test(value);
  const entries = value => Array.isArray(value) && value.every(item => typeof item === "string");
  const invalid = () => { throw new HubError("invalid_response", "The machine returned an incomplete change plan."); };
  if (!plan || !digest(plan.confirmation) || !digest(plan.digest) ||
      !["install", "update", "switch_source", "customized"].includes(plan.action) ||
      typeof plan.customized !== "boolean" || typeof plan.source_changed !== "boolean" || typeof plan.signer_changed !== "boolean" ||
      !plan.version || typeof plan.source !== "string" || !plan.source ||
      ![plan.added_permissions, plan.removed_permissions, plan.pending_permissions, plan.changed_files].every(entries) ||
      (request.id && request.id !== plan.id) || (request.index_id && request.index_id !== plan.id)) invalid();
  identifier(plan.id);
  if (request.url && !plan.source.startsWith("git:")) invalid();
  if (request.index_id && !plan.source.startsWith("index:")) invalid();
  if (request.path && !plan.source.startsWith("local:")) invalid();
  if (request.action === "update" && !/^(index|git):/.test(plan.source)) invalid();
  let approval = null;
  if (request.review_git && plan.source.startsWith("git:")) {
    const p = plan.publisher;
    if (!p || typeof p.trusted !== "boolean" || typeof p.signed !== "boolean" ||
        !/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(plan.git_revision)) invalid();
    if (p.signed) {
      if (plan.git_signer !== p.fingerprint) invalid();
      const legacy = /^ed25519:[a-f0-9]{64}$/.test(p.fingerprint) && digest(p.public_key);
      const pq = /^ml-dsa-65:[a-f0-9]{64}$/.test(p.fingerprint) &&
        typeof p.public_key === "string" && /^[a-f0-9]{3904}$/.test(p.public_key);
      if (!legacy && !pq) invalid();
      if (!p.trusted) approval = p.fingerprint;
    } else {
      if (p.trusted || p.fingerprint !== null || p.public_key !== null || plan.git_signer !== "unsigned") invalid();
      approval = "unsigned";
    }
  } else if (plan.publisher || plan.git_revision) invalid();
  return approval;
}

/** Privileged operations are bound to one machine. Only an explicit apply
 * can publish a preview. Never retry a possibly committed write. */
export function moduleAdmin(hub, node) {
  const target = hub.target(node);
  const root = `/api/v1/nodes/${encodeURIComponent(identifier(node))}`;
  const prefix = `${root}/modules`;
  const modulePath = id => `${prefix}/${identifier(id)}`;
  const lifecycle = `${prefix}/lifecycle`;
  const post = (path, body, signal) => hub.request(path, { method: "POST", body, signal, timeoutMs: 310000 });
  const unconfirmed = () => new HubError("unconfirmed", `Change not confirmed on ${node}. Check inventory and history before trying again.`);
  async function requireReview(signal) {
    signal?.throwIfAborted();
    const caps = await target.capabilities(signal);
    if (caps?.node !== node || caps.state !== "known" || !caps.support?.features?.includes("modules.lifecycle.release-review")) {
      throw new HubError("unsupported", `Update Orqella on ${node} to review module changes.`);
    }
  }
  async function write(path, body, signal, expectedId) {
    signal?.throwIfAborted();
    let result;
    try { result = await post(path, body, signal); }
    catch (error) {
      if (["network", "timeout", "invalid_response", "size", "stale", "cancelled"].includes(error.code) ||
          error.status >= 500) throw unconfirmed();
      throw error;
    }
    if (result?.ok !== true || (expectedId && result.module?.id !== expectedId)) throw unconfirmed();
    return result;
  }
  function revision(module) {
    if (!module.config_revision || (module.remote_node && module.remote_node !== node)) {
      throw new HubError("target", `Reload module details on ${node} before continuing.`);
    }
    return module.config_revision;
  }
  function snapshot(record) {
    if (!record.snapshot || !record.source) throw new HubError("field", "Choose a retained data snapshot.");
    return { id: identifier(record.id), snapshot: record.snapshot, source: record.source };
  }
  return Object.freeze({
    node,
    inventory: target.modules,
    async catalog(signal) {
      const result = await hub.request(`${root}/module-index`, { signal, timeoutMs: 35000 });
      if (!Array.isArray(result?.modules)) throw new HubError("invalid_response", "Invalid module catalog.");
      return result;
    },
    async preview(input, signal) {
      const request = changeRequest(input);
      await requireReview(signal);
      const result = await post(lifecycle, { ...request, preview: true }, signal);
      const plan = freezePlan(result?.plan);
      const approval = reviewPlan(plan, request);
      const bulkEligible = request.action === "update" && plan.action === "update" &&
        !approval && !plan.customized && !plan.source_changed && !plan.signer_changed;
      let consumed = false;
      return Object.freeze({
        node, plan, approval, bulkEligible,
        async apply({ approveOnce = null, signal: applying = signal } = {}) {
          signal?.throwIfAborted();
          applying?.throwIfAborted();
          if (consumed) throw new HubError("stale", "Preview this change again.");
          if (approveOnce !== approval) throw new HubError("approval", "Review and approve this release individually.");
          consumed = true;
          const body = { ...request, confirmation: plan.confirmation };
          if (approval) body.approve_once = approval;
          const result = await write(lifecycle, body, applying, plan.id);
          if (result.module.version !== plan.version || result.module.source !== plan.source) throw unconfirmed();
          return result;
        },
      });
    },
    async history(signal) {
      const result = await post(lifecycle, { action: "history" }, signal);
      if (!Array.isArray(result?.code) || !Array.isArray(result?.retained)) {
        throw new HubError("invalid_response", "Invalid module history.");
      }
      return result;
    },
    async remove(module, signal) {
      const body = { action: "remove", id: identifier(module.id), config_revision: revision(module) };
      await requireReview(signal);
      const result = await write(lifecycle, body, signal);
      if (result.kept_data !== true) throw unconfirmed();
      return result;
    },
    async restoreData(record, module, signal) {
      if (record.id !== module.id || !module.source) throw new HubError("target", "Choose the matching module.");
      const body = { action: "restore_data", ...snapshot(record), target_source: module.source, config_revision: revision(module) };
      await requireReview(signal);
      return write(lifecycle, body, signal, body.id);
    },
    deleteData: (record, signal) => write(lifecycle, { action: "delete_data", ...snapshot(record) }, signal),
    async setEnabled(id, enabled, signal) {
      if (typeof enabled !== "boolean") throw new HubError("field", "Choose enabled or disabled.");
      return write(`${modulePath(id)}/${enabled ? "enable" : "disable"}`, {}, signal);
    },
    async log(id, signal) {
      const result = await hub.request(`${modulePath(id)}/log`, { signal });
      if (result?.module !== id || typeof result.text !== "string") throw new HubError("invalid_response", "Invalid module log.");
      return result.text;
    },
    async restart(id, signal) {
      const result = await write(`${modulePath(id)}/sidecar/restart`, {}, signal);
      if (result.sidecar?.state !== "running") throw unconfirmed();
      return result;
    },
    checkpoint: (id, message, signal) => write(`${modulePath(id)}/checkpoint`, { message }, signal, id),
    exportPath: id => `${modulePath(id)}/export`,
    async importZip(bytes, signal) {
      if (node !== "local") throw new HubError("unsupported", "Archive import is hub-only.");
      if (!(bytes instanceof Uint8Array) || !bytes.length) throw new HubError("field", "Select a signed ZIP archive.");
      const result = await write("/api/v1/modules/import", bytes, signal);
      if (!result.module?.id) throw unconfirmed();
      return result;
    },
  });
}

/** A job is a snapshot from one machine. Never route a saved repair or
 * comparison by the currently selected machine, a title, or a list index. */
export function buildWorkshop(hub, node) {
  const root = `/api/v1/nodes/${identifier(node)}/build`;
  const workshop = `${root}/workshop`;
  const owned = new WeakSet();
  const unsupported = () => new HubError("unsupported", `Update Orqella on ${node} for this workshop operation.`);
  const invalid = () => new HubError("invalid_response", `Invalid Build response from ${node}.`);
  const unconfirmed = () => new HubError("unconfirmed", `Refresh Build sessions on ${node} before trying again.`);
  const active = job => ["queued", "running"].includes(job.status);
  const finished = job => ["succeeded", "failed"].includes(job.status);
  function snapshot(job) {
    if (!job || typeof job.status !== "string" || !["edit", "module"].includes(job.kind)) throw invalid();
    identifier(job.id);
    owned.add(job);
    return freezePlan(job);
  }
  function path(job) {
    if (!owned.has(job)) throw new HubError("target", `Reload the Build session on ${node}.`);
    return `${root}/${job.id}`;
  }
  async function write(url, body, signal, check, method = "POST") {
    signal?.throwIfAborted();
    let result;
    try { result = await hub.request(url, { method, body, signal, timeoutMs: 310000 }); }
    catch (error) {
      if (error.status >= 500 || ["network", "timeout", "stale", "size", "cancelled", "invalid_response"].includes(error.code)) {
        throw unconfirmed();
      }
      throw error;
    }
    if (result?.ok === false || !check(result)) throw unconfirmed();
    return result;
  }
  async function submit(url, body, signal, expected) {
    const result = await write(url, body, signal, r => r?.job?.id && (!expected || r.job.id === expected));
    try { return snapshot(result.job); } catch { throw unconfirmed(); }
  }
  return Object.freeze({
    node,
    async options(signal) {
      let info;
      try { info = await hub.request(workshop, { signal }); }
      catch (error) {
        if ([404, 405].includes(error.status)) return null;
        throw error;
      }
      if (info?.protocol !== 1) throw unsupported();
      return freezePlan(info);
    },
    async list(signal) {
      const jobs = await hub.request(root, { signal });
      if (!Array.isArray(jobs)) throw invalid();
      return jobs.map(snapshot);
    },
    async start({ prompt, moduleId = null, review, repair, automaticOnly = false }, signal) {
      if (typeof prompt !== "string" || !prompt.trim() || typeof review !== "boolean") {
        throw new HubError("field", "Supply a request and an explicit review choice.");
      }
      const body = { prompt, module_id: moduleId === null ? null : identifier(moduleId) };
      if (automaticOnly) {
        if (review || repair) throw unsupported();
        return submit(root, body, signal);
      }
      if (repair) {
        path(repair);
        if (repair.installed || !["failed", "interrupted", "review"].includes(repair.status)
            || (repair.kind === "edit" ? !repair.base_digest || moduleId !== repair.module_id : moduleId !== null)
            || (repair.progress?.review && !review)) {
          throw new HubError("field", "Keep the original repair target and review requirement.");
        }
      }
      const job = await submit(workshop, { ...body, action: "start", review, from_job: repair?.id }, signal);
      if ((review && job.progress?.review !== true) || (moduleId && job.module_id !== moduleId)) throw unconfirmed();
      return job;
    },
    async compare(job, signal) {
      const url = path(job);
      if (active(job) || job.installed || job.status === "succeeded") throw new HubError("field", "Choose an inactive workshop.");
      const data = freezePlan(await hub.request(`${url}/changes`, { signal }));
      if (!data?.comparison || !/^[0-9a-f]{64}$/.test(data.digest) ||
          !Array.isArray(data.comparison.files ?? []) || !Array.isArray(data.previous_permissions ?? [])) throw invalid();
      let used = false;
      const apply = job.status === "review" && job.progress?.review && data.manifest?.id === job.module_id
        ? async (applying = signal) => {
          signal?.throwIfAborted();
          applying?.throwIfAborted();
          if (used) throw new HubError("stale", "Compare the workshop again.");
          used = true;
          return submit(workshop, { action: "apply", id: job.id, digest: data.digest }, applying, job.id);
        } : null;
      return Object.freeze({ node, job, data, apply });
    },
    async recover(job, signal) {
      const url = path(job);
      if (!job.can_recover || job.installed || !["failed", "interrupted"].includes(job.status)) {
        throw new HubError("field", "Choose a recoverable workshop.");
      }
      return job.progress?.review
        ? submit(workshop, { action: "validate", id: job.id }, signal, job.id)
        : submit(`${url}/recover`, undefined, signal, job.id);
    },
    async conversation(job, signal) {
      const result = await hub.request(`${path(job)}/open`, { signal });
      const open = result?.open;
      if (!open || (result.job && result.job !== job.id) || (result.session_id && result.session_id !== job.session_id)
          || (open.module && (open.node ?? "local") !== node) || (open.app && open.app.node !== node)) throw invalid();
      return freezePlan(open);
    },
    async discard(job, signal) {
      const url = path(job);
      if (active(job)) throw new HubError("field", "This session is still active.");
      await write(url, undefined, signal, r => r?.ok && r.removed === job.id, "DELETE");
    },
    async clearFinished(jobs, signal) {
      const ids = jobs.filter(finished).map(job => { path(job); return job.id; });
      if (!ids.length) return 0;
      await write(workshop, { action: "clear_finished", ids }, signal, r => r?.ok && r.removed === ids.length);
      return ids.length;
    },
  });
}
