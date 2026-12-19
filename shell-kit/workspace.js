// Dashboard document 3. Never derive a write from a filtered inventory.
const path = "/api/v1/dashboards";
const byId = list => new Map(list.map(item => [item.id, item]));
const object = item => item !== null && typeof item === "object" && !Array.isArray(item);
const same = (a, b) => a === b || (a && b && typeof a === "object" && typeof b === "object" &&
  Array.isArray(a) === Array.isArray(b) && Object.keys(a).length === Object.keys(b).length &&
  Object.keys(a).every(key => Object.hasOwn(b, key) && same(a[key], b[key])));

function segment(id) {
  if (typeof id !== "string" || !/^[\w.-]{1,80}$/.test(id) || id === "." || id === "..") {
    throw new Error("Invalid dashboard ID");
  }
  return id;
}

function document3(doc) {
  if (doc?.version !== 3 || !Number.isSafeInteger(doc.revision) || doc.revision < 0 ||
      !Array.isArray(doc.dashboards) || !object(doc.layouts) || !object(doc.layoutRevisions) ||
      doc.dashboards.some(d => !object(d) || !d.id || !d.name || !object(d.visible)) ||
      byId(doc.dashboards).size !== doc.dashboards.length) {
    throw new Error("Incomplete or unsupported dashboard document. Refresh before editing.");
  }
  return doc;
}

export async function readWorkspace(hub, signal) {
  return document3(await hub.request(path, { signal }));
}

export function cardKey(node, module) {
  if (!node || !module || /[:\0]/.test(node) || /[:\0]/.test(module)) throw new Error("Invalid card identity");
  return node === "local" ? module : `${node}:${module}`;
}

export function visibleCard(dashboard, node, module) {
  const key = cardKey(node, module.id);
  return Object.hasOwn(dashboard.visible, key) ? dashboard.visible[key] === true
    : node === "local" && dashboard.id === "dashboard-default" && dashboard.fixedCards !== true && module.overview_default !== false;
}

// A layout key is never a transport identifier. Keep the original checked
// module alongside its owner, including when peers have the same module ID.
export function dashboardCards(dashboard, inventories, layout = {}) {
  const cards = new Map();
  for (const [node, modules] of inventories) {
    for (const module of modules) {
      if ((module.remote_node || "local") !== node) throw new Error("Module target mismatch");
      if (!module.enabled || !module.has_overview || !visibleCard(dashboard, node, module)) continue;
      const key = cardKey(node, module.id);
      cards.set(key, { key, node, id: module.id, module });
    }
  }
  for (const [key, shown] of Object.entries(dashboard.visible)) {
    if (!shown || cards.has(key)) continue;
    const [node, id] = key.includes(":") ? key.split(":") : ["local", key];
    cards.set(key, { key, node, id, module: null });
  }
  const rank = new Map((layout.order || []).map((key, i) => [key, i]));
  return [...cards.values()].sort((a, b) => (rank.get(a.key) ?? Infinity) - (rank.get(b.key) ?? Infinity));
}

// Refill just the moved slots. Disabled, hidden and unavailable cards retain
// their place even if the editor cannot display them.
export function reorderCards(order, moved) {
  const remaining = new Set(moved);
  if (remaining.size !== moved.length) throw new Error("Repeated card key");
  let next = 0;
  return order.map(key => remaining.delete(key) ? moved[next++] : key).concat(moved.slice(next));
}

export function copyName(name, list) {
  const names = new Set(list.map(item => item.name.toLowerCase()));
  for (let n = 1; ; n++) {
    const candidate = `${Array.from(name).slice(0, 42).join("")} (copy ${n})`;
    if (!names.has(candidate.toLowerCase())) return candidate;
  }
}

// Order is a permutation of surviving IDs, never a replacement definition
// list. A dashboard created since the move keeps its current slot.
export function orderDashboards(dashboards, order) {
  const current = byId(dashboards);
  if (current.size !== dashboards.length || !Array.isArray(order) ||
      order.some(id => typeof id !== "string") || new Set(order).size !== order.length) {
    throw new Error("Invalid dashboard order");
  }
  const moved = new Set(order.filter(id => current.has(id)));
  const ids = moved.values();
  return dashboards.map(item => moved.has(item.id) ? current.get(ids.next().value) : item);
}

