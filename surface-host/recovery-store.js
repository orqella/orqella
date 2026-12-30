// Device-local storage only. Transactions serialize writers from independent
// windows. Capacity failure preserves every existing checkpoint.
const LIMIT = 8 * 1024 * 1024;
export const MAX_CHECKPOINT = 256 * 1024;
export function openRecoveryStore() {
  const opened = new Promise((resolve, reject) => {
    const request = indexedDB.open("orqella-view-recovery-v1", 2);
    request.onupgradeneeded = () => {
      if (!request.result.objectStoreNames.contains("views")) request.result.createObjectStore("views", { keyPath: "id" });
      request.result.createObjectStore("epochs", { keyPath: "id" });
    };
    request.onsuccess = () => {
      request.result.onversionchange = () => request.result.close();
      resolve(request.result);
    };
    request.onerror = () => reject(new Error("Draft storage is unavailable."));
    request.onblocked = () => reject(new Error("Close older Orqella views to enable draft storage."));
  });
  opened.catch(() => {}); // Report through the requesting view, not an unhandled rejection.
  async function transact(write, change) {
    const db = await opened;
    return new Promise((resolve, reject) => {
      const tx = db.transaction(["views", "epochs"], write ? "readwrite" : "readonly");
      const store = tx.objectStore("views");
      const request = store.getAll();
      const epochs = tx.objectStore("epochs");
      const revisions = epochs.getAll();
      let result, failure;
      revisions.onsuccess = () => {
        try { result = change(request.result, store, revisions.result, epochs); }
        catch (error) { failure = error; tx.abort(); }
      };
      tx.oncomplete = () => resolve(result);
      tx.onabort = tx.onerror = () => reject(failure || new Error("Could not save draft. Keep this view open."));
    });
  }
  const key = (owner, binding) => JSON.stringify([owner, binding || null]);
  const stamp = (rows, owner, binding) => JSON.stringify([
    rows.find(row => row.id === key(owner))?.value || null,
    rows.find(row => row.id === key(owner, binding))?.value || null,
  ]);
  return {
    list: () => transact(false, rows => rows),
    epoch: (owner, binding) => transact(false, (_rows, _store, epochs) => stamp(epochs, owner, binding)),
    put: (record, previous, expectedEpoch) => transact(true, (rows, store, epochs) => {
      if (expectedEpoch !== undefined && expectedEpoch !== stamp(epochs, record.owner, record.binding)) {
        throw new Error("Saved drafts were cleared. Reopen this view before saving new drafts.");
      }
      const bytes = new TextEncoder().encode(JSON.stringify(record)).length;
      if (bytes > MAX_CHECKPOINT + 16384) throw new Error("Draft is too large to checkpoint.");
      // Move a successfully restored checkpoint only when a new complete copy
      // is safely committed. A failed restore never consumes the previous copy.
      const retire = rows.find(row => row.id === previous && row.binding === record.binding);
      const rest = rows.filter(row => row.id !== record.id && row !== retire);
      if (rest.length >= 128 || rest.reduce((sum, row) => sum + row.bytes, bytes) > LIMIT) {
        throw new Error("Draft storage is full. Discard a saved draft or keep this view open.");
      }
      if (retire) store.delete(retire.id);
      store.put({ ...record, bytes });
    }),
    remove: predicate => transact(true, (rows, store) => {
      for (const row of rows) if (predicate(row)) store.delete(row.id);
    }),
    invalidate: scope => transact(true, (rows, store, _revisions, epochs) => {
      epochs.put({ id: key(scope.owner, scope.binding), value: crypto.randomUUID() });
      for (const row of rows) {
        if (row.owner === scope.owner && (!scope.binding || row.binding === scope.binding)) store.delete(row.id);
      }
    }),
    close: async () => (await opened).close(),
  };
}
