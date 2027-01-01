// Scoped Surface Host startup. The adapter is injected only into this trusted
// top-level document; modules cannot reach it and this module owns no Home UI.
import { createSession } from "./kit.js";
import { createRecovery, sameScope, validatePurgeScope } from "./recovery.js";
import { mountTabbed } from "./instance-tabs.js";
import { createMicrophone } from "./surfaces.js";

const DIGEST = /^[a-f0-9]{64}$/;
const REVISION = /^[a-f0-9]{64}$/;
const ORIGIN_ID = /^m-[a-f0-9]{16}$/;
// Kept <= the native attach deadline (10 s from native registration, which
// starts before this document) so a late native attach is never accepted
// after this JS timeout has already disposed the page.
const ATTACH_TIMEOUT_MS = 10000;
const exact = (value, keys) => value && typeof value === "object" && !Array.isArray(value)
  && Object.keys(value).length === keys.length && keys.every(key => Object.hasOwn(value, key));

function responseJSON(response) {
  if (!response?.ok) {
    const error = new Error(response ? `Scoped request failed (${response.status}).` : "Scoped transport unavailable.");
    if (response) error.status = response.status;
    throw error;
  }
  return response.json();
}

async function requestJSON(transport, path, { method = "GET", body, revision, signal } = {}) {
  const headers = { "X-Orqella": "1" };
  if (revision && path.startsWith("/api/v1/")) headers["X-Orqella-Session-Revision"] = revision;
  if (body !== undefined) headers["Content-Type"] = "application/json";
  return responseJSON(await transport(path, {
    method, headers, cache: "no-store", credentials: "same-origin", redirect: "error", signal,
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  }));
}

function currentModule(rows, id) {
  if (!Array.isArray(rows)) throw new Error("Module inventory is unavailable.");
  const module = rows.find(row => row?.id === id);
  if (!module) throw new Error("This app is unavailable on this computer.");
  if ((module.remote_node || "local") !== "local") {
    throw new Error("Remote modules are not supported by this app host.");
  }
  if (Array.isArray(module.frame_origins) && module.frame_origins.length) {
    throw new Error("Modules that request frame origins are not supported by this app host.");
  }
  if (module.instances?.navigation === 1) {
    throw new Error("Multi-instance modules are not supported by this app host.");
  }
  if (module.enabled !== true || module.has_page !== true || !ORIGIN_ID.test(module.browser_origin_id || "")) {
    throw new Error("This app cannot open an isolated page on this computer.");
  }
  return module;
}

function sameModule(initial, next) {
  return !!next && next.enabled === true && next.has_page === true &&
    next.id === initial.id && next.instance_id === initial.instance_id &&
    next.version === initial.version && next.remote_node === initial.remote_node &&
    next.browser_origin_id === initial.browser_origin_id &&
    next.permission_revision === initial.permission_revision &&
    JSON.stringify(next.permissions) === JSON.stringify(initial.permissions) &&
    JSON.stringify(next.frame_origins) === JSON.stringify(initial.frame_origins) &&
    JSON.stringify(next.grant_ids) === JSON.stringify(initial.grant_ids);
}

function identityEvidence(value, module, pageOwner, initial) {
  if (!DIGEST.test(pageOwner || "") || !DIGEST.test(value?.owner || "") ||
      !DIGEST.test(value?.binding || "") || !Object.hasOwn(value, "purgeScope")) return null;
  let scope;
  try { scope = validatePurgeScope(value.purgeScope); } catch { return null; }
  const destinationMatches = scope.destination.kind === "module" && scope.destination.id === module.id;
  const matches = destinationMatches && value.owner === pageOwner && (!initial ||
    (value.owner === initial.owner && value.binding === initial.binding &&
      sameScope(scope, initial.purgeScope)));
  const result = { owner: value.owner, binding: value.binding, purgeScope: scope, matches };
  return (!initial && !destinationMatches) ? null : result;
}

async function probeSession(transport) {
  const session = await requestJSON(transport, "/__orqella/session");
  if (session?.privileged !== true || session?.dashboard !== true ||
      session?.reconnect_required === true || !REVISION.test(session?.session_revision || "")) {
    throw new Error("This scoped session is not ready.");
  }
  return session.session_revision;
}