// Low-level merge for full editors. 'base' is the exact list shown when the
// edit began, never a read made after a failed write.
export function mergeDashboards(base, local, remote, changedLayouts = [], pendingLayouts = [], newId = () => crypto.randomUUID()) {
  const before = byId(base), mine = byId(local), result = byId(remote);
  const conflicts = [];
  for (const [id, old] of before) {
    if (mine.has(id) || !result.has(id)) continue;
    if (same(old, result.get(id)) && !changedLayouts.includes(id)) result.delete(id);
    else conflicts.push({ id, deleted: true, name: result.get(id).name });
  }
  for (const entry of local) {
    const { id } = entry;
    const old = before.get(id), current = result.get(id);
    const lostLayout = !current && pendingLayouts.includes(id);
    if ((!lostLayout && same(old, entry)) || same(current, entry)) continue;
    const rename = entry.name !== old?.name;
    const name = rename ? entry.name : current?.name;
    const duplicate = [...result.values()].some(d => d.id !== id && d.name.toLowerCase() === name?.toLowerCase());
    const cards = new Set([...Object.keys(old?.visible || {}), ...Object.keys(entry.visible)]);
    const visible = new Map(Object.entries(current?.visible || {}));
    let diverged = false;
    for (const card of cards) {
      const from = old && Object.hasOwn(old.visible, card) ? old.visible[card] : undefined;
      const to = Object.hasOwn(entry.visible, card) ? entry.visible[card] : undefined;
      if (from === to) continue;
      if (current && from !== visible.get(card) && to !== visible.get(card)) diverged = true;
      if (typeof to === "boolean") visible.set(card, to);
      else visible.delete(card);
    }
    if (diverged || duplicate || (old && !current) || (current && (!old ||
        (rename && old.name !== current.name && current.name !== name)))) {
      const copy = { ...entry, id: newId(), name: copyName(entry.name, [...result.values()]) };
      if (result.has(copy.id) || mine.has(copy.id)) throw new Error("Conflict copy ID already exists");
      conflicts.push({ id, copy, name: current?.name });
      result.set(copy.id, copy);
    } else {
      result.set(id, { ...(current || entry), name, visible: Object.fromEntries(visible) });
    }
  }
  const surviving = list => list.map(d => d.id).filter(id => before.has(id) && mine.has(id) && result.has(id));
  const order = surviving(local), original = surviving(base), hub = surviving(remote);
  const dashboards = [...result.values()];
  if (same(order, original) || same(order, hub)) return { dashboards, conflicts };
  if (!same(hub, original)) return { dashboards, conflicts, orderConflict: order };
  return { dashboards: orderDashboards(dashboards, order), conflicts };
}

function patchFields(source, edits) {
  const next = new Map(Object.entries(source || {}));
  for (const [key, value] of Object.entries(edits || {})) {
    if (value === null) next.delete(key);
    else if (object(value)) next.set(key, { ...next.get(key), ...value });
    else next.set(key, value);
  }
  return Object.fromEntries(next);
}

function patchProfile(layout, patch) {
  const next = { ...layout };
  for (const key of ["sizes", "positions"]) {
    if (patch[key]) next[key] = patchFields(next[key], patch[key]);
  }
  if (patch.columns !== undefined) next.columns = patch.columns;
  if (patch.order) next.order = reorderCards(next.order || [], patch.order);
  return next;
}

// Prepare once, including the copy identity, so a lost acknowledgement can
// be reconciled without generating a second copy. Persist this JSON for retry.
export function prepareEdit(base, id, change) {
  document3(base);
  const old = byId(base.dashboards).get(segment(id));
  if (!old && !change.create) throw new Error("Dashboard not found");
  if (old && change.create) throw new Error("Dashboard already exists");
  if (change.profile && (!old || !["desktop", "mobile"].includes(change.profile) ||
      !object(change.layout) || Object.keys(change).some(k => !["profile", "layout"].includes(k)))) {
    throw new Error("Edit one existing profile at a time");
  }
  if (change.deleteConfirmed !== undefined && (!old || change.deleteConfirmed !== true ||
      Object.keys(change).length !== 1)) throw new Error("Explicit delete confirmation required");
  const name = change.name?.trim() ?? old?.name;
  if (!name || Array.from(name).length > 60) throw new Error("Choose a name of 1–60 characters");
  const dashboard = { ...old, id, name, visible: patchFields(old?.visible, change.visible) };
  const profile = change.profile;
  const layout = profile ? patchProfile(base.layouts[id]?.[profile], change.layout) : undefined;
  return structuredClone({ base, dashboard, profile, layout, remove: change.deleteConfirmed === true,
    copyId: `dashboard-${crypto.randomUUID()}` });
}

