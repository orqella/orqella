(function (global) {
  "use strict";

  let state;
  let $;
  let esc;
  let api;
  let toast;
  let refresh;
  let currentNode;
  let buildApi;
  let moduleIconUrl;
  let openConversationPayload;

  function install(ctx) {
    ({ state, $, esc, api, toast, refresh, currentNode, buildApi, moduleIconUrl, openConversationPayload } = ctx);
  }

  function isFinished(job) {
    return job.status === "succeeded" || job.status === "failed" || job.status === "interrupted";
  }

  function jobsUpdatedText() {
    if (!state.jobsUpdatedAt) return "";
    const time = state.jobsUpdatedAt.toLocaleTimeString([], {
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit",
    });
    return `Updated ${time}`;
  }

  function updateJobsToolbar() {
    const jobs = Array.isArray(state.jobs) ? state.jobs : [];
    const finished = jobs.filter(isFinished).length;
    const clear = $("clearFinished");
    if (clear) {
      clear.disabled = finished === 0;
      clear.textContent = finished ? `Clear finished (${finished})` : "Clear finished";
    }
    const updated = $("jobsUpdated");
    if (updated) updated.textContent = jobsUpdatedText();
  }

  function renderBuild() {
    const root = $("coreView");
    const nodeName = currentNode().name;
    const modules = [...state.modules].sort((a, b) => a.name.localeCompare(b.name));
    const editModule = state.buildEditModule
      ? modules.find((module) => module.id === state.buildEditModule)
      : null;
    const moduleRows = modules.map((module) => {
      const icon = moduleIconUrl(module)
        ? `<img src="${esc(moduleIconUrl(module))}" alt="">`
        : "◇";
      return `<div class="build-module-row">
        <span class="overview-glyph">${icon}</span>
        <div class="build-module-copy"><b>${esc(module.name)}</b><small>${esc(module.version)} · ${esc(module.id)}${module.enabled ? "" : " · disabled"}</small></div>
        <button type="button" class="button ghost small-button" data-edit-module="${esc(module.id)}">Edit</button>
      </div>`;
    }).join("");
    const editPanel = editModule
      ? `<div class="modal" id="moduleEditModal" role="presentation">
        <div class="modal-box" role="dialog" aria-modal="true" aria-labelledby="moduleEditTitle">
          <div class="row spread"><div><p class="eyebrow">Module edit</p><h2 id="moduleEditTitle">${esc(editModule.name)}</h2></div><button class="icon-button" id="closeModuleEdit" aria-label="Close">×</button></div>
          <p class="small muted" style="margin-top:8px">Describe the change. The agent works on a copy, then Orqella validates and installs it. Module data and permissions are preserved.</p>
          <textarea class="field" id="moduleEditPrompt" rows="5" placeholder="Describe what to change or add…" style="margin-top:14px"></textarea>
          <div class="row wrap" style="margin-top:12px"><button class="button ghost" id="cancelModuleEdit">Cancel</button><button class="button" id="startModuleEdit">Ask agent</button><span class="small muted" id="moduleEditStatus"></span></div>
        </div>
      </div>`
      : "";
    root.innerHTML = `<div class="stack">
      <article class="card flat"><div class="row spread"><h2>Build a new page</h2><span class="small muted">${esc(nodeName)}</span></div><textarea class="field" id="buildPrompt" placeholder="Describe the page you want to build." style="margin-top:12px"></textarea><div class="row" style="margin-top:10px"><button class="button" id="startBuild">Start build</button></div></article>
      <article class="card flat"><div class="row spread"><h2>Existing modules</h2><span class="small muted">${modules.length} on ${esc(nodeName)}</span></div><div class="build-module-list">${moduleRows || `<div class="empty small">No modules installed on ${esc(nodeName)}.</div>`}</div></article>
      <article class="card flat">
        <div class="row spread wrap">
          <div><p class="eyebrow">History</p><h2>Build sessions</h2><p class="small muted" style="margin-top:4px">Auto-refreshes while a build runs. Finished sessions stay here until you remove them.</p></div>
          <div class="row wrap">
            <span class="small muted" id="jobsUpdated">${esc(jobsUpdatedText())}</span>
            <button class="button ghost small-button" type="button" id="clearFinished" disabled>Clear finished</button>
            <button class="button ghost small-button" type="button" id="refreshJobs" title="Reload installed modules and build sessions">Refresh sessions</button>
          </div>
        </div>
        <div class="stack-sm" id="jobList" style="margin-top:12px"></div>
      </article>${editPanel}
    </div>`;
    updateJobsToolbar();
    $("startBuild").onclick = async () => {
      const prompt = $("buildPrompt").value.trim();
      if (!prompt) return;
      $("startBuild").disabled = true;
      try {
        const node = state.node;
        const result = await api(buildApi(node), { method: "POST", body: JSON.stringify({ prompt }) });
        $("buildPrompt").value = "";
        if (state.node === node) await pollJobs();
        if (result?.open && await openConversationPayload(result.open)) {
          toast("Build started", "Opened the agent session.", "ok");
        } else {
          toast("Build started", "You can leave this page; the job keeps running.", "ok");
        }
      } catch (error) { toast("Could not start build", error.message, "bad"); }
      finally { $("startBuild").disabled = false; }
    };
    root.querySelectorAll("[data-edit-module]").forEach((button) => {
      button.onclick = () => {
        state.buildEditModule = button.dataset.editModule;
        renderBuild();
      };
    });
    if (editModule) {
      const close = () => {
        state.buildEditModule = null;
        renderBuild();
      };
      $("closeModuleEdit").onclick = close;
      $("cancelModuleEdit").onclick = close;
      let editBackdropPress = false;
      $("moduleEditModal").addEventListener("pointerdown", (event) => {
        editBackdropPress = event.target === $("moduleEditModal");
      });
      $("moduleEditModal").addEventListener("pointercancel", () => {
        editBackdropPress = false;
      });
      $("moduleEditModal").addEventListener("click", (event) => {
        const shouldClose = editBackdropPress && event.target === $("moduleEditModal");
        editBackdropPress = false;
        if (shouldClose) close();
      });
      $("startModuleEdit").onclick = async () => {
        const prompt = $("moduleEditPrompt").value.trim();
        if (!prompt) return;
        $("startModuleEdit").disabled = true;
        $("moduleEditStatus").textContent = "Starting…";
        try {
          const node = state.node;
          const result = await api(buildApi(node), { method: "POST", body: JSON.stringify({ module_id: editModule.id, prompt }) });
          state.buildEditModule = null;
          renderBuild();
          if (result?.open && await openConversationPayload(result.open)) {
            toast("Module edit started", "Opened the agent session.", "ok");
          } else {
            toast("Module edit started", editModule.name, "ok");
          }
        } catch (error) {
          $("startModuleEdit").disabled = false;
          $("moduleEditStatus").textContent = error.message;
          toast("Could not start module edit", error.message, "bad");
        }
      };
      setTimeout(() => $("moduleEditPrompt")?.focus(), 30);
    }
    $("refreshJobs").onclick = async () => {
      const button = $("refreshJobs");
      button.disabled = true;
      button.textContent = "Refreshing…";
      try {
        await refresh();
        toast("Build view refreshed", "Installed modules and build sessions were reloaded.", "ok");
      } catch (error) {
        if (button.isConnected) {
          button.disabled = false;
          button.textContent = "Refresh sessions";
        }
        toast("Could not refresh the build view", error.message, "bad");
      }
    };
    $("clearFinished").onclick = async () => {
      const node = state.node;
      const finished = (Array.isArray(state.jobs) ? state.jobs : []).filter(isFinished).length;
      if (!finished) return;
      const noun = finished === 1 ? "session" : "sessions";
      if (!confirm(`Remove ${finished} finished build ${noun}? Their workshop copies are deleted; installed modules are not affected.`)) return;
      const button = $("clearFinished");
      button.disabled = true;
      try {
        await api(buildApi(node), { method: "DELETE" });
      } catch (error) {
        if (button.isConnected) button.disabled = false;
        toast("Could not clear finished builds", error.message, "bad");
        return;
      }
      if (state.node === node && state.view === "build") {
        try { await pollJobs({ throwOnError: true }); } catch {}
      }
      toast("Finished builds cleared", `${finished} ${noun} removed.`, "ok");
    };
    pollJobs();
  }

  async function pollJobs(options = {}) {
    const node = state.node;
    try {
      const jobs = await api(buildApi(node));
      if (state.node !== node || state.view !== "build") return;
      state.jobs = Array.isArray(jobs) ? jobs : [];
      state.jobsUpdatedAt = new Date();
      const list = $("jobList");
      if (!list) return;
      updateJobsToolbar();
      list.innerHTML = state.jobs.length ? state.jobs.map((job) => {
        const name = state.modules.find((module) => module.id === job.module_id)?.name || job.module_id || "module";
        const label = job.kind === "edit" ? `Edit ${name}` : name;
        const remove = isFinished(job)
          ? `<button type="button" class="button ghost small-button" data-remove-job="${esc(job.id)}" data-remove-label="${esc(label)}">Remove</button>`
          : "";
        const recover = job.status === "interrupted"
          ? `<button type="button" class="button small-button" data-recover-job="${esc(job.id)}" data-recover-label="${esc(label)}">Recover result</button>`
          : "";
        const recovered = job.recovered ? `<span class="chip">recovered</span>` : "";
        const errorColor = job.status === "interrupted" ? "var(--amber)" : "var(--red)";
        return `<article class="job"><div class="job-head"><div class="row wrap"><span class="chip ${job.status === "succeeded" ? "ok" : job.status === "failed" ? "bad" : "warn"}">${esc(job.status)}</span>${recovered}<b>${esc(label)}</b>${job.session_id ? `<button type="button" class="button ghost small-button" data-open-job="${esc(job.id)}">Open session</button>` : ""}${recover}${remove}</div><span class="small muted mono">${esc(job.id.slice(0, 8))}</span></div><p class="prompt">${esc(job.prompt)}</p>${job.error ? `<p class="small" style="color:${errorColor}">${esc(job.error)}</p>` : ""}</article>`;
      }).join("") : `<div class="empty">No build sessions yet.</div>`;
      list.querySelectorAll("[data-open-job]").forEach((button) => {
        button.onclick = async () => {
          button.disabled = true;
          try {
            const result = await api(buildApi(node, `/${encodeURIComponent(button.dataset.openJob)}/open`));
            if (!(await openConversationPayload(result.open))) throw new Error(result.open_error || "No conversation viewer is configured.");
          } catch (error) {
            toast("Could not open session", error.message, "bad");
          } finally {
            button.disabled = false;
          }
        };
      });
      list.querySelectorAll("[data-remove-job]").forEach((button) => {
        button.onclick = async () => {
          const targetNode = state.node;
          const label = button.dataset.removeLabel || "this build session";
          if (!confirm(`Remove “${label}”? Its workshop copy is deleted; the installed module is not affected.`)) return;
          button.disabled = true;
          try {
            await api(buildApi(targetNode, `/${encodeURIComponent(button.dataset.removeJob)}`), { method: "DELETE" });
          } catch (error) {
            if (button.isConnected) button.disabled = false;
            toast("Could not remove build session", error.message, "bad");
            return;
          }
          if (state.node === targetNode && state.view === "build") {
            try { await pollJobs({ throwOnError: true }); } catch {}
          }
          toast("Build session removed", label, "ok");
        };
      });
      list.querySelectorAll("[data-recover-job]").forEach((button) => {
        button.onclick = async () => {
          const targetNode = state.node;
          const label = button.dataset.recoverLabel || "this build session";
          if (!confirm(`Recover “${label}”? Orqella will validate the workshop copy and install its module, replacing the installed copy and keeping a backup. Make sure the agent session has finished writing to it.`)) return;
          button.disabled = true;
          button.textContent = "Recovering…";
          try {
            await api(buildApi(targetNode, `/${encodeURIComponent(button.dataset.recoverJob)}/recover`), { method: "POST" });
          } catch (error) {
            if (button.isConnected) {
              button.disabled = false;
              button.textContent = "Recover result";
            }
            toast("Could not recover build result", error.message, "bad");
            return;
          }
          if (state.node === targetNode && state.view === "build") {
            try { await refresh(); } catch {}
          }
          toast("Build result recovered", label, "ok");
        };
      });
      if (state.buildPollTimer) clearTimeout(state.buildPollTimer);
      state.buildPollTimer = state.view === "build" && state.jobs.some((job) => job.status === "queued" || job.status === "running")
        ? setTimeout(() => { if (state.view === "build" && $("jobList")) pollJobs(); }, 3000)
        : null;
    } catch (error) {
      if (state.node !== node || state.view !== "build") return;
      const list = $("jobList");
      if (list) list.innerHTML = `<div class="empty small">${esc(error.message || "Could not load build sessions.")}</div>`;
      if (options.throwOnError) throw error;
    }
  }

  global.OrqellaBuild = { install, renderBuild, pollJobs };
})(typeof window !== "undefined" ? window : globalThis);
