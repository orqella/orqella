import { mount, sameModuleDocument } from "./surfaces.js";
import { openRecoveryStore, MAX_CHECKPOINT } from "./recovery-store.js";

const uuid = value => typeof value === "string" && /^[a-f0-9-]{36}$/.test(value);
const scopeUuid = value => typeof value === "string"
  && /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(value)
  && value !== "00000000-0000-0000-0000-000000000000";
const digest = value => typeof value === "string" && /^[a-f0-9]{64}$/.test(value);
const schemaName = value => typeof value === "string" && /^[a-zA-Z0-9_.-]{1,96}$/.test(value);
const identifier = /^[A-Za-z0-9][A-Za-z0-9._-]{0,95}$/;
const board = /^(?!\.{1,2}$)[A-Za-z0-9._-]{1,80}$/;
const exact = (value, keys) => value && typeof value === "object" && !Array.isArray(value)
  && Object.keys(value).length === keys.length && keys.every(key => Object.hasOwn(value, key));
export function validatePurgeScope(value) {
  if (!exact(value, ["version", "installation", "approval", "generation", "device", "destination"])
      || value.version !== 1 || !scopeUuid(value.installation) || !scopeUuid(value.approval)
      || !scopeUuid(value.generation) || !scopeUuid(value.device)
      || !exact(value.destination, ["kind", "id"])
      || !["module", "app", "board"].includes(value.destination.kind)
      || typeof value.destination.id !== "string"
      || !(value.destination.kind === "board" ? board : identifier).test(value.destination.id)) {
    throw new Error("Draft purge scope could not be verified.");
  }
  return {
    version: 1, installation: value.installation, approval: value.approval,
    generation: value.generation, device: value.device,
    destination: { kind: value.destination.kind, id: value.destination.id },
  };
}
const scopeKey = value => JSON.stringify([
  "orqella-purge-scope-v1", value.installation, value.approval,
  value.generation, value.device, value.destination.kind, value.destination.id,
]);
export function sameScope(a, b) {
  if (a === undefined && b === undefined) return true;
  if (a === undefined || b === undefined) return false;
  try { return scopeKey(validatePurgeScope(a)) === scopeKey(validatePurgeScope(b)); }
  catch { return false; }
}