export async function saveEdit(hub, edit, signal) {
  const { base, dashboard, profile, layout, remove, copyId } = structuredClone(edit);
  const { id } = dashboard;
  segment(id);
  segment(copyId);
  if (profile && (!["desktop", "mobile"].includes(profile) || !object(layout))) {
    throw new Error("Invalid profile edit");
  }
  const original = byId(document3(base).dashboards);
  const local = new Map(original);
  if (remove) local.delete(id);
  else local.set(id, dashboard);
  let latest = base;
  for (let attempt = 0; ; attempt++) {
    const live = byId(latest.dashboards);
    const existing = live.get(copyId);
    if (existing) return { document: latest, copy: existing };
    const changed = !same(latest.layoutRevisions[id], base.layoutRevisions[id]);
    try {
      if (profile && live.has(id)) {
        if (same(latest.layouts[id]?.[profile], layout)) return { document: latest };
        const revision = base.layoutRevisions[id]?.[profile] ?? 0;
        if (revision === (latest.layoutRevisions[id]?.[profile] ?? 0)) {
          const saved = await hub.request(`${path}/${id}/layout/${profile}`, {
            method: "PUT", body: { revision, layout }, signal,
          });
          return { document: document3(saved) };
        }
      }
      const merged = mergeDashboards(base.dashboards, [...local.values()], latest.dashboards,
        changed ? [id] : [], [], () => copyId);
      if (merged.conflicts.some(c => c.deleted)) return { document: latest, deletionPaused: true };
      let copy = merged.conflicts[0]?.copy;
      if (profile) {
        copy = { ...dashboard, id: copyId, name: copyName(dashboard.name, latest.dashboards) };
        merged.dashboards.push(copy);
      }
      if (same(merged.dashboards, latest.dashboards)) return { document: latest };
      if (merged.dashboards.length > 50) {
        // A retry can follow a deletion on another device. Re-read once even
        // for a create whose original document was already full.
        if (!attempt) {
          latest = await readWorkspace(hub, signal);
          continue;
        }
        throw new Error("The hub has 50 dashboards. Free space and retry.");
      }
      const body = { revision: latest.revision, dashboards: merged.dashboards };
      if (copy) {
        const profiles = { ...base.layouts[id] };
        if (profile) profiles[profile] = layout;
        if (Object.keys(profiles).length) {
          const info = await hub.describe();
          if (!info.platform?.features?.includes("dashboards.initial-layouts")) {
            throw new Error("Update this hub before saving a layout conflict copy.");
          }
          body.initialLayouts = { [copyId]: profiles };
        }
      }
      const saved = document3(await hub.request(path, { method: "PUT", body, signal }));
      return { document: saved, copy };
    } catch (error) {
      if (!(error.status === 409 || error.status === 428 || (profile && error.status === 404)) ||
          attempt >= 3) throw error;
      latest = await readWorkspace(hub, signal);
    }
  }
}

export async function syncDashboard(hub, doc, id, signal) {
  if (!byId(document3(doc).dashboards).has(segment(id))) throw new Error("Dashboard not found");
  return sendSync(hub, id, doc.revision, null, signal);
}

export async function syncFleetDashboard(hub, doc, id, signal) {
  if (!byId(document3(doc).dashboards).has(segment(id))) throw new Error("Dashboard not found");
  return sendSync(hub, id, doc.revision, null, signal, true);
}

export async function retryDashboardSync(hub, id, previous, signal) {
  segment(id);
  if (!Number.isSafeInteger(previous?.revision) || previous.revision < 0 ||
      typeof previous.retry !== "string" || !previous.retry || !previous.peers?.some(peer => peer.ok === false)) {
    throw new Error("No failed sync to retry. Review the dashboard and start a new Sync.");
  }
  return sendSync(hub, id, previous.revision, previous.retry, signal);
}

