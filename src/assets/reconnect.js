// A reload after withdrawal of shell trust must not silently unlock sibling
// tabs. Keep the destination (including a bookmark's private fragment) local.
(() => {
  "use strict";
  const challenge = document.currentScript.dataset.challenge;
  const button = document.querySelector("button");
  const status = document.querySelector("[role=status]");
  if (location.pathname !== "/__orqella/open-app" &&
      /(?:^#|&)(?:orqella_native|orqella_bootstrap)=/.test(location.hash)) {
    history.replaceState(null, "", location.pathname + location.search);
  }
  button.onclick = async event => {
    if (!event.isTrusted || button.disabled) return;
    button.disabled = true;
    status.textContent = "Verifying your Tailscale identity…";
    try {
      const response = await fetch("/__orqella/tailnet-session", {
        method: "POST", cache: "no-store", signal: AbortSignal.timeout(15000),
        headers: { "X-Orqella": "1", "X-Orqella-Reconnect": challenge },
      });
      if (!response.ok) {
        status.textContent = response.status === 401
          ? "This reconnect request is stale. Reload this page."
          : "Could not verify access. Check your Tailscale connection and hub permissions.";
        return;
      }
      const session = await fetch("/__orqella/session", {
        cache: "no-store", signal: AbortSignal.timeout(15000),
      });
      if (!session.ok || !(await session.json()).privileged) {
        status.textContent = "Could not save your sign-in. Allow cookies for this hub and reload.";
        return;
      }
      location.reload();
    } catch {
      status.textContent = "Could not reach this hub. Check your connection and try again.";
    } finally {
      button.disabled = false;
    }
  };
})();
