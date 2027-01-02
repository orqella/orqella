import { openRecoveryStore, MAX_CHECKPOINT } from "./recovery-store.js";

const uuid = value => typeof value === "string" && /^[a-f0-9-]{36}$/.test(value);
const scopeUuid = value => typeof value === "string"
  && /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(value)
  && value !== "00000000-0000-0000-0000-000000000000";
const digest = value => typeof value === "string" && /^[a-f0-9]{64}$/.test(value);
const identifier = /^[A-Za-z0-9][A-Za-z0-9._-]{0,95}$/;
const board = /^(?!\.{1,2}$)[A-Za-z0-9._-]{1,80}$/;
const exact = (value, keys) => value && typeof value === "object" && !Array.isArray(value)
  && Object.keys(value).length === keys.length && keys.every(key => Object.hasOwn(value, key));

function validatePurgeScope(value) {
  if (!exact(value, ["version", "installation", "approval", "generation", "device", "destination"])
      || value.version !== 1 || !scopeUuid(value.installation) || !scopeUuid(value.approval)
      || !scopeUuid(value.generation) || !scopeUuid(value.device)
      || !exact(value.destination, ["kind", "id"])
      || !["module", "app", "board"].includes(value.destination.kind)
      || typeof value.destination.id !== "string"
      || !(value.destination.kind === "board" ? board : identifier).test(value.destination.id)) {
    throw new Error("Checkpoint purge scope could not be verified.");
  }
  return {
    version: 1, installation: value.installation, approval: value.approval,
    generation: value.generation, device: value.device,
    destination: { kind: value.destination.kind, id: value.destination.id },
  };
}
const scopeKey = scope => JSON.stringify([
  "orqella-purge-scope-v1", scope.installation, scope.approval,
  scope.generation, scope.device, scope.destination.kind, scope.destination.id,
]);
function sameScope(a, b) {
  if (a === undefined && b === undefined) return true;
  if (a === undefined || b === undefined) return false;
  try { return scopeKey(validatePurgeScope(a)) === scopeKey(validatePurgeScope(b)); }
  catch { return false; }
}

// The owner must come from a verified session, not a bookmark or saved record.
export async function clearCheckpoints(owner) {
  if (!digest(owner)) throw new Error("Draft owner could not be verified.");
  const store = openRecoveryStore();
  try {
    await store.invalidate({ owner });
    const channel = new BroadcastChannel("orqella-view-recovery-v1");
    channel.postMessage({ type: "purge", owner });
    channel.close();
  } finally { await store.close(); }
}

// Permanent exact-approval revocation/Forget fence and purge. This does not
// replace the slot-only explicit discard operation in checkpoint handles.
export async function clearCheckpointScope(value) {
  const scope = validatePurgeScope(value);
  const store = openRecoveryStore();
  try {
    const result = await store.purgeScope(scope);
    const channel = new BroadcastChannel("orqella-view-recovery-v1");
    channel.postMessage({ type: "purge", purgeScope: scope });
    channel.close();
    return result;
  } finally { await store.close(); }
}