async function sendSync(hub, id, revision, retry, signal, fleet = false) {
  const info = await hub.describe();
  const features = info.platform?.features;
  if (!features?.includes("dashboards.sync.checked") || (retry && !features.includes("dashboards.sync.retry")) ||
      (fleet && !features.includes("dashboards.sync.fleet"))) {
    throw new Error("Update this hub before syncing dashboards.");
  }
  const result = await hub.request(`${path}/${id}/sync${retry ? "/retry" : fleet ? "/fleet" : ""}`, {
    method: "POST", body: retry ? { revision, retry } : { revision }, signal, timeoutMs: 60000,
  });
  if (result?.local?.ok !== true || !Array.isArray(result.peers) ||
      result.peers.some(peer => typeof peer?.id !== "string" || typeof peer.ok !== "boolean") ||
      (features.includes("dashboards.sync.retry") && result.revision !== revision)) {
    throw new Error("Unconfirmed sync. Check destination machines.");
  }
  return result;
}

// Each writer owns a separate key. Never replace a shared queue or clear a
// sibling tab's edits as a side effect of acknowledging a different write.
export function draftShelf({ hub, product, target, installation = globalThis.OrqellaShell?.installation, storage }) {
  const parts = [hub, product, installation, target];
  if (parts.some(value => typeof value !== "string" || !value)) throw new Error("Missing workspace identity");
  const prefix = `orqella.workspace.v1:${parts.map(encodeURIComponent).join(":")}:`;
  const memory = new Map();
  const store = () => storage ?? globalThis.localStorage;
  const key = id => prefix + segment(id);
  function get(id) {
    let raw = memory.get(key(id));
    if (raw === undefined) {
      try { raw = store().getItem(key(id)); } catch { return null; }
    }
    try {
      const record = JSON.parse(raw);
      if (record?.id === id && typeof record.token === "string" && Number.isFinite(record.at)) return record;
    } catch {}
    return null;
  }
  function list() {
    const keys = new Set(memory.keys());
    try {
      const area = store();
      for (let i = 0; i < area.length; i++) {
        const name = area.key(i);
        if (name?.startsWith(prefix)) keys.add(name);
      }
    } catch {}
    const entries = [];
    for (const name of keys) {
      try {
        const item = get(name.slice(prefix.length));
        if (item) entries.push(item);
      } catch {}
    }
    return entries.sort((a, b) => a.at - b.at);
  }
  function save(id, data) {
    const record = { id, at: Date.now(), token: crypto.randomUUID(), data };
    const name = key(id), raw = JSON.stringify(record);
    try {
      store().setItem(name, raw);
      memory.delete(name);
      return { record, durable: true };
    } catch {
      memory.set(name, raw);
      return { record, durable: false };
    }
  }
  function clear(record) {
    if (get(record.id)?.token !== record.token) return false;
    const name = key(record.id);
    try {
      store().removeItem(name);
      memory.delete(name);
      return true;
    } catch {
      memory.set(name, null);
      return false;
    }
  }
  return Object.freeze({ get, list, save, clear });
}

// This file is private recovery data, not an anonymous sharing recipe.
export function downloadDraft(record) {
  const blob = new Blob([JSON.stringify({ format: "orqella.private-workspace-draft", version: 1, record })],
    { type: "application/json" });
  const link = document.createElement("a");
  link.download = "orqella-private-dashboard-draft.json";
  link.href = URL.createObjectURL(blob);
  link.click();
  setTimeout(() => URL.revokeObjectURL(link.href), 1000);
}

export function pinKey(node, module) {
  if ([node, module].some(part => typeof part !== "string" || !part || /\p{Cc}/u.test(part)) ||
      Array.from(node + module).length >= 240) throw new Error("Invalid pin identity");
  return `${node}\0${module}`;
}

function pins(value, patch = false) {
  if (!object(value) || (!patch && Object.keys(value).length > 512)) throw new Error("Invalid pin list");
  for (const [key, at] of Object.entries(value)) {
    const parts = key.split("\0");
    if (parts.length !== 2 || pinKey(...parts) !== key ||
        (!(patch && at === null) && (!Number.isSafeInteger(at) || at <= 0))) throw new Error("Invalid pin");
  }
  return { ...value };
}