export function createRecovery({ hub, destination, notify, onPurge, verifiedScope, requirePurgeScope = false }) {
  if (typeof requirePurgeScope !== "boolean" || (onPurge !== undefined && typeof onPurge !== "function")) {
    throw new Error("Invalid draft recovery options.");
  }
  const initialScope = verifiedScope === undefined ? undefined : validatePurgeScope(verifiedScope);
  const store = openRecoveryStore();
  const source = uuid(history.state?.orqellaView) ? history.state.orqellaView : null;
  const candidates = [...new Set([source,
    ...(Array.isArray(history.state?.orqellaRecoverySources) ? history.state.orqellaRecoverySources : []),
  ].filter(uuid))];
  const activeMachine = history.state?.orqellaActiveMachine;
  // A reload or duplicated tab forks its writable slots. Only opaque view IDs
  // enter history; draft data, inner paths and submission IDs never do.
  const root = crypto.randomUUID();
  history.replaceState({ ...history.state, orqellaView: root, orqellaRecoverySources: candidates }, "");
  // Keep opaque ancestry until each document has acknowledged its next save.
  // Repeated reloads must not strand a checkpoint under an older writable root.
  const sources = store.list().then(rows => {
    const retained = candidates.filter(id => rows.some(row => row.root === id));
    if (history.state?.orqellaView === root) {
      history.replaceState({ ...history.state, orqellaRecoverySources: retained }, "");
    }
    return retained;
  });
  sources.catch(failure);
  const documents = new Set();
  const lifetime = new AbortController();
  // Keep a live view's checkpoint safe when a browser duplicates its history.
  // Without Web Locks, retain both copies rather than risk deleting live work.
  if (navigator.locks) void navigator.locks.request(`orqella-view:${root}`, () =>
    new Promise(resolve => {
      if (lifetime.signal.aborted) resolve();
      else lifetime.signal.addEventListener("abort", resolve, { once: true });
    })).catch(failure);
  const channel = new BroadcastChannel("orqella-view-recovery-v1");
  let closed = false, owner, pageScope = initialScope;
  const principal = hub.request("/api/v1/views/recovery").then(value => {
    if (!digest(value.owner)) throw new Error("Draft owner could not be verified.");
    if (Object.hasOwn(value, "purgeScope")) {
      const scope = validatePurgeScope(value.purgeScope);
      if (pageScope && !sameScope(scope, pageScope)) throw new Error("Draft purge scope changed.");
      pageScope = scope;
    } else if (requirePurgeScope && !pageScope) throw new Error("Draft purge scope could not be verified.");
    owner = value.owner;
    return owner;
  });
  principal.catch(failure);
  const machine = node => node === "local" ? destination.hub
    : node === destination.node ? destination.machine : node;
  const identity = JSON.stringify(destination);
  const dirty = () => [...documents].some(document => document.dirty);
  function failure(error) { if (!closed) notify(error.message || "Draft recovery is unavailable. Keep this view open."); }
  // Before-unload is a last-resort guard; saving occurs on meaningful edits.
  window.addEventListener("beforeunload", event => {
    if (!dirty()) return;
    event.preventDefault(); event.returnValue = "";
  }, { signal: lifetime.signal });
  const stableEpoch = () => store.epoch(owner, undefined, pageScope);
  async function requireStable(epoch) {
    if (pageScope && await store.purgeStatus(pageScope) !== "none") {
      throw new Error("Saved drafts were cleared or access ended.");
    }
    if (epoch !== await stableEpoch()) {
      throw new Error("Saved drafts were cleared or access ended.");
    }
  }
  async function purge(scope, broadcast = true) {
    if (Object.hasOwn(scope, "purgeScope")) {
      const value = validatePurgeScope(scope.purgeScope);
      for (const document of documents) {
        if (document.purgeScope && sameScope(document.purgeScope, value)) document.revoke();
      }
      const result = await store.purgeScope(value);
      if (broadcast) channel.postMessage({ type: "purge", purgeScope: value });
      try { onPurge?.({ purgeScope: value }); } catch (error) { failure(error); }
      return result;
    }
    for (const document of documents) {
      if (document.owner === scope.owner && (!scope.binding || document.binding === scope.binding)) document.revoke();
    }
    await store.invalidate(scope);
    if (broadcast) channel.postMessage({ type: "purge", ...scope });
    try { onPurge?.(scope); } catch (error) { failure(error); }
    return undefined;
  }
  channel.onmessage = ({ data }) => {
    if (data?.type !== "purge") return;
    if (Object.hasOwn(data, "purgeScope")) {
      let value;
      try { value = validatePurgeScope(data.purgeScope); } catch { return; }
      void purge({ purgeScope: value }, false).catch(failure);
      return;
    }
    if (digest(data.owner) && (!data.binding || digest(data.binding))) {
      void purge(data, false).catch(failure);
    }
  };

  function document(options) {
    if ((options.surface || "page") !== "page") return;
    const { node } = options;
    let module = options.module;
    const slot = JSON.stringify([machine(node.id), module.id, options.recoverySlot || "page"]);
    const id = `${root}:${slot}`;
    const life = new AbortController();
    let frame, port, busy = false, retired = false, paused = false, restored = false, epoch = 0;
    let schema, version, previous, stamp, queue = Promise.resolve();
    const record = {
      dirty: false,
      revoke() {
        retired = true;
        port?.postMessage({ type: "revoked" });
        port?.close(); life.abort();
      },
      bind(view) { frame = view.frame; },
      event(value) {
        if (value.type === "access") {
          if (module.recovery_id ? module.recovery_id !== value.module.recovery_id
            : module.permission_revision !== value.module.permission_revision) {
            if (record.owner) void purge(record.purgeScope
              ? { purgeScope: record.purgeScope } : { owner: record.owner, binding: record.binding }).catch(failure);
            else record.revoke();
          } else module = value.module;
        }
        if (value.type === "paused") paused = true;
        if (value.type === "resumed") paused = false;
        if (value.type === "replaced") { retired = true; port?.close(); }
        if (value.type === "unavailable") {
          // Only a terminal peer withdrawal/revocation may fence the whole
          // approval. Transient unavailability or a single-card failure keeps
          // the checkpoint for later verified revalidation.
          if (record.owner && value.withdrawal) {
            void purge(record.purgeScope
              ? { purgeScope: record.purgeScope } : { owner: record.owner, binding: record.binding }).catch(failure);
          } else record.revoke();
        }
        if (value.type === "closed" || value.type === "loading") {
          epoch++; busy = false; restored = false;
          port?.close(); port = undefined;
          if (value.type === "closed") { life.abort(); documents.delete(record); }
        }
      },
    };
    documents.add(record);
    async function verify() {
      await principal;
      const rows = await hub.target(node.id).modules(life.signal);
      const current = rows.find(row => row.id === module.id);
      if (!sameModuleDocument(module, current)) throw new Error("Draft belongs to a different installation.");
      const result = await hub.request("/api/v1/views/module/recovery", {
        method: "POST", signal: life.signal, body: {
          target: { node: node.id, machine: machine(node.id), module: module.id },
          expected: { instance: current.instance_id, grants: current.grant_ids },
        },
      });
      if (!digest(result.owner) || !digest(result.binding)) throw new Error("Could not verify draft identity.");
      let scope;
      if (Object.hasOwn(result, "purgeScope")) scope = validatePurgeScope(result.purgeScope);
      if (requirePurgeScope && !scope) throw new Error("Draft purge scope could not be verified.");
      if (pageScope) {
        if (!scope || !sameScope(scope, pageScope)) throw new Error("Draft purge scope could not be verified.");
      } else if (scope) pageScope = scope;
      module = current;
      return { owner: result.owner, binding: result.binding, ...(scope ? { purgeScope: scope } : {}) };
    }
    function reply(message) { if (!retired && port) port.postMessage(message); }
    window.addEventListener("message", event => {
      if (closed || retired || busy || port || paused || hub.state.phase !== "authorized" ||
          event.data?.type !== "orqella:view-state" || !event.ports[0] ||
          event.source !== frame?.contentWindow || !frame.isConnected) return;
      const url = new URL(frame.src);
      const origin = frame.sandbox.contains("allow-same-origin") ? url.origin : "null";
      if (event.origin !== origin || event.data.nonce !== new URLSearchParams(url.hash.slice(1)).get("__orqella_frame") ||
          !schemaName(event.data.schema) || !Number.isSafeInteger(event.data.version) || event.data.version < 1) return;
      busy = true;
      schema = event.data.schema; version = event.data.version;
      port = event.ports[0];
      const generation = epoch, connection = port;
      void (async () => {
        const verified = await verify();
        if (retired || closed || generation !== epoch) return;
        Object.assign(record, verified); owner = verified.owner;
        const fence = async () => record.purgeScope ? await store.purgeStatus(record.purgeScope) : "none";
        const epochOf = () => store.epoch(record.owner, record.binding, record.purgeScope);
        const storageEpoch = await epochOf();
        if (await fence() !== "none") throw new Error("Saved drafts were cleared.");
        const rows = await store.list();
        if (retired || closed || generation !== epoch) return;
        const priorIds = (await sources).map(source => `${source}:${slot}`);
        if (retired || closed || generation !== epoch) return;
        previous = [id, ...priorIds].map(id => rows.find(row => row.id === id && row.destination === identity)).find(Boolean);
        if (previous && (previous.owner !== record.owner || previous.binding !== record.binding ||
            !sameScope(previous.purgeScope, record.purgeScope) ||
            previous.schema !== schema || previous.version !== version)) {
          throw new Error("Saved draft identity, installation or schema changed. The saved copy has been retained.");
        }
        stamp = { owner: record.owner, binding: record.binding, schema, version,
          ...(record.purgeScope ? { purgeScope: record.purgeScope } : {}) };
        // Revalidate after the asynchronous disk read, before releasing contents.
        const fresh = await verify();
        if (fresh.owner !== record.owner || fresh.binding !== record.binding ||
            !sameScope(fresh.purgeScope, record.purgeScope)) throw new Error("Draft access changed.");
        if (await fence() !== "none" || storageEpoch !== await epochOf()) throw new Error("Saved drafts were cleared.");
        if (retired || closed || generation !== epoch) return;
        record.dirty = !!previous?.dirty;
        port.onmessage = ({ data }) => {
          if (retired || closed || generation !== epoch || !frame.isConnected || !data) return;
          if (data.type === "restored") {
            restored = data.ok === true;
            if (!restored) failure(new Error("This app could not restore its draft. The saved copy is retained."));
            return;
          }
          if (!restored || !["save", "discard"].includes(data.type) || !Number.isSafeInteger(data.id)) return;
          if (data.type === "save") record.dirty = true; // Guard pending or rejected writes.
          // Bound outstanding writes as well as stored bytes.
          if (busy) { reply({ id: data.id, error: "A checkpoint is already being saved." }); return; }
          busy = true;
          const savedStamp = stamp, savedPrevious = previous;
          const respond = message => { if (generation === epoch && connection === port) reply(message); };
          queue = queue.then(async () => {
            if (retired || closed || generation !== epoch) return;
            if (data.type === "discard") {
              await store.remove(row => row.id === id && row.owner === record.owner
                && sameScope(row.purgeScope, record.purgeScope));
              if (savedPrevious && savedPrevious.root !== root && navigator.locks) {
                await navigator.locks.request(`orqella-view:${savedPrevious.root}`, { ifAvailable: true }, lock =>
                  lock && store.remove(row => row.id === savedPrevious.id && row.owner === record.owner
                    && sameScope(row.purgeScope, record.purgeScope)));
              }
              previous = undefined; record.dirty = false;
            } else {
              const json = JSON.stringify(data.state);
              if (typeof json !== "string" || new TextEncoder().encode(json).length > MAX_CHECKPOINT ||
                  typeof data.dirty !== "boolean") throw new Error("Draft exceeds the 256 KiB checkpoint limit.");
              const checkpoint = {
                id, root, slot, destination: identity, machine: machine(node.id), module: module.id,
                ...savedStamp, state: JSON.parse(json), dirty: data.dirty, updated: Date.now(),
              };
              const write = prior => {
                if (retired || closed || generation !== epoch) throw new Error("Checkpoint document retired.");
                return store.put(checkpoint, prior, storageEpoch);
              };
              if (savedPrevious && savedPrevious.root !== root && navigator.locks) {
                await navigator.locks.request(`orqella-view:${savedPrevious.root}`, { ifAvailable: true },
                  lock => write(lock ? savedPrevious.id : undefined));
              } else await write();
              if (retired || closed || generation !== epoch) return;
              previous = undefined; record.dirty = data.dirty;
            }
            respond({ id: data.id, ok: true });
          }).catch(error => { failure(error); respond({ id: data.id, error: error.message }); })
            .finally(() => { if (generation === epoch) busy = false; });
        };
        busy = false;
        reply({ type: "restore", state: previous?.state ?? null, dirty: !!previous?.dirty, maxBytes: MAX_CHECKPOINT });
      })().catch(error => {
        if (generation !== epoch) { connection.close(); return; }
        failure(error); reply({ type: "error", error: error.message });
        port?.close(); port = undefined; busy = false;
      });
    }, { signal: life.signal });
    return record;
  }
  return {
    document, dirty,
    activeMachine,
    select(node) {
      history.replaceState({ ...history.state, orqellaActiveMachine: node }, "");
    },
    async members(moduleId, currentNode, signal, recoverySlot = "page") {
      const roots = await sources;
      if (!roots.length) return [];
      await principal;
      const token = await stableEpoch();
      await requireStable(token);
      const rows = (await store.list()).filter(row => roots.includes(row.root) && row.owner === owner &&
        row.destination === identity && row.module === moduleId && row.machine !== machine(currentNode) &&
        sameScope(row.purgeScope, pageScope) &&
        row.slot === JSON.stringify([row.machine, moduleId, recoverySlot]));
      await requireStable(token);
      if (!rows.length) return [];
      const nodes = await hub.nodes(signal), members = [];
      for (const row of rows.slice(0, 16)) {
        const id = row.machine === destination.hub ? "local" : row.machine;
        if (members.some(member => member.node.id === id)) continue;
        const node = nodes.find(node => node.id === id && !node.access_denied);
        if (!node) continue;
        try {
          const module = (await hub.target(id).modules(signal)).find(module => module.id === moduleId &&
            module.enabled && module.has_page && module.instances?.navigation === 1);
          if (!module) continue;
          const checked = await hub.request("/api/v1/views/module/recovery", {
            method: "POST", signal, body: { target: { node: id, machine: row.machine, module: moduleId },
              expected: { instance: module.instance_id, grants: module.grant_ids } },
          });
          let checkedScope;
          if (Object.hasOwn(checked, "purgeScope")) checkedScope = validatePurgeScope(checked.purgeScope);
          if (pageScope && (!checkedScope || !sameScope(checkedScope, pageScope))) {
            throw new Error("Draft purge scope could not be verified.");
          }
          if (checked.owner === owner && checked.binding === row.binding
              && sameScope(checkedScope ?? pageScope, row.purgeScope)) members.push({ node, module });
          else notify("A saved machine's installation or access changed. Its draft was not restored.");
        } catch { if (!signal.aborted) notify("A saved machine could not be verified. Its checkpoint is retained."); }
      }
      signal.throwIfAborted();
      await requireStable(token);
      return members;
    },
    async discardAll() {
      await principal;
      await purge({ owner });
      notify("Saved drafts for this signed-in owner were cleared on this device.");
    },
    async forgetScope(value) {
      const scope = validatePurgeScope(value);
      return purge({ purgeScope: scope });
    },
    async saved() {
      await principal;
      const token = await stableEpoch();
      await requireStable(token);
      const rows = (await store.list()).filter(row => row.owner === owner && row.destination === identity
        && row.root !== root && sameScope(row.purgeScope, pageScope));
      await requireStable(token);
      return rows.map(({ root, updated, machine, module }) => ({ root, updated, machine, module }));
    },
    restore(root) {
      if (!uuid(root)) return;
      if (dirty() && !confirm("Reopen this view to recover a saved draft? Current checkpointed drafts will remain saved.")) return;
      history.replaceState({ ...history.state, orqellaView: root, orqellaRecoverySources: [] }, "");
      location.reload();
    },
    close() {
      closed = true; lifetime.abort(); channel.close();
      for (const record of documents) record.event({ type: "closed" });
      void store.close().catch(() => {});
    },
  };
}

export function mountRecoverable(container, options) {
  const record = options.recovery?.document(options);
  const view = mount(container, {
    ...options, viewState: !!record,
    onEvent(event) { record?.event(event); options.onEvent?.(event); },
  });
  record?.bind(view);
  return view;
}
