(() => {
  let draft = "";
  let recovery;
  let contextSeen;
  const marker = crypto.randomUUID();
  const input = document.querySelector("#draft");
  const post = (event, values = {}) => parent.postMessage({
    type: "probe-module", event, marker, draft, value: input?.value || "", ...values,
  }, "*");
  parent.postMessage({ type: "probe-module", event: "boot", marker }, "*");

  window.addEventListener("message", async event => {
    if (event.source !== parent || event.data?.type !== "probe-command") return;
    const { id, action } = event.data;
    const reply = values => parent.postMessage({ type: "probe-reply", id, ...values }, "*");
    try {
      if (action === "info") {
        reply({ ok: true, marker, draft, value: input?.value || "", href: location.href,
          origin: location.origin, secure: isSecureContext, bootCount: 1,
          contextClient: contextSeen?.client || null, viewState: contextSeen?.view_state || null });
        return;
      }
      if (action === "save") {
        if (typeof event.data.text !== "string") throw new Error("Expected text");
        await recovery.save({ text: event.data.text }, { dirty: event.data.dirty !== false });
        draft = event.data.text;
        input.value = draft;
        post("saved");
        reply({ ok: true, marker, draft, value: input.value, href: location.href });
        return;
      }
      reply({ ok: false, error: "Unknown probe command" });
    } catch (error) {
      reply({ ok: false, error: String(error?.message || error) });
    }
  });

  window.orqella.ready(async context => {
    contextSeen = context;
    if (context.surface !== "page" || context.view_state !== 1) {
      post("error", { error: "Missing scoped page view state" });
      return;
    }
    try {
      recovery = await window.orqella.viewState({
        schema: "fixture.draft", version: 1,
        restore(state) {
          if (state !== null && (typeof state?.text !== "string")) return false;
          draft = state?.text || "";
          input.value = draft;
          post("restored", { state });
          return true;
        },
      });
      post("ready", { origin: location.origin, href: location.href, secure: isSecureContext,
        viewState: context.view_state, contextClient: context.client });
    } catch (error) {
      post("error", { error: String(error?.message || error) });
    }
  });
})();
