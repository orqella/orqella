// Device-local storage only. Transactions serialize writers from independent
// windows. Capacity failure preserves every existing checkpoint.
const LIMIT = 8 * 1024 * 1024;
export const MAX_CHECKPOINT = 256 * 1024;
const UUID = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/;
const IDENTIFIER = /^[A-Za-z0-9][A-Za-z0-9._-]{0,95}$/;
const BOARD = /^(?!\.{1,2}$)[A-Za-z0-9._-]{1,80}$/;
const ZERO = "00000000-0000-0000-0000-000000000000";

const uuid = value => typeof value === "string" && UUID.test(value) && value !== ZERO;
const exact = (value, keys) => value && typeof value === "object" && !Array.isArray(value)
  && Object.keys(value).length === keys.length && keys.every(key => Object.hasOwn(value, key));
const invalidScope = () => new Error("Invalid checkpoint purge scope.");
const damaged = () => new Error("Saved draft purge state is damaged. Keep existing drafts until storage is repaired.");
const cleared = () => new Error("Saved drafts were cleared. Reopen this view before saving new drafts.");

function validatePurgeScope(value) {
  if (!exact(value, ["version", "installation", "approval", "generation", "device", "destination"])
      || value.version !== 1 || !uuid(value.installation) || !uuid(value.approval)
      || !uuid(value.generation) || !uuid(value.device)
      || !exact(value.destination, ["kind", "id"])
      || !["module", "app", "board"].includes(value.destination.kind)
      || typeof value.destination.id !== "string"
      || !(value.destination.kind === "board" ? BOARD : IDENTIFIER).test(value.destination.id)) {
    throw invalidScope();
  }
  return Object.freeze({
    version: 1, installation: value.installation, approval: value.approval,
    generation: value.generation, device: value.device,
    destination: Object.freeze({ kind: value.destination.kind, id: value.destination.id }),
  });
}
const scopeKey = scope => JSON.stringify([
  "orqella-purge-scope-v1", scope.installation, scope.approval,
  scope.generation, scope.device, scope.destination.kind, scope.destination.id,
]);
const cloneScope = scope => ({ ...scope, destination: { ...scope.destination } });
function rowScopeKey(row) {
  if (!row || typeof row !== "object" || !Object.hasOwn(row, "purgeScope")) return null;
  try { return scopeKey(validatePurgeScope(row.purgeScope)); }
  catch { return null; }
}
function validOrigin(record) {
  return exact(record, ["version", "id", "scope", "epoch", "state", "generation", "updated"])
    && record.version === 1 && record.id === "origin" && record.scope === null
    && uuid(record.epoch) && ["pending", "cleared"].includes(record.state)
    && Number.isSafeInteger(record.generation) && record.generation >= 1
    && typeof record.updated === "number";
}
function validPurge(record) {
  if (!exact(record, ["version", "id", "scope", "epoch", "state", "updated"])
      || record.version !== 1 || !uuid(record.epoch)
      || !["pending", "cleared"].includes(record.state)
      || typeof record.updated !== "number") return false;
  try { return record.id === scopeKey(validatePurgeScope(record.scope)); }
  catch { return false; }
}
function initialOrigin() {
  return { version: 1, id: "origin", scope: null, epoch: crypto.randomUUID(),
    state: "cleared", generation: 1, updated: Date.now() };
}