export async function startScopedHost(adapter) {
  const main = document.querySelector("main");
  const status = document.querySelector("#status");
  const notice = document.querySelector("aside");
  const retry = document.querySelector("#retry");
  const draftStatus = document.querySelector("#draftStatus");
  const savedDrafts = document.querySelector("#savedDrafts");
  const signOut = document.querySelector("#signOut");
  const homeLink = document.querySelector('header a[href="/"]');
  const microphone = createMicrophone();
  const initialDestination = adapter.destination;

  let hub, recovery, view, module, node, machineName;
  let initial, mode = "initial", paused = false, changed = false, concealed = false, disposed = false;
  let heldRevision = null, concealPromise = null, concealResult = null;
  let activeAdoption = null, operationGeneration = 0;

  function message(text = "", action = "") {
    notice.hidden = !text;
    status.textContent = text;
    retry.textContent = action;
    retry.hidden = !action;
  }
  function hidePrivate() {
    if (concealed) return;
    concealed = true;
    paused = true;
    changed = false;
    mode = "blocked";
    const previous = view;
    view = undefined;
    previous?.dispose();
    main.replaceChildren();
    savedDrafts.hidden = true;
    retry.hidden = true;
    retry.textContent = "";
    message("This app is no longer available.");
  }
  function enterChanged() {
    paused = true;
    changed = true;
    mode = "blocked";
    try { hub?.suspend(); } catch {}
    savedDrafts.hidden = true;
    message("This app's access changed. Copy any unsaved work, then reopen it explicitly.", "Reopen app");
  }
  function showPaused() {
    if (concealed || changed || disposed) return;
    message("Connection interrupted. Your app is paused; retained work can still be copied.", "");
  }
  async function transportForMode(path, options) {
    if (disposed || concealed || mode === "blocked") throw new Error("This app connection is paused.");
    return adapter.transport(path, options);
  }
  function invalidateAdoption() {
    operationGeneration++;
    if (activeAdoption) {
      activeAdoption.cancelled = true;
      activeAdoption = null;
    }
  }
  function adoptionCurrent(token) {
    return !!token && activeAdoption === token && !token.cancelled &&
      token.generation === operationGeneration && !disposed && !concealed && !changed;
  }
  async function adoptionTransport(token, path, options) {
    if (!adoptionCurrent(token) || mode !== "candidate") {
      throw new Error("This scoped adoption is no longer current.");
    }
    return adapter.transport(path, options);
  }
  function clearAdoption(token) {
    if (activeAdoption === token) {
      activeAdoption = null;
      operationGeneration++;
    }
  }
  function attemptGenerationValue(value) {
    return Number.isSafeInteger(value) && value >= 0 ? value : undefined;
  }
  function taggedGeneration(generation, value) {
    return Number.isSafeInteger(generation) && generation >= 0
      ? { ...value, attemptGeneration: generation } : value;
  }
  function tagged(token, value) {
    return taggedGeneration(token?.attemptGeneration, value);
  }
  function staleResult(token) {
    if (disposed) return tagged(token, { ok: false, state: "disposed" });
    if (concealed) return tagged(token, { ok: false, state: "concealed" });
    if (changed) return tagged(token, { ok: false, changed: true, state: "changed" });
    if (activeAdoption && activeAdoption !== token) {
      return tagged(token, { ok: false, state: "paused", superseded: true });
    }
    if (paused) {
      // A suspend invalidated the attempt. If Kit nevertheless reached an
      // authorized state, suspend it again so stale success cannot revive I/O.
      if (!activeAdoption && hub?.state.phase === "authorized") {
        mode = "blocked";
        try { hub.suspend(); } catch {}
        showPaused();
      }
      return tagged(token, { ok: false, changed: false, state: "paused", superseded: true });
    }
    return tagged(token, { ok: false, state: "paused", superseded: true });
  }
  const moduleTransport = Object.freeze({
    fetch(path, options) {
      if (disposed || concealed || mode !== "active") return Promise.reject(new Error("This app connection is paused."));
      return adapter.moduleTransport.fetch(path, options);
    },
    socket(path, protocols) {
      if (disposed || concealed || mode !== "active") throw new Error("This app connection is paused.");
      return adapter.moduleTransport.socket(path, protocols);
    },
  });

  try {
    // Readiness and revision come from /__orqella/session before any scoped API
    // probe. Actual Core scoped pages bind every /api/ request to that revision.
    let startupRevision = await probeSession(adapter.transport);
    const info = await requestJSON(adapter.transport, "/api/v1/info", { revision: startupRevision });
    machineName = info?.config?.machine_id;
    if (typeof machineName !== "string") throw new Error("This app identity could not be verified.");
    if (machineName !== initialDestination.hub) {
      throw new Error("This app belongs to a different computer identity.");
    }
    const rows = await requestJSON(adapter.transport, "/api/v1/nodes/local/modules", { revision: startupRevision });
    module = currentModule(rows, initialDestination.module);
    const page = await requestJSON(adapter.transport, "/api/v1/views/recovery", { revision: startupRevision });
    const identity = await requestJSON(adapter.transport, "/api/v1/views/module/recovery", {
      method: "POST", revision: startupRevision,
      body: {
        target: { node: "local", machine: initialDestination.machine, module: module.id },
        expected: { instance: module.instance_id, grants: module.grant_ids },
      },
    });
    const verified = identityEvidence(identity, module, page?.owner, null);
    if (!verified?.matches) throw new Error("Draft identity could not be verified.");
    if (await probeSession(adapter.transport) !== startupRevision) {
      throw new Error("This scoped session changed while opening.");
    }
    initial = Object.freeze({
      owner: verified.owner, binding: verified.binding, purgeScope: verified.purgeScope,
    });
    node = Object.freeze({ id: "local", name: typeof info?.node?.name === "string" ? info.node.name : "Local", online: true });

    const coreAdapter = Object.freeze({
      version: 1, client: "desktop", requireIsolation: true,
      moduleOriginSuffix: adapter.moduleOriginSuffix,
    });
    hub = createSession({
      host: window, adapter: coreAdapter, transport: transportForMode, scopedApproval: true,
      onState({ phase }) {
        if (concealed || disposed) return;
        if (phase === "reconnecting" && paused && !changed) showPaused();
        if (phase === "authorized" && !paused && !changed) message("");
      },
    });
    if ((await hub.connect()).phase !== "authorized" ||
        hub.revision !== startupRevision) {
      throw new Error("This scoped session could not be authorized.");
    }
    heldRevision = hub.revision;
    hub.establishScopedApproval({ scope: initial.purgeScope });
    recovery = createRecovery({
      hub, destination: initialDestination, requirePurgeScope: true, verifiedScope: initial.purgeScope,
      notify(text) { draftStatus.textContent = text; draftStatus.hidden = !text; },
      onPurge(value) {
        if (value?.purgeScope && sameScope(value.purgeScope, initial.purgeScope) && !disposed) {
          invalidateAdoption();
          hidePrivate();
          try { hub.close(); } catch {}
        }
      },
    });

    // Scoped startup supports one local page only and never exposes Home UI.
    signOut.hidden = true;
    if (homeLink) homeLink.hidden = true;
    for (const help of document.querySelectorAll('aside a[href^="/__orqella/recovery"]')) help.hidden = true;
    document.querySelector("#refreshBoard").hidden = true;
    document.querySelector("#openAnotherView").hidden = true;
    document.querySelector("#appLaunch").hidden = true;
    savedDrafts.hidden = false;
    document.title = `${module.name} · Orqella`;
    document.querySelector("h1").textContent = module.name;
    mode = "active";
    view = mountTabbed(main, {
      hub, module, node, path: "/", microphone, recovery,
      theme: { id: "nocturne", color_scheme: "dark" },
      transport: moduleTransport,
      handlers: {},
    });

    async function suspend() {
      if (disposed) return { ok: false, state: "disposed" };
      if (concealed) return { ok: false, state: "concealed" };
      if (changed) return { ok: false, changed: true, state: "changed" };
      const invalidated = !!activeAdoption;
      if (invalidated) {
        const token = activeAdoption;
        token.cancelled = true;
        activeAdoption = null;
        operationGeneration++;
      }
      if (invalidated || !paused) {
        if (REVISION.test(hub.revision || "")) heldRevision = hub.revision;
        paused = true;
        mode = "blocked";
        // Always increment Kit's pause generation when invalidating an
        // in-flight adoption; a plain repeated suspend remains harmless.
        hub.suspend();
        showPaused();
      }
      return { ok: true, state: "suspended" };
    }

    function expectedScopeValue(value) {
      if (value === undefined && initial?.purgeScope) return initial.purgeScope;
      try {
        const scope = validatePurgeScope(value);
        if (!sameScope(scope, initial?.purgeScope)) return null;
        return scope;
      } catch {
        return null;
      }
    }

    function expectedRevisionValue(value) {
      return typeof value === "string" && REVISION.test(value) ? value : null;
    }

    async function verifyAdopt(expectedScope, expectedAttemptGeneration) {
      const requestedGeneration = attemptGenerationValue(expectedAttemptGeneration);
      if (disposed) return taggedGeneration(requestedGeneration, { ok: false, state: "disposed" });
      if (concealed) return taggedGeneration(requestedGeneration, { ok: false, state: "concealed" });
      if (changed) {
        return taggedGeneration(requestedGeneration, { ok: false, changed: true, state: "changed" });
      }
      const scope = expectedScopeValue(expectedScope);
      if (!scope) {
        invalidateAdoption();
        enterChanged();
        return taggedGeneration(requestedGeneration, { ok: false, changed: true, state: "changed" });
      }
      if (activeAdoption) {
        const token = activeAdoption;
        if (requestedGeneration !== undefined &&
            token.attemptGeneration !== requestedGeneration) {
          return taggedGeneration(requestedGeneration, { ok: false, state: "paused", superseded: true });
        }
        if (token.phase === "verifying" || token.phase === "verified") return token.verifyPromise;
        return taggedGeneration(requestedGeneration, { ok: false, state: "paused", superseded: true });
      }
      if (!paused || !heldRevision) {
        return taggedGeneration(requestedGeneration, { ok: false, state: "paused" });
      }
      const token = {
        generation: ++operationGeneration, cancelled: false, phase: "verifying",
        attemptGeneration: requestedGeneration,
        revision: null, verifyPromise: null, commitPromise: null, legacyPromise: null,
      };
      activeAdoption = token;
      mode = "candidate";
      const transport = (path, options) => adoptionTransport(token, path, options);
      token.verifyPromise = (async () => {
        try {
          const candidateRevision = await probeSession(transport);
          if (!adoptionCurrent(token)) return staleResult(token);
          const info = await requestJSON(transport, "/api/v1/info", { revision: candidateRevision });
          if (!adoptionCurrent(token)) return staleResult(token);
          if (typeof info?.config?.machine_id !== "string") throw new Error("Candidate identity is unavailable.");
          if (info.config.machine_id !== machineName) return changedResult(token);
          const rows = await requestJSON(transport, "/api/v1/nodes/local/modules", { revision: candidateRevision });
          if (!adoptionCurrent(token)) return staleResult(token);
          if (!Array.isArray(rows)) throw new Error("Candidate inventory is unavailable.");
          const next = rows.find(row => row?.id === module.id);
          if (!sameModule(module, next)) return changedResult(token);
          const page = await requestJSON(transport, "/api/v1/views/recovery", { revision: candidateRevision });
          if (!adoptionCurrent(token)) return staleResult(token);
          const recoveryProof = await requestJSON(transport, "/api/v1/views/module/recovery", {
            method: "POST", revision: candidateRevision,
            body: { target: { node: "local", machine: initialDestination.machine, module: module.id },
              expected: { instance: module.instance_id, grants: module.grant_ids } },
          });
          if (!adoptionCurrent(token)) return staleResult(token);
          const proof = identityEvidence(recoveryProof, module, page?.owner, initial);
          if (!proof) throw new Error("Candidate identity evidence is invalid.");
          if (!proof.matches) return changedResult(token);
          const stableRevision = await probeSession(transport);
          if (!adoptionCurrent(token)) return staleResult(token);
          if (stableRevision !== candidateRevision) {
            throw new Error("Candidate session changed during verification.");
          }
          if (!adoptionCurrent(token) || token.phase !== "verifying") return staleResult(token);
          token.revision = candidateRevision;
          token.phase = "verified";
          return tagged(token, { ok: true, state: "candidate_verified", revision: candidateRevision,
            purgeScope: initial.purgeScope });
        } catch {
          if (!adoptionCurrent(token)) return staleResult(token);
          clearAdoption(token);
          mode = "blocked";
          paused = true;
          showPaused();
          return tagged(token, { ok: false, changed: false, state: "paused" });
        }
      })();
      return token.verifyPromise;
    }

    async function commitAdopt(expectedScope, expectedRevision, expectedAttemptGeneration) {
      const requestedGeneration = attemptGenerationValue(expectedAttemptGeneration);
      if (disposed) return taggedGeneration(requestedGeneration, { ok: false, state: "disposed" });
      if (concealed) return taggedGeneration(requestedGeneration, { ok: false, state: "concealed" });
      if (changed) {
        return taggedGeneration(requestedGeneration, { ok: false, changed: true, state: "changed" });
      }
      const scope = expectedScopeValue(expectedScope);
      const revision = expectedRevisionValue(expectedRevision);
      if (!scope || !revision) {
        return taggedGeneration(requestedGeneration, { ok: false, state: "paused" });
      }
      const token = activeAdoption;
      if (!token || token.phase === "verifying") {
        return taggedGeneration(requestedGeneration, { ok: false, state: "paused" });
      }
      if (requestedGeneration !== undefined &&
          token.attemptGeneration !== requestedGeneration) {
        return taggedGeneration(requestedGeneration, { ok: false, state: "paused" });
      }
      if (token.phase === "committing") {
        if (token.revision !== revision) {
          return taggedGeneration(requestedGeneration, { ok: false, state: "paused" });
        }
        return token.commitPromise;
      }
      if (!adoptionCurrent(token) || token.phase !== "verified" || token.revision !== revision) {
        return taggedGeneration(requestedGeneration, { ok: false, state: "paused" });
      }
      token.phase = "committing";
      mode = "candidate";
      let validationMismatch = false;
      token.commitPromise = (async () => {
        try {
          await hub.adoptScopedRevision({
            expectedRevision: heldRevision, revision: token.revision,
            pauseGeneration: hub.pauseGeneration, approvalScope: initial.purgeScope,
            validate: async ({ request }) => {
              if (!adoptionCurrent(token) || token.phase !== "committing") return false;
              const checkedPage = await request("/api/v1/views/recovery", { method: "GET" });
              if (!adoptionCurrent(token) || token.phase !== "committing") return false;
              const checked = await request("/api/v1/views/module/recovery", {
                method: "POST",
                body: { target: { node: "local", machine: initialDestination.machine, module: module.id },
                  expected: { instance: module.instance_id, grants: module.grant_ids } },
              });
              if (!adoptionCurrent(token) || token.phase !== "committing") return false;
              const evidence = identityEvidence(checked, module, checkedPage?.owner, initial);
              if (!evidence) throw new Error("Candidate validation evidence is invalid.");
              if (!evidence.matches) { validationMismatch = true; return false; }
              return true;
            },
          });
          if (!adoptionCurrent(token) || hub.revision !== token.revision) {
            return staleResult(token);
          }
          const authorized = tagged(token, { ok: true, state: "authorized",
            revision: token.revision, purgeScope: initial.purgeScope });
          clearAdoption(token);
          mode = "active";
          paused = false;
          changed = false;
          heldRevision = hub.revision;
          draftStatus.textContent = ""; draftStatus.hidden = true;
          message("");
          return authorized;
        } catch {
          if (!adoptionCurrent(token)) return staleResult(token);
          if (validationMismatch) return changedResult(token);
          clearAdoption(token);
          mode = "blocked";
          paused = true;
          showPaused();
          return tagged(token, { ok: false, changed: false, state: "paused" });
        }
      })();
      return token.commitPromise;
    }

    async function adopt() {
      if (disposed) return { ok: false, state: "disposed" };
      if (concealed) return { ok: false, state: "concealed" };
      if (changed) return { ok: false, changed: true, state: "changed" };
      if (activeAdoption?.legacyPromise) return activeAdoption.legacyPromise;
      const token = activeAdoption;
      if (token && token.phase !== "verifying" && token.phase !== "verified") {
        return { ok: false, state: "paused", superseded: true };
      }
      const verified = verifyAdopt(initial.purgeScope);
      const adopting = activeAdoption;
      if (!adopting) return verified;
      adopting.legacyPromise = (async () => {
        const first = await verified;
        if (!first?.ok) return first;
        return commitAdopt(initial.purgeScope, first.revision);
      })();
      return adopting.legacyPromise;
    }

    function changedResult(token) {
      if (!adoptionCurrent(token)) return staleResult(token);
      const changedResult = tagged(token, { ok: false, changed: true, state: "changed" });
      clearAdoption(token);
      enterChanged();
      return changedResult;
    }

    async function conceal(expectedScope) {
      if (disposed) return { ok: false, state: "disposed" };
      const scope = expectedScopeValue(expectedScope);
      if (!scope) return { ok: false, state: "concealed", retryable: false };
      if (concealResult?.ok) return concealResult;
      if (concealPromise) return concealPromise;
      invalidateAdoption();
      hidePrivate();
      try { hub?.close(); } catch {}
      concealPromise = (async () => {
        try {
          const result = await recovery?.forgetScope(scope);
          if (!result || result.state !== "cleared" || !sameScope(result.scope, scope)) {
            throw new Error("Draft purge did not clear the exact scope.");
          }
          concealResult = { ok: true, state: "concealed", purgeScope: result.scope,
            purgeState: result.state };
          try { recovery?.close(); } catch {}
          recovery = undefined;
          return concealResult;
        } catch {
          concealResult = null;
          return { ok: false, state: "concealed", retryable: true };
        } finally {
          concealPromise = null;
        }
      })();
      return concealPromise;
    }

    function markChanged() {
      if (disposed) return { ok: false, state: "disposed" };
      if (concealed) return { ok: false, state: "concealed" };
      invalidateAdoption();
      if (!changed) enterChanged();
      return { ok: true, state: "changed" };
    }

    function dispose() {
      if (disposed) return { ok: true, state: "disposed" };
      invalidateAdoption();
      disposed = true;
      mode = "blocked";
      const previous = view;
      view = undefined;
      previous?.dispose();
      try { recovery?.close(); } catch {}
      recovery = undefined;
      try { hub?.close(); } catch {}
      main.replaceChildren();
      savedDrafts.hidden = true;
      retry.hidden = true;
      return { ok: true, state: "disposed" };
    }

    const control = Object.freeze({
      suspend, verifyAdopt, commitAdopt, adopt, markChanged, conceal, dispose,
      get state() {
        return Object.freeze({
          phase: hub?.state.phase || "closed", paused, changed, concealed, disposed,
        });
      },
    });

    savedDrafts.onclick = async () => {
      if (concealed || disposed || document.querySelector("dialog[open]")) return;
      const panel = document.createElement("dialog");
      panel.setAttribute("aria-label", "Saved drafts");
      const heading = document.createElement("h2");
      heading.textContent = "Saved drafts on this device";
      panel.append(heading);
      const add = (text, action) => {
        const button = document.createElement("button");
        button.textContent = text;
        button.onclick = action;
        panel.append(button);
      };
      try {
        const rows = await recovery.saved();
        if (!rows.length) {
          const text = document.createElement("p");
          text.textContent = "No other recoverable views for this app.";
          panel.append(text);
        }
        for (const row of rows) add(`${row.module} · ${row.machine} · ${new Date(row.updated).toLocaleString()}`,
          () => recovery?.restore(row.root));
      } catch (error) { heading.textContent = error.message; }
      add("Close", () => { panel.close(); panel.remove(); });
      panel.oncancel = () => panel.remove();
      document.body.append(panel);
      panel.showModal();
    };
    retry.onclick = () => {
      if (!changed) return;
      if (confirm("Reopen this app? Copy any unsaved work first.")) location.reload();
    };
    window.addEventListener("pagehide", event => {
      if (disposed) return;
      if (event.persisted) {
        if (!concealed && !paused) {
          heldRevision = hub.revision;
          paused = true;
          mode = "blocked";
          hub.suspend();
        }
      } else dispose();
    });

    try {
      let attachTimer;
      try {
        await Promise.race([
          adapter.attach(control),
          new Promise((_, reject) => {
            attachTimer = setTimeout(() => reject(new Error("Scoped host attach timed out.")), ATTACH_TIMEOUT_MS);
          }),
        ]);
      } finally {
        if (attachTimer !== undefined) clearTimeout(attachTimer);
      }
    } catch {
      dispose();
      message("This app host could not be attached. Reopen it from Orqella.");
    }
  } catch (error) {
    concealed = true;
    mode = "blocked";
    main.replaceChildren();
    signOut.hidden = true;
    if (homeLink) homeLink.hidden = true;
    for (const help of document.querySelectorAll('aside a[href^="/__orqella/recovery"]')) help.hidden = true;
    savedDrafts.hidden = true;
    retry.hidden = true;
    message(error?.message || "This scoped app could not be verified.");
  }
}
