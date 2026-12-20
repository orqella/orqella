// Only a fresh dashboard navigation may switch origins. Use top-level
// navigations and same-origin requests so no local network permission or
// third-party cookies are needed. Never forward an arbitrary URL or hash.
(async () => {
  const landing = "/__orqella/local";
  const start = location.pathname === "/";
  const serve = location.protocol === "https:";
  const target = new URL("/", location.origin);
  function forward(query, destination) {
    const params = new URLSearchParams(query);
    for (const key of ["module", "focus", "focusNode", "focusHub"]) {
      const value = params.get(key);
      if (value && /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,95}$/.test(value)) destination.searchParams.set(key, value);
    }
  }
  forward(location.search, target);
  const direct = new URL(target);
  direct.searchParams.set("direct", "1");
  if (start && (!serve || window.OrqellaClient || location.hash)) {
    direct.hash = location.hash;
    location.replace(direct);
    return;
  }
  const key = "orqella.local-entry";
  const valid = value => typeof value === "string" && /^[a-f0-9]{32}$/.test(value);
  const post = async (path, value) => {
    const response = await fetch(path, {
      method: "POST", redirect: "error", signal: AbortSignal.timeout(10000),
      headers: { "X-Orqella": "1", "X-Orqella-Local-Entry": value },
    });
    if (!response.ok) throw new Error();
    if (response.status !== 204) return response.json();
  };
  const token = location.hash.slice(1);
  if (!start) history.replaceState(null, "", location.pathname);
  try {
    if (serve) {
      const entry = start ? await post("/__orqella/tailnet-session", "1") : JSON.parse(sessionStorage.getItem(key));
      sessionStorage.removeItem(key);
      const next = new URL(landing, entry.origin);
      if (next.protocol !== "http:" || next.hostname !== "orqella.localhost" || next.origin !== entry.origin ||
          ![entry.code, entry.probe, entry.answer].every(valid)) throw new Error();
      if (start) {
        sessionStorage.setItem(key, JSON.stringify({ ...entry, query: target.search, until: Date.now() + 15000 }));
        next.hash = `probe=${entry.probe}`;
      } else {
        if (token !== entry.answer || !(Date.now() < entry.until)) throw new Error();
        forward(entry.query, next);
        next.hash = entry.code;
      }
      location.replace(next);
    } else if (token.startsWith("probe=") && valid(token.slice(6))) {
      const reply = await post("/__orqella/probe", token.slice(6));
      const back = new URL(landing, reply.origin);
      if (back.protocol !== "https:" || back.origin !== reply.origin || !valid(reply.answer)) throw new Error();
      back.hash = reply.answer;
      location.replace(back);
    } else {
      if (!valid(token)) throw new Error();
      await post(landing, token);
      location.replace(target);
    }
  } catch {
    const message = document.querySelector("[role=status]");
    message.textContent = "Couldn’t verify local access. Run orqella open on this machine to unlock the dashboard.";
    if (serve) {
      const link = document.querySelector("a");
      link.href = direct;
      link.hidden = false;
    }
  }
})();