const pinRevision = value => typeof value === "string" &&
  /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/.test(value);

function pinSnapshot(result) {
  const patch = result?.patch === true && pinRevision(result.revision);
  return { pins: pins(result?.pins), revision: patch ? result.revision : null, patch };
}

// One immutable shelf entry per edit. Acknowledging a request can only
// retire the entries it sent, never a sibling tab's later edits.
export function createPinQueue(activity, shelf, { cached, changed, failed }) {
  const pending = new Map(), conflicts = new Map();
  let snapshot = { pins: {}, revision: null, patch: false };
  let running, refresh = false, dirty = false;
  try { snapshot = pinSnapshot(cached); } catch { /* No verified cache. */ }
  for (const record of shelf.list().sort((a, b) => a.at - b.at || a.id.localeCompare(b.id))) {
    try {
      const { key, value, revision } = record.data;
      pins({ [key]: value }, true);
      if (revision !== null && !pinRevision(revision)) continue;
      // A closed tab may have left a superseded edit for this same pin.
      // Only the last local intent may be retried, including on later reloads.
      if (pending.has(key)) shelf.clear(pending.get(key));
      pending.set(key, record);
    } catch { /* Skip malformed recovery records. */ }
  }
  function notify(confirmed = false) {
    const visible = { ...snapshot.pins };
    for (const [key, { data }] of pending) {
      if (data.value === null) delete visible[key];
      else visible[key] = data.value;
    }
    changed({ visible, pending: pending.size, conflicts: [...conflicts.values()].map(({ data }) => data),
      snapshot: confirmed ? snapshot : null });
  }
  function save(key, value, revision) {
    const previous = pending.get(key) || conflicts.get(key);
    const { record, durable } = shelf.save(crypto.randomUUID(), { key, value, revision });
    pending.set(key, record);
    conflicts.delete(key);
    if (previous) shelf.clear(previous);
    return durable;
  }
  function reconcile() {
    for (const [key, record] of pending) {
      if (shelf.get(record.id)?.token !== record.token) pending.delete(key);
    }
    for (const [key, record] of conflicts) {
      if (shelf.get(record.id)?.token !== record.token ||
          Object.hasOwn(snapshot.pins, key) === (record.data.value !== null)) {
        shelf.clear(record);
        conflicts.delete(key);
      }
    }
  }
  async function flush() {
    do {
      dirty = false;
      try {
        if (refresh || !snapshot.patch) {
          refresh = false;
          snapshot = await activity.readPins();
          reconcile();
          notify(true);
        }
        if (!pending.size) continue;
        if (!snapshot.patch) throw new Error("Update this hub before changing pins.");
        const batch = new Map([...pending].slice(0, 1024));
        const changes = {}, expected = {};
        for (const [key, { data }] of batch) {
          changes[key] = data.value;
          expected[key] = data.revision;
        }
        const reply = await activity.updatePins(changes, expected);
        snapshot = pinSnapshot(reply);
        for (const [key, record] of batch) {
          const next = pending.get(key);
          if (next !== record) {
            // A second toggle in this tab followed our own confirmed write.
            if (next && !reply.conflicts.includes(key) && (reply.pins[key] ?? null) === changes[key]) {
              save(key, next.data.value, reply.revision);
            }
            continue;
          }
          pending.delete(key);
          if (reply.conflicts.includes(key)) conflicts.set(key, record);
          else shelf.clear(record);
        }
        reconcile();
        if (pending.size) dirty = true;
        notify(true);
      } catch (error) { failed(error); }
    } while (dirty || refresh);
  }
  function schedule() {
    running ??= Promise.resolve().then(flush).finally(() => {
      running = null;
      if (refresh || dirty) schedule();
    });
    return running;
  }
  notify();
  return Object.freeze({
    refresh() { refresh = true; return schedule(); },
    change(key, value, revision = snapshot.revision) {
      pins({ [key]: value }, true);
      const durable = save(key, value, revision);
      dirty = true;
      notify();
      schedule();
      return durable;
    },
    dismiss(key) {
      const record = conflicts.get(key);
      if (record) shelf.clear(record);
      conflicts.delete(key);
      notify();
    },
  });
}

