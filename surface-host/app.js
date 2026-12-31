import { presentApp } from "./apps.js";

export function createApp({ root, hub, info, destination, entry, message, ready, duplicate = false }) {
  const controller = new AbortController();
  const { signal } = controller;
  let expected, frame, timer, checking, opened = false, failed = false;
  const query = { node: destination.node, mount: destination.mount, machine: destination.machine };
  const path = `/api/v1/apps/destination?${new URLSearchParams(query)}`;
  function pause(text, action = "Check connection") {
    // Keep the document usable for copying/editing unsaved work. The daemon
    // checks the bound destination on every request, including background work.
    message(text, action);
  }
  async function check() {
    if (signal.aborted || failed) return;
    if (checking) return checking;
    clearTimeout(timer);
    checking = (async () => {
      try {
        if (hub.state.phase !== "authorized") { pause("Connection interrupted. Your app is paused."); return; }
        const current = await hub.request(path, { signal });
        if (signal.aborted || !opened) return;
        if (current.expected?.machine !== expected.machine || current.expected?.binding !== expected.binding) {
          failed = true;
          pause("This app destination changed. Copy unsaved work before reopening.", "");
          return;
        }
        message("");
      } catch {
        if (!signal.aborted) pause("Cannot verify this app’s computer and mount. Your app is paused.");
      }
    })().finally(() => {
      checking = undefined;
      if (!signal.aborted && !failed) timer = setTimeout(check, 3000);
    });
    return checking;
  }
  const unsubscribe = hub.subscribe(({ phase }) => {
    if (phase !== "authorized") pause("Connection interrupted. Your app is paused.");
    else if (opened) void check();
  });
  async function start() {
    try {
      const payload = entry
        ? await hub.request("/api/v1/apps/entry/consume", { method: "POST", body: { ...query, code: entry }, signal })
        : await hub.request(path, { signal });
      entry = undefined;
      if (payload.node !== query.node || payload.mount !== query.mount ||
          payload.expected?.machine !== query.machine || !/^[a-f0-9]{64}$/.test(payload.expected?.binding)) {
        throw new Error("Unverified app");
      }
      expected = payload.expected;
      document.title = `${payload.title} · Orqella`;
      document.querySelector("h1").textContent = `${payload.title} · ${destination.node === "local" ? "This computer" : destination.machine}`;
      const presentation = { ...payload };
      if (duplicate === true) presentation.duplicate = true;
      else delete presentation.duplicate;
      await presentApp(presentation, {
        hub, info, adapter: hub.adapter, signal,
        show() {
          frame = document.createElement("iframe");
          root.append(frame);
          return frame;
        },
        onNative() { message("Opened in an app window."); },
      });
      if (signal.aborted) return;
      opened = true;
      ready();
      await check();
    } catch (error) {
      entry = undefined;
      failed = true;
      if (!signal.aborted) {
        message(["handoff_failed", "handoff_timeout"].includes(error.code)
          ? "App sign-in did not finish. Return to the launcher for a fresh sign-in link."
          : "Could not open this app. Check its computer, mount and connection. Reopen it for a fresh launch.");
      }
    }
  }
  return {
    start, check,
    dispose() {
      clearTimeout(timer);
      unsubscribe();
      controller.abort();
      frame?.remove();
    },
  };
}
