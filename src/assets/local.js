// Only a fresh top-level dashboard navigation can switch origins. Never
// copy the Serve URL, its cookies or arbitrary fragments to loopback.
(async () => {
  const local = location.pathname === "/__orqella/local";
  const target = new URL("/", location.origin);
  const module = new URLSearchParams(location.search).get("module");
  if (/^[a-zA-Z0-9][a-zA-Z0-9._-]{0,95}$/.test(module || "")) target.searchParams.set("module", module);
  const direct = new URL(target);
  direct.searchParams.set("direct", "1");
  if (!local && (location.protocol !== "https:" || window.OrqellaClient || location.hash)) {
    direct.hash = location.hash;
    location.replace(direct);
    return;
  }
  const code = location.hash.slice(1);
  if (local) history.replaceState(null, "", location.pathname);
  try {
    if (local && !/^[a-f0-9]{32}$/.test(code)) throw new Error();
    const response = await fetch(local ? "/__orqella/local" : "/__orqella/tailnet-session", {
      method: "POST", redirect: "error", signal: AbortSignal.timeout(10000),
      headers: { "X-Orqella": "1", "X-Orqella-Local-Entry": local ? code : "1" },
    });
    if (!response.ok) throw new Error();
    if (local) {
      location.replace(target);
      return;
    }
    const entry = await response.json();
    const next = new URL("/__orqella/local", entry.origin);
    if (next.protocol !== "http:" || next.hostname !== "orqella.localhost" ||
        next.origin !== entry.origin || !/^[a-f0-9]{32}$/.test(entry.code)) throw new Error();
    next.search = target.search;
    next.hash = entry.code;
    location.replace(next);
  } catch {
    const message = document.querySelector("[role=status]");
    if (local) {
      message.textContent = "Local sign-in expired or was withdrawn. Run orqella open on this machine to unlock the dashboard.";
    } else {
      message.textContent = "Couldn’t verify this machine for local access.";
      const link = document.querySelector("a");
      link.href = direct;
      link.hidden = false;
    }
  }
})();