function destination({ kind, node, id } = {}) {
  const identifier = value => typeof value === "string" && /^(?!\.{1,2}$)[\w.-]{1,128}$/.test(value);
  if (!identifier(node) || !identifier(id) || !(
    (kind === "dashboard" && id.length <= 80) ||
    (kind === "module" && /^[a-z0-9][\w.-]{0,95}$/i.test(id)) ||
    (kind === "build" && /^(?:[\da-f]{32}|[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12})$/i.test(id))
  )) throw new Error("Invalid recent destination");
  return { kind, node, id };
}

function recentItems(data) {
  if (!Array.isArray(data?.recent)) throw new Error("Unconfirmed recent destinations");
  const found = new Map();
  for (const item of data.recent) {
    if (!Number.isSafeInteger(item?.at) || item.at <= 0) continue;
    try {
      const ref = destination(item);
      const key = JSON.stringify(ref);
      if (!found.has(key) || found.get(key).at < item.at) found.set(key, { ...ref, at: item.at });
    } catch { /* Unknown kinds are not launchable by this client. */ }
  }
  return [...found.values()].sort((a, b) => b.at - a.at).slice(0, 20);
}

// A single instance per session orders navigation, clearing and subsequent
// reads without delaying navigation or holding up pin and history requests.
export function createActivity(hub) {
  const pinPath = "/api/v1/ecosystem/pins";
  const recentPath = "/api/v1/recents";
  let pending = Promise.resolve();
  let patch = false;
  function write(method, body, signal) {
    const request = pending.then(() => hub.request(recentPath, { method, body, signal })).then(recentItems);
    pending = request.catch(() => {});
    return request;
  }
  async function readPins(signal) {
    const snapshot = pinSnapshot(await hub.request(pinPath, { signal }));
    patch = snapshot.patch;
    return snapshot;
  }
  return Object.freeze({
    readPins,
    async updatePins(input, bases, signal) {
      const changes = pins(input, true);
      const expected = { ...bases };
      if (Object.keys(changes).length > 1024 || Object.keys(changes).length !== Object.keys(expected).length ||
          Object.keys(changes).some(key => expected[key] !== null && !pinRevision(expected[key]))) {
        throw new Error("Missing original pin revision");
      }
      if (!patch && !(await readPins(signal)).patch) throw new Error("Update this hub before changing pins.");
      const result = await hub.request(`${pinPath}/checked`, { method: "PUT", body: { changes, expected }, signal });
      const saved = pinSnapshot(result);
      if (!saved.patch || !Array.isArray(result.conflicts) ||
          result.conflicts.some(key => typeof key !== "string" || !Object.hasOwn(changes, key))) {
        throw new Error("Invalid pin confirmation");
      }
      const conflicts = new Set(result.conflicts);
      for (const [key, value] of Object.entries(changes)) {
        if (conflicts.has(key) !== (Object.hasOwn(saved.pins, key) !== (value !== null))) {
          throw new Error("Hub did not confirm pin changes");
        }
      }
      return { ...saved, conflicts: [...conflicts] };
    },
    async recent(signal) {
      await pending;
      return recentItems(await hub.request(recentPath, { signal }));
    },
    async record(item, signal) { return write("POST", destination(item), signal); },
    async clearRecent(signal) {
      const remaining = await write("DELETE", undefined, signal);
      if (remaining.length) throw new Error("Hub did not confirm clearing recents");
    },
    async history(signal) {
      const data = await hub.request("/api/v1/history", { signal });
      if (!Array.isArray(data?.events)) throw new Error("History unavailable");
      const events = data.events.slice(0, 200).flatMap(item => {
        if (!item || typeof item.action !== "string" || typeof item.at !== "string" ||
            !Number.isFinite(Date.parse(item.at))) return [];
        const text = value => typeof value === "string" ? value : null;
        return [{ action: item.action, at: item.at, module: text(item.module), source: text(item.source) || "",
          initiator: text(item.initiator), detail: text(item.detail) || "" }];
      });
      return { audit_enabled: data.audit_enabled === true, partial: data.partial === true,
        truncated: data.truncated === true || data.events.length > 200, events };
    },
  });
}
