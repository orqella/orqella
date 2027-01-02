import { openRecoveryStore } from "/__orqella/view-assets/recovery-store.js";

const UUID = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/;
const ZERO = "00000000-0000-0000-0000-000000000000";
const IDENTIFIER = /^[A-Za-z0-9][A-Za-z0-9._-]{0,95}$/;
const BOARD = /^(?!\.{1,2}$)[A-Za-z0-9._-]{1,80}$/;
const uuid = value => typeof value === "string" && UUID.test(value) && value !== ZERO;
const exact = (value, keys) => value && typeof value === "object" && !Array.isArray(value)
  && Object.keys(value).length === keys.length && keys.every(key => Object.hasOwn(value, key));

function validateScope(value) {
  if (!exact(value, ["version", "installation", "approval", "generation", "device", "destination"])
      || value.version !== 1 || !uuid(value.installation) || !uuid(value.approval)
      || !uuid(value.generation) || !uuid(value.device)
      || !exact(value.destination, ["kind", "id"])
      || !["module", "app", "board"].includes(value.destination.kind)
      || typeof value.destination.id !== "string"
      || !(value.destination.kind === "board" ? BOARD : IDENTIFIER).test(value.destination.id)) {
    throw new Error("Invalid native purge scope.");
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
function sameScope(a, b) {
  try { return scopeKey(validateScope(a)) === scopeKey(validateScope(b)); }
  catch { return false; }
}

window.__orqellaNativePurge = async value => {
  const scope = validateScope(value);
  const store = openRecoveryStore();
  try {
    const result = await store.purgeScope(scope);
    if (!result || result.state !== "cleared" || !sameScope(result.scope, scope)) {
      throw new Error("Native purge did not clear the exact scope.");
    }
    return { ok: true, state: "cleared", scope: result.scope };
  } finally {
    try { await store.close(); } catch {}
  }
};
window.__orqellaNativePurgeReady = true;