// Trusted-host checkpoint manager. verify must validate principal, machine and
// access; application restore must validate schema and all resource identities.
// Neither saved identifiers nor this store confer permission to issue a request.
export function createCheckpoints({ verify, namespace, notify = () => {}, requirePurgeScope = false }) {
  if (!/^[a-zA-Z0-9_.-]{1,96}$/.test(namespace)) throw new Error("Invalid checkpoint namespace.");
  if (typeof requirePurgeScope !== "boolean") throw new Error("Invalid checkpoint options.");
  const store = openRecoveryStore(), life = new AbortController();
  const historyKey = `orqellaCheckpoint:${namespace}`;
  const prior = history.state?.[historyKey];
  const roots = [...new Set((Array.isArray(prior) ? prior : []).filter(uuid))];
  const root = crypto.randomUUID(), slots = new Map();
  history.replaceState({ ...history.state, [historyKey]: [root, ...roots] }, "");
  let closed = false, owner, verifiedScope;
  const report = error => { if (!closed) notify(error.message); };
  const sources = store.list().then(rows => {
    const retained = roots.filter(root => rows.some(row => row.root === root));
    if (history.state?.[historyKey]?.[0] === root) {
      history.replaceState({ ...history.state, [historyKey]: [root, ...retained] }, "");
    }
    return retained;
  });
  sources.catch(report);
  if (navigator.locks) void navigator.locks.request(`orqella-view:${root}`, () =>
    new Promise(resolve => {
      if (life.signal.aborted) resolve();
      else life.signal.addEventListener("abort", resolve, { once: true });
    })).catch(report);
  const channel = new BroadcastChannel("orqella-view-recovery-v1");
  function retire(scope) {
    if (Object.hasOwn(scope, "purgeScope")) {
      for (const slot of slots.values()) {
        if (slot.purgeScope && sameScope(slot.purgeScope, scope.purgeScope)) slot.retired = true;
      }
      return;
    }
    for (const slot of slots.values()) {
      if (slot.owner === scope.owner && (!scope.binding || slot.binding === scope.binding)) slot.retired = true;
    }
  }
  channel.onmessage = ({ data }) => {
    if (data?.type !== "purge") return;
    if (Object.hasOwn(data, "purgeScope")) {
      try { retire({ purgeScope: validatePurgeScope(data.purgeScope) }); } catch {}
      return;
    }
    if (digest(data.owner) && (!data.binding || digest(data.binding))) retire(data);
  };
  async function purge(scope) {
    retire(scope);
    if (scope.purgeScope) {
      const value = validatePurgeScope(scope.purgeScope);
      const result = await store.purgeScope(value);
      channel.postMessage({ type: "purge", purgeScope: value });
      return result;
    }
    await store.invalidate(scope);
    channel.postMessage({ type: "purge", ...scope });
    return undefined;
  }
  async function check(key) {
    if (closed) throw new Error("Checkpoint manager is closed.");
    const result = await verify(key);
    if (!digest(result?.owner) || typeof result.binding !== "string" || !result.binding) {
      throw new Error("Checkpoint identity could not be verified.");
    }
    let purgeScope;
    if (Object.hasOwn(result, "purgeScope")) purgeScope = validatePurgeScope(result.purgeScope);
    else if (requirePurgeScope) throw new Error("Checkpoint purge scope is required for remembered access.");
    if (owner && owner !== result.owner) throw new Error("Checkpoint owner changed.");
    if (owner !== undefined && !sameScope(verifiedScope, purgeScope)) throw new Error("Checkpoint access changed.");
    owner = result.owner;
    verifiedScope = purgeScope;
    return { ...result, ...(purgeScope ? { purgeScope } : {}) };
  }
  async function open(key, { schema, version = 1, restore }) {
    if (slots.has(key)) throw new Error("Checkpoint slot is already open.");
    const slot = { retired: false }, id = `${root}:${namespace}:${key}`;
    slots.set(key, slot);
    try {
      Object.assign(slot, await check(key));
      const fence = async () => slot.purgeScope ? await store.purgeStatus(slot.purgeScope) : "none";
      const epochOf = () => store.epoch(slot.owner, slot.binding, slot.purgeScope);
      const epoch = await epochOf();
      if (await fence() !== "none") throw new Error("Saved drafts were cleared or access ended.");
      const rows = await store.list(), priorRoots = await sources;
      let previous = priorRoots.map(root => rows.find(row =>
        row.root === root && row.slot === key && row.destination === namespace)).find(Boolean);
      if (previous && (previous.owner !== slot.owner || previous.binding !== slot.binding
          || !sameScope(previous.purgeScope, slot.purgeScope)
          || previous.schema !== schema || previous.version !== version)) {
        throw new Error("Saved draft identity or schema changed. The saved copy is retained.");
      }
      const fresh = await check(key);
      if (fresh.binding !== slot.binding || fresh.owner !== slot.owner
          || !sameScope(fresh.purgeScope, slot.purgeScope) || slot.retired || closed
          || await fence() !== "none" || epoch !== await epochOf()) {
        throw new Error("Checkpoint access changed.");
      }
      if (!await restore(previous?.state ?? null, { explicit: false })) throw new Error("Saved draft could not be restored. Its copy is retained.");
      let pending, writing;
      function save(state, { dirty = true } = {}) {
        let json;
        try {
          json = JSON.stringify(state);
          if (typeof json !== "string" || new TextEncoder().encode(json).length > MAX_CHECKPOINT) {
            throw new Error("Draft exceeds the 256 KiB checkpoint limit. Keep this view open.");
          }
        } catch (error) { report(error); return Promise.reject(error); }
        pending = { state: JSON.parse(json), dirty };
        writing ??= (async () => {
          while (pending) {
            const snapshot = pending; pending = undefined;
            const record = { ...snapshot, id, root, slot: key, destination: namespace,
              machine: slot.machine || "", module: namespace, owner: slot.owner, binding: slot.binding,
              ...(slot.purgeScope ? { purgeScope: slot.purgeScope } : {}),
              schema, version, updated: Date.now() };
            const write = prior => {
              if (closed || slot.retired) throw new Error("Saved drafts were cleared or access ended. Reopen this view.");
              return store.put(record, prior, epoch);
            };
            if (previous && navigator.locks) {
              await navigator.locks.request(`orqella-view:${previous.root}`, { ifAvailable: true },
                lock => write(lock ? previous.id : undefined));
            } else await write();
            previous = undefined;
          }
        })().catch(error => { report(error); throw error; }).finally(() => { writing = undefined; });
        return writing;
      }
      async function savedRows() {
        const requireAccess = async result => {
          if (result.owner !== slot.owner || result.binding !== slot.binding
              || !sameScope(result.purgeScope, slot.purgeScope) || slot.retired || closed
              || await fence() !== "none" || epoch !== await epochOf()) {
            throw new Error("Checkpoint access changed.");
          }
        };
        await requireAccess(await check(key));
        const rows = (await store.list()).filter(row => row.destination === namespace && row.slot === key
          && row.owner === slot.owner && row.binding === slot.binding
          && sameScope(row.purgeScope, slot.purgeScope) && row.schema === schema
          && row.version === version && row.id !== id);
        await requireAccess(await check(key));
        return rows;
      }
      return {
        save,
        async saved() {
          return (await savedRows()).filter(row => row.dirty && row.id !== previous?.id)
            .sort((a, b) => b.updated - a.updated)
            .map(({ id, updated }) => ({ id, updated }));
        },
        async restore(id) {
          await writing;
          const row = (await savedRows()).find(row => row.id === id);
          if (!row) throw new Error("Saved draft is no longer available for this view.");
          if (await fence() !== "none" || epoch !== await epochOf()) throw new Error("Checkpoint access changed.");
          if (!await restore(row.state, { explicit: true })) {
            throw new Error("Saved draft could not be restored. Its copy is retained.");
          }
          // Application code merges or preserves conflicting in-memory work.
          // The selected source is consumed only by a later successful save,
          // and never while another live view owns its root.
          previous = row;
        },
      };
    } catch (error) { slot.retired = true; report(error); throw error; }
  }
  return {
    open,
    async clearOwner() {
      if (!owner) throw new Error("Draft owner has not been verified.");
      await purge({ owner });
    },
    async clearScope(value) {
      if (!owner) throw new Error("Draft owner has not been verified.");
      const scope = validatePurgeScope(value);
      return purge({ purgeScope: scope });
    },
    async close() {
      closed = true; life.abort(); channel.close();
      for (const slot of slots.values()) slot.retired = true;
      await store.close();
    },
  };
}