export function openRecoveryStore() {
  const opened = new Promise((resolve, reject) => {
    const request = indexedDB.open("orqella-view-recovery-v1", 3);
    request.onupgradeneeded = () => {
      const db = request.result;
      if (!db.objectStoreNames.contains("views")) db.createObjectStore("views", { keyPath: "id" });
      if (!db.objectStoreNames.contains("epochs")) db.createObjectStore("epochs", { keyPath: "id" });
      if (!db.objectStoreNames.contains("purges")) db.createObjectStore("purges", { keyPath: "id" });
    };
    request.onsuccess = () => {
      request.result.onversionchange = () => request.result.close();
      resolve(request.result);
    };
    request.onerror = () => reject(new Error("Draft storage is unavailable."));
    request.onblocked = () => reject(new Error("Close older Orqella views to enable draft storage."));
  });
  const ready = opened.then(db => new Promise((resolve, reject) => {
    const tx = db.transaction("purges", "readwrite");
    const store = tx.objectStore("purges");
    const current = store.get("origin");
    current.onsuccess = () => { if (!current.result) store.put(initialOrigin()); };
    tx.oncomplete = () => resolve(db);
    tx.onabort = tx.onerror = () => reject(new Error("Draft storage is unavailable."));
  }));
  opened.catch(() => {}); // Report through the requesting view, not an unhandled rejection.
  ready.catch(() => {});
  async function transact(write, change) {
    const db = await ready;
    return new Promise((resolve, reject) => {
      const tx = db.transaction(["views", "epochs", "purges"], write ? "readwrite" : "readonly");
      const views = tx.objectStore("views"), epochs = tx.objectStore("epochs"), purges = tx.objectStore("purges");
      const rows = views.getAll(), revisions = epochs.getAll(), fences = purges.getAll();
      let result, failure;
      fences.onsuccess = () => {
        try {
          result = change(rows.result, views, revisions.result, epochs, fences.result, purges);
        } catch (error) { failure = error; tx.abort(); }
      };
      tx.oncomplete = () => resolve(result);
      tx.onabort = tx.onerror = () => reject(failure || new Error("Could not save draft. Keep this view open."));
    });
  }
  const key = (owner, binding) => JSON.stringify([owner, binding || null]);
  const legacyStamp = (rows, owner, binding) => JSON.stringify([
    rows.find(row => row.id === key(owner))?.value || null,
    rows.find(row => row.id === key(owner, binding))?.value || null,
  ]);
  const originRecord = fences => {
    const record = fences.find(row => row.id === "origin");
    if (!validOrigin(record)) throw damaged();
    return record;
  };
  const scopeRecord = (fences, scope) => {
    const id = scopeKey(scope), record = fences.find(row => row.id === id);
    if (record && !validPurge(record)) throw damaged();
    return record;
  };
  const stamp = (epochs, fences, owner, binding, scope, fence) => {
    const origin = originRecord(fences);
    return JSON.stringify([
      "orqella-view-recovery-epoch-v2",
      legacyStamp(epochs, owner, binding),
      [origin.epoch, origin.state, origin.generation],
      scope ? [scopeKey(scope), fence?.state ?? "none", fence?.epoch ?? null] : null,
    ]);
  };

  async function beginPurge(value) {
    const scope = validatePurgeScope(value);
    return transact(true, (_rows, _views, _epochs, _store, fences, purges) => {
      const current = scopeRecord(fences, scope);
      if (current) return { state: current.state, scope: cloneScope(scope) };
      purges.put({ version: 1, id: scopeKey(scope), scope: cloneScope(scope),
        epoch: crypto.randomUUID(), state: "pending", updated: Date.now() });
      return { state: "pending", scope: cloneScope(scope) };
    });
  }

  // Returns the immutable operation token (the origin epoch) for this pending
  // explicit whole-origin purge. Repeated calls while pending share that token;
  // a new explicit operation rotates it once the previous operation is cleared.
  async function beginOriginPurge() {
    return transact(true, (_rows, _views, _epochs, _store, fences, purges) => {
      const current = originRecord(fences);
      if (current.state === "pending") return { state: "pending", token: current.epoch };
      const token = crypto.randomUUID();
      purges.put({ ...current, epoch: token, state: "pending",
        generation: current.generation + 1, updated: Date.now() });
      return { state: "pending", token };
    });
  }

  return {
    list: () => transact(false, rows => rows),
    async epoch(owner, binding, purgeScope) {
      let scope;
      if (purgeScope !== undefined) scope = validatePurgeScope(purgeScope);
      return transact(false, (_rows, _views, epochs, _store, fences) => {
        if (originRecord(fences).state === "pending") throw cleared();
        return stamp(epochs, fences, owner, binding, scope, scope ? scopeRecord(fences, scope) : undefined);
      });
    },
    async put(record, previous, expectedEpoch) {
      let scope;
      if (!record || typeof record !== "object" || Array.isArray(record)) {
        throw new Error("Invalid checkpoint record.");
      }
      if (Object.hasOwn(record, "purgeScope")) scope = validatePurgeScope(record.purgeScope);
      if (scope && expectedEpoch === undefined) throw new Error("Scoped drafts require a verified epoch.");
      return transact(true, (rows, views, epochs, _store, fences) => {
        const origin = originRecord(fences);
        if (origin.state === "pending" || (origin.generation > 1 && expectedEpoch === undefined)) throw cleared();
        const fence = scope ? scopeRecord(fences, scope) : undefined;
        if (fence) throw cleared();
        const expected = stamp(epochs, fences, record.owner, record.binding, scope, fence);
        if (expectedEpoch !== undefined && expectedEpoch !== expected) throw cleared();
        const stored = scope ? { ...record, purgeScope: cloneScope(scope) } : { ...record };
        const bytes = new TextEncoder().encode(JSON.stringify(stored)).length;
        if (bytes > MAX_CHECKPOINT + 16384) throw new Error("Draft is too large to checkpoint.");
        const scopeId = scope ? scopeKey(scope) : undefined;
        const sameIdentity = row => row.owner === record.owner && row.binding === record.binding
          && (Object.hasOwn(row, "purgeScope") ? scopeId !== undefined && rowScopeKey(row) === scopeId : scopeId === undefined);
        const existing = rows.find(row => row.id === record.id);
        if (existing && !sameIdentity(existing)) {
          throw new Error("Saved draft id belongs to a different owner, binding or purge scope.");
        }
        // Move a successfully restored checkpoint only when a new complete copy
        // is safely committed. A failed restore never consumes the previous copy.
        // Replacement is exact: owner, binding and purgeScope (scoped vs unscoped) must match.
        const retire = rows.find(row => row.id === previous && sameIdentity(row));
        const rest = rows.filter(row => row.id !== record.id && row !== retire);
        if (rest.length >= 128 || rest.reduce((sum, row) => sum + row.bytes, bytes) > LIMIT) {
          throw new Error("Draft storage is full. Discard a saved draft or keep this view open.");
        }
        if (retire) views.delete(retire.id);
        views.put({ ...stored, bytes });
      });
    },
    remove: predicate => transact(true, (rows, views) => {
      for (const row of rows) if (predicate(row)) views.delete(row.id);
    }),
    invalidate: scope => transact(true, (rows, views, _revisions, epochs) => {
      epochs.put({ id: key(scope.owner, scope.binding), value: crypto.randomUUID() });
      for (const row of rows) {
        if (row.owner === scope.owner && (!scope.binding || row.binding === scope.binding)) views.delete(row.id);
      }
    }),
    beginPurge,
    async purgeScope(value) {
      const scope = validatePurgeScope(value);
      await beginPurge(scope);
      return transact(true, (rows, views, _epochs, _store, fences, purges) => {
        const current = scopeRecord(fences, scope);
        if (!current) throw damaged();
        const id = scopeKey(scope);
        for (const row of rows) if (rowScopeKey(row) === id) views.delete(row.id);
        if (current.state !== "cleared") {
          purges.put({ ...current, state: "cleared", updated: Date.now() });
        }
        return { state: "cleared", scope: cloneScope(scope),
          unscopedRetained: rows.filter(row => rowScopeKey(row) === null).length };
      });
    },
    async purgeStatus(value) {
      const scope = validatePurgeScope(value);
      return transact(false, (_rows, _views, _epochs, _store, fences) =>
        scopeRecord(fences, scope)?.state ?? "none");
    },
    beginOriginPurge,
    // Retries must pass the persisted beginOriginPurge token. Same-token
    // completions are idempotent and never delete rows written after clearing.
    // Omitting the token starts or joins an explicit new origin purge operation.
    async purgeOrigin(token) {
      let expected;
      if (token === undefined) expected = (await beginOriginPurge()).token;
      else {
        if (!uuid(token)) throw new Error("Invalid checkpoint origin purge token.");
        expected = token;
      }
      return transact(true, (rows, views, _epochs, _store, fences, purges) => {
        const current = originRecord(fences);
        if (current.epoch !== expected) throw new Error("Checkpoint origin purge operation is stale.");
        if (current.state === "cleared") return { state: "cleared", token: expected };
        for (const row of rows) views.delete(row.id);
        purges.put({ ...current, state: "cleared", updated: Date.now() });
        return { state: "cleared", token: expected };
      });
    },
    close: async () => (await ready).close(),
  };
}
