import { createSession, discoverAdapter, shellChoice } from "./session.js";
const statusLine = document.querySelector("#status");
const products = document.querySelector("#products");
const review = document.querySelector("#review");
const errorLine = document.querySelector("[role=alert]");
const controls = document.querySelector("#controls");
const paused = document.querySelector("#paused");
const base = "/api/v1/shell/";
const ui = "/__orqella/ui/";
const lifetime = new AbortController();
const repairPreviews = new WeakMap();
let session;
let registry;
let preference;
let displayedPreference;
let adapter;

function report(error) {
  if (lifetime.signal.aborted) return;
  errorLine.textContent = error.message || "Could not reach this hub.";
  errorLine.focus();
}

function lock(message = "Recovery locked. Your sign-in changed or expired. Reopen recovery and review any installation again.") {
  if (lifetime.signal.aborted) return;
  lifetime.abort();
  session.close();
  registry = displayedPreference = preference = undefined;
  for (const picker of controls.querySelectorAll('input[type="file"]')) picker.value = "";
  publisher.reset();
  products.replaceChildren();
  review.replaceChildren();
  document.querySelector("#signed").replaceChildren();
  controls.remove();
  paused.hidden = true;
  document.querySelector("#recovery").textContent = "Reopen recovery";
  statusLine.tabIndex = -1;
  statusLine.textContent = message;
  statusLine.focus();
}

function watchSession() {
  session.subscribe(({ phase }) => {
    if (phase === "locked") return lock();
    controls.hidden = phase === "reconnecting";
    paused.hidden = !controls.hidden;
  });
  const { signal } = lifetime;
  const check = () => { if (!document.hidden) void session.check(); };
  window.addEventListener("focus", check, { signal });
  window.addEventListener("pageshow", event => { if (event.persisted) check(); }, { signal });
  document.addEventListener("visibilitychange", check, { signal });
  const timer = setInterval(check, 15000);
  signal.addEventListener("abort", () => clearInterval(timer));
}

function transport(path, options) {
  // Recovery ships with the daemon. Never downgrade to an unbound API call.
  if (path.startsWith(base) && !options.headers["X-Orqella-Session-Revision"]) {
    lock();
    throw new Error("Missing session revision");
  }
  // A repair must match the selected generation even during preview,
  // before there is a digest to send via the kit's approval option.
  const preview = repairPreviews.get(options.body);
  if (preview) {
    options.headers["X-Orqella-Revision"] = preview.revision;
    options.headers["X-Orqella-Repair"] = preview.generation;
  }
  return fetch(path, options);
}

async function request(path, options) {
  try {
    return await session.request(path, { limit: 32 * 1024 * 1024, ...options });
  } catch (error) {
    if (error.status === 401) lock();
    throw error;
  }
}

async function unlock() {
  session = createSession({ adapter, transport });
  const state = await session.connect();
  if (state.phase === "authorized") return true;
  session.close();
  // A cross-site navigation can omit the Strict cookie even though the
  // same-origin status request sees it. Re-enter the daemon gate.
  if (state.code === "reconnect_required") {
    location.reload();
    return false;
  }
  if (state.code === "proof_required") return false;
  if (state.code === "cookie") throw new Error("This client did not retain the sign-in cookie. Allow cookies for this hub and sign in again.");
  if (state.phase === "reconnecting") throw new Error("Could not reach the hub. Check your connection and reopen the dashboard.");
  throw new Error(`Could not verify hub access (${state.code}). Reconnect and try again.`);
}

function add(parent, tag, label) {
  const item = document.createElement(tag);
  item.textContent = label;
  parent.append(item);
  return item;
}

function action(parent, label, run) {
  const button = add(parent, "button", label);
  button.onclick = async () => {
    if (!button.isConnected || session.state.phase !== "authorized") return;
    const focused = document.activeElement === button;
    errorLine.textContent = "";
    button.disabled = true;
    try { await run(); } catch (error) { report(error); }
    finally {
      button.disabled = false;
      if (focused && document.activeElement === document.body && button.isConnected) button.focus();
    }
  };
}

function mutate(parent, label, change, subject) {
  const revision = registry.revision;
  action(parent, label, async () => {
    const endsSessions = change.action === "revoke" || change.action === "remove";
    const warning = endsSessions
      ? "\nSessions that opened this installation will be signed out, including other tabs sharing those sessions. Unsaved work may be lost. Close affected tabs before signing back in."
      : "";
    if (!confirm(`${label}?\n${subject}\nHub: ${registry.hub}\nThis affects the whole hub.${warning}`)) return;
    registry = await request(base + "products", {
      method: "POST", body: { revision, change },
    });
    if (registry.signed_out) {
      const reconnect = registry.reconnect_required;
      lock(`${change.action === "revoke" ? "Approval revoked" : "Installation removed"}. You’ve been signed out. Close affected tabs before signing back in.`);
      if (reconnect) location.reload();
      return;
    }
    await render();
    focusChoice(change.key);
  });
}

function launch(key, knownGood, reload = false) {
  if (session.state.phase !== "authorized") return;
  const selection = key === "embedded" ? key : `${key}~${registry.revision}${knownGood ? "~" + knownGood : ""}`;
  // location.replace() makes the selected document a new navigation. Carry
  // just the reload distinction, never a stored target or application URL.
  const query = location.search ? location.search.slice(1).split("&").filter(field =>
    !new URLSearchParams("?" + field).has("__orqella_reload")
  ) : [];
  if (reload && registry.products.some(p => p.key === key && p.releases[0].product.id === "io.orqella.focus")) {
    query.push("__orqella_reload=1");
  }
  const url = ui + encodeURIComponent(selection) + (query.length ? `?${query.join("&")}` : "") + location.hash;
  location.replace(adapter.documentUrl?.(url) ?? url);
}

async function open(key, knownGood) {
  if ((await session.check()).phase === "authorized") launch(key, knownGood);
}

async function changePreference(choice) {
  const revision = registry.revision;
  const expected = displayedPreference;
  const current = await request(base + "products");
  // Browser storage is synchronous; native clients compare in the same
  // operation that commits the new value across WebViews.
  let stored;
  if (!adapter.dashboardChoice) {
    try { stored = localStorage.getItem(preference); } catch { /* unavailable */ }
  }
  if (expected === undefined || current.hub !== registry.hub || current.revision !== revision ||
    registry.revision !== revision || (!adapter.dashboardChoice && stored !== expected) ||
    (choice && !current.overrides)) {
    throw new Error("The hub or your preference changed in another tab. Reload before choosing again.");
  }
  const value = choice && JSON.stringify(choice);
  try {
    if (adapter.dashboardChoice) {
      await adapter.dashboardChoice(current.hub, { expected, value }, lifetime.signal);
    } else {
      if (choice) localStorage.setItem(preference, value);
      else localStorage.removeItem(preference);
    }
  } catch {
    throw new Error("This client could not save the preference. Reload to check for changes or use a shell once.");
  }
  if (registry?.revision !== revision) throw new Error("The hub changed. Reload to check the saved preference.");
  if (choice) launch(choice.key);
  else {
    await render();
    focusChoice(current.default);
  }
}

function focusChoice(key) {
  const card = [...products.querySelectorAll("article")].find(item => item.dataset.key === key);
  (card?.querySelector("h2") ?? statusLine).focus();
}

// A successful install replaces the focused review controls. Continue from
// the exact installation, even when several publishers use the same ID.
function focusInstallation(id, channel) {
  const item = registry.products.find(({ origin, releases }) =>
    releases[0].product.id === id && (channel
      ? origin.kind === "publisher" && origin.repository === channel.repository && origin.key === channel.key
      : origin.kind === "local"));
  focusChoice(item?.key);
}

function choices(parent, key, subject, approval) {
  if (registry.overrides) {
    action(parent, "Use once", () => open(key));
    if (displayedPreference !== undefined) {
      action(parent, "Use on this client", () => changePreference({ key, approval }));
    }
  }
  if (key !== registry.default) mutate(parent, "Make hub default", { action: "select", key }, subject);
}

function previousHigh(status) {
  return status.below_previous_high ? ` · Manual only: below previously installed v${status.below_previous_high}` : "";
}

function connectEvidence(release) {
  const report = release.connect_report;
  if (!report && !release.product.profiles.includes("connect-shared-origin")) return "";
  if (!release.connect_attested) return "Shared-origin Connect unavailable: no matching passing report for this release." +
    (report ? `\nReported ${report.status} · suite ${report.suite} · ${report.product_id} ${report.version} · ${report.checks.join(", ")}\nTested tree SHA-256 ${report.tree_sha256}` : "");
  return `Shared-origin Connect · suite ${report.suite} · reported passed: ${report.checks.join(", ")}.\nTested tree SHA-256 ${report.tree_sha256}`;
}

function updates(section, key, subject) {
  const revision = registry.revision;
  const submit = apply_manifest => request(`${base}products/${encodeURIComponent(key)}/update`, {
    method: "POST", timeoutMs: 180000, body: { revision, apply_manifest },
  });
  const output = add(section, "span", "");
  output.setAttribute("role", "status");
  action(section, "Check for updates", async () => {
    output.textContent = "Checking…";
    try {
      const status = await submit();
      if (registry.revision !== revision) return;
      if (status.error) throw new Error(status.error);
      output.textContent = status.update_available ? `Available: ${status.latest}${previousHigh(status)}` : "Up to date";
      if (status.update_available) action(output, `Install ${status.latest}`, async () => {
        if (!confirm(`Update ${subject} to ${status.latest} on ${registry.hub}?${previousHigh(status)}\nSigned manifest: ${status.manifest_sha256}`)) return;
        await submit(status.manifest_sha256);
        registry = await request(base + "products");
        await render();
        focusChoice(key);
      });
    } catch (error) {
      output.textContent = "Check failed.";
      throw error;
    }
  });
}

function repair(section, item, subject, release = item.releases[0]) {
  const { revision, hub } = registry;
  const { generation, version, digest, product } = release;
  const retained = release !== item.releases[0];
  if (item.origin.kind === "local") {
    const panel = add(section, "details", "");
    add(panel, "summary", retained ? `Repair retained ${version} · ${digest.slice(0, 12)} from archive` : "Repair from local archive");
    const label = add(panel, "label", `Choose the original ${product.name} ${version} package. The inventory and content must match. `);
    const picker = add(label, "input", "");
    picker.type = "file";
    picker.accept = ".gz";
    const output = add(panel, "div", "");
    picker.onchange = () => reviewArchive(picker, output, generation);
    return;
  }
  action(section, retained ? `Repair retained ${version}` : `Repair ${version}`, async () => {
    if (!confirm(`Reinstall this exact signed release on ${hub}?\n${subject}\n${version} · ${digest}\nThis replaces the installed files for the whole hub and keeps the current settings.`)) return;
    await request(`${base}products/${encodeURIComponent(item.key)}/update`, {
      method: "POST", timeoutMs: 180000, body: { revision, repair_generation: generation },
    });
    registry = await request(base + "products");
    await render();
    if (lifetime.signal.aborted) return;
    statusLine.textContent = `${product.name} ${version} repaired on ${hub}. ${retained ? "The active version has not changed." : "Reopen the dashboard to load it."}`;
    focusChoice(item.key);
  });
}

async function render(failure, selection) {
  const snapshot = registry;
  const { raw, preferred: choice, supports: supported, official } = selection ?? await shellChoice(snapshot, adapter, window, lifetime.signal);
  if (lifetime.signal.aborted || registry !== snapshot) return;
  products.replaceChildren();
  review.replaceChildren();
  displayedPreference = raw;
  statusLine.tabIndex = -1;
  statusLine.textContent = `Hub: ${registry.hub}${registry.development ? " · Development directory overrides normal launches." : ""}`;
  add(products, "p", "Every dashboard has full access to your session, including machines, files and settings. Module permissions are separate.");
  // The isolated browser opens a fresh origin for each launch. Offer
  // only temporary choices here; there is no durable client preference.
  if (document.body.dataset.chooser === "once") {
    add(products, "p", "This choice lasts until you close the dashboard. Manage installations and defaults on the hub.");
    if (registry.history_state === "pending") add(products, "strong", "Signed dashboard history unavailable. Review it on the hub.");
    for (const item of registry.products) {
      if (item.revoked || (!registry.overrides && item.key !== registry.default)) continue;
      const [head] = item.releases;
      for (const release of item.releases) {
        const previous = release !== head;
        if ((previous && release.generation !== item.known_good) || !release.approved || !release.compatible ||
            !supported(release.product, release.connect_attested)) continue;
        const section = add(products, "article", "");
        add(section, "h2", `${release.product.name} ${release.version}`);
        add(section, "p", `${release.product.id} · ${item.origin.kind === "local" ? "Local · unsigned" : item.origin.repository}`);
        if (item.key === registry.default && !previous) add(section, "strong", "Hub default ");
        if (failure?.key === item.key && failure.generation === release.generation) {
          add(section, "p", "This copy could not be verified. Review it on the hub.");
          continue;
        }
        action(section, previous ? "Open known-good once" : "Use once",
          () => open(item.key, previous ? release.generation : undefined));
      }
    }
    return;
  }
  const historyPending = registry.history_state === "pending";
  if (historyPending) {
    const warning = "The previous registry was unreadable. This hub may no longer detect a downgrade or a publisher reusing an earlier version with different files.";
    add(products, "strong", "Signed dashboard history unavailable");
    add(products, "p", warning);
    add(products, "p", "The old files are quarantined on the hub, outside backups. You can keep using embedded and approved local dashboards.");
    mutate(products, "Acknowledge history loss", { action: "acknowledge_history_loss" },
      `${warning}\nYou must still review each publisher separately. This does not approve or install anything.`);
  }
  add(products, "p", registry.overrides
    ? "Use once opens a dashboard until you reload. A client preference applies to this profile and hub. The hub default applies to everyone without a preference."
    : "Client choices are disabled. Everyone follows the hub default. You can still open the official UI once for recovery.");
  // Pin the first-party public key with Core. Never source a suggested key
  // from the same network response that supplies the release under review.
  const focus = {
    product: "io.orqella.focus", repository: "orqella/orqella-focus",
    key: "U0xHS6bY1dDBefxPJSkwytOk9q7nCebBZsyF9PVRqP5Qlkf9JMdncing",
  };
  if (!historyPending && registry.overrides && !registry.products.some(p =>
    p.origin?.repository === focus.repository && p.origin?.key === focus.key &&
    p.releases[0]?.product.id === focus.product)) {
    const guide = add(products, "details", "");
    add(guide, "summary", "Try another interface · Focus");
    add(guide, "p", "Focus opens one app page and its machine switcher. It has full hub access. Review the publisher, supported clients and capabilities before installing. Choose Use once to keep your usual startup.");
    add(guide, "code", `${focus.product} · ${focus.repository} · ${focus.key}`);
    action(guide, "Fill in Focus publisher", () => {
      for (const [key, value] of Object.entries(focus)) publisher.elements.namedItem(key).value = value;
      document.querySelector("#signed").replaceChildren();
      document.querySelector("#publisher").open = true;
      publisher.querySelector("button").focus();
    });
  }
  if (displayedPreference === undefined) {
    add(products, "p", "Client storage is unavailable. This client follows the hub default.");
  } else if (displayedPreference !== null) {
    if (!choice) add(products, "p", "The saved dashboard is no longer approved or installed. This client follows the hub default.");
    action(products, "Clear client preference", () => changePreference(null));
  }
  mutate(products, registry.overrides ? "Disable client overrides" : "Allow client overrides",
    { action: "overrides", enabled: !registry.overrides }, "Client preferences");
  if (registry.development_error) {
    add(products, "p", `Development preview skipped: ${registry.development_error}. Fix the build folder, then reload.`);
    action(products, "Recheck development folder", () => location.reload());
    mutate(products, "Disable development folder", { action: "development", enabled: false },
      "Keep using normal launches even after the folder is repaired.");
  } else if (registry.development) {
    add(products, "p", adapter.client === "connect" && adapter.sharedOrigin
      ? "Live development files cannot run on shared-origin Connect. Open the official UI once or choose a supported dashboard."
      : "Reloading opens the development folder before any saved choice. Use once to bypass it for a single launch.");
    mutate(products, "Disable development folder", { action: "development", enabled: false },
      "Normal launches will use client preferences and the hub default.");
  }
  if (registry.suppress_development) mutate(products, "Allow configured development folder",
    { action: "development", enabled: true }, "Live development files can take precedence over installed products.");
  function card(key, name) {
    const section = add(products, "article", "");
    section.dataset.key = key;
    const title = add(section, "h2", name);
    title.tabIndex = -1;
    title.id = `choice-${key}`;
    section.setAttribute("aria-labelledby", title.id);
    if (key === registry.default) add(section, "strong", "Hub default ");
    if (choice === key) add(section, "strong", registry.overrides ? "Client preference" : "Client preference (disabled)");
    return section;
  }
  if (!official || registry.default === "embedded") {
    const embedded = card("embedded", `Official · embedded ${registry.embedded_version}`);
    choices(embedded, "embedded", "Official embedded UI");
    if (registry.review_official) {
      action(embedded, "Review official publisher", () => {
        for (const [key, value] of Object.entries(registry.review_official)) publisher.elements.namedItem(key).value = value;
        document.querySelector("#publisher").open = true;
        publisher.querySelector("button").focus();
        publisher.requestSubmit();
      });
    } else if (!historyPending && !registry.products.some(p => p.key === registry.official_key)) {
      updates(embedded, "embedded", "Official UI");
    }
  }
  const items = [...registry.products];
  if (failure) items.sort((a, b) => Number(b.key === failure.key) - Number(a.key === failure.key));
  for (const item of items) {
    const { key, origin, releases, revoked, pinned } = item;
    const { product, version, generation, compatible } = releases[0];
    const section = card(key, `${key === registry.official_key ? "Official · " : ""}${product.name} ${version}`);
    const source = origin.kind === "local" ? "Local · unsigned" : `Signed · ${origin.repository} · Key SHA-256 ${item.signer}`;
    const subject = `${product.id} · ${source}`;
    add(section, "p", subject);
    if (origin.kind === "publisher") {
      const details = add(section, "details", "");
      add(details, "summary", "Publisher public key");
      add(details, "code", origin.key);
    }
    add(section, "p", `Features: ${product.profiles.join(", ")} · Clients: ${product.clients.join(", ")}`);
    const failed = failure?.key === key && failure.generation === generation;
    if (failed) add(section, "strong", `Could not verify the installed files. ${pinned ? "Unpin to repair" : "Repair"} this release or open a different dashboard.`);
    if (revoked) {
      add(section, "strong", "Disabled · approval revoked");
      if (item.known_good) mutate(section, "Clear known-good protection", { action: "revoke", key },
        `${subject}\nThe disabled copy will no longer be protected from removal or pruning.`);
    } else {
      if (failed) action(section, "Retry selected release", () => open(key));
      else if (compatible && releases[0].approved && supported(product, releases[0].connect_attested)) {
        choices(section, key, `${product.name} ${version}\n${subject}\nTree SHA-256 ${releases[0].digest}`, item.approval);
      }
      else if (!compatible) add(section, "p", "This release is incompatible with the hub’s platform or protocols.");
      else if (!releases[0].approved) add(section, "p", "Review and approve this release before opening it.");
      else if (!product.clients.includes(adapter.client)) add(section, "p", `This release does not support this client (${adapter.client}).`);
      else add(section, "p", "Shared-origin Connect requires explicit support and a matching passing report.");
      mutate(section, pinned ? "Unpin" : "Pin version", { action: "pin", key, enabled: !pinned }, subject);
      if (origin.kind === "publisher") {
        if (!pinned) updates(section, key, subject);
        if (item.update?.checked_at) {
          const result = item.update.error || (item.update.update_available ? `Available: ${item.update.latest}${previousHigh(item.update)}` : "Up to date");
          add(section, "p", `Last check: ${new Date(item.update.checked_at).toLocaleString()} · ${result}`);
        }
        const checks = key === registry.default || item.check_when_inactive;
        add(section, "p", !registry.background_checks ? "Background checks are disabled in hub configuration."
          : pinned ? "Background checks and installation paused while pinned."
          : !checks ? "Background checks paused until this is the hub default."
          : item.auto_apply ? "Background checks and automatic installation enabled." : "Background checks only.");
        mutate(section, item.check_when_inactive ? "Check only when default" : "Check even when not default",
          { action: "check_when_inactive", key, enabled: !item.check_when_inactive },
          subject + (item.check_when_inactive ? "" : `\nThe hub will contact this publisher in the background.${item.auto_apply ? " Automatic installation is enabled." : ""}`));
        mutate(section, item.auto_apply ? "Disable automatic installation" : "Enable automatic installation",
          { action: "auto_apply", key, enabled: !item.auto_apply },
          subject + (item.auto_apply ? "" : `\nInstall signed releases after background checks${item.check_when_inactive ? ", even when not the default" : " while this is the default"}.`));
      }
      if (!failed && compatible && releases[0].approved && item.known_good !== generation) mutate(section, "Mark known good", { action: "confirm", key, generation }, subject);
      if (!pinned && compatible) repair(section, item, subject);
      mutate(section, "Revoke approval", { action: "revoke", key }, subject);
    }
    for (const release of releases) {
      const good = release.generation === item.known_good;
      add(section, "p", `${release.version}${good ? " · known good" : ""} · ${release.digest}`);
      const evidence = connectEvidence(release);
      if (evidence) add(section, "p", evidence);
      if (release.build) {
        const { builder, kit, revision } = release.build;
        add(section, "p", [`Built with ${builder}`, kit && `Shell Kit ${kit}`, revision, release.built_at]
          .filter(Boolean).join(" · "));
      }
      if (good && !revoked && release.approved && release.compatible && release.generation !== generation &&
         supported(release.product, release.connect_attested) && (registry.overrides || key === registry.default)) {
        if (failure?.generation === release.generation) {
          add(section, "strong", "The known-good copy could not be verified either.");
        } else {
          action(section, "Open known-good once", () => open(key, release.generation));
        }
      }
      if (!release.approved && (release.generation === generation || !revoked) && (!historyPending || origin.kind === "local")) {
        const reviewed_connect = origin.kind === "local" ? release.connect_report?.tree_sha256 : undefined;
        mutate(section, "Approve full access", { action: "approve", key, generation: release.generation, reviewed_connect },
          `${subject}\n${release.version} · ${release.digest}\n${evidence ? evidence + "\n" : ""}` +
          (reviewed_connect ? "Confirm you reviewed this unsigned report and trust this dashboard to share the Connect origin with other hubs.\n" : "") +
          "This grants full dashboard privileges.");
      }
      if (release.approved && !pinned && !revoked && release.compatible && release.generation !== generation &&
          failure?.generation !== release.generation) {
        mutate(section, `Restore ${release.version}`, { action: "rollback", key, generation: release.generation },
          `${subject}\n${release.digest}${item.auto_apply ? "\nAutomatic updates will be paused." : ""}`);
      }
      if (release.approved && !pinned && !revoked && release.compatible && release.generation !== generation) {
        repair(section, item, subject, release);
      }
    }
    if (key !== registry.default && !pinned && !item.known_good) mutate(section, "Remove releases", { action: "remove", key },
      `${subject}\nThis removes all release files and approvals. Browser data stays on each client.` +
      (origin.kind === "publisher" ? "\nThe hub keeps the binding hash, version numbers and manifest fingerprints to check future reinstalls." : ""));
  }
  document.querySelector("#install").hidden = false;
  document.querySelector("#publisher").hidden = historyPending;
  document.querySelector("#signed").replaceChildren();
}

const publisher = document.querySelector("#publisher form");
publisher.oninput = () => document.querySelector("#signed").replaceChildren();
publisher.onsubmit = async event => {
  event.preventDefault();
  if (session.state.phase !== "authorized") return;
  const signed = document.querySelector("#signed");
  const binding = () => Object.fromEntries(new FormData(publisher));
  const body = binding();
  const publish = review => request(base + "publisher", {
    method: "POST", body, timeoutMs: 180000, review,
  });
  signed.textContent = "Checking signed releases…";
  try {
    const { review, digest } = await publish();
    if (lifetime.signal.aborted || JSON.stringify(binding()) !== JSON.stringify(body)) return;
    const { product, repository, key } = review.channel;
    const subject = `${product} ${review.manifest.version}${previousHigh(review)}\n${repository}\nKey SHA-256 ${review.signer}\n${key}`;
    signed.replaceChildren();
    add(signed, "p", "Signature verified. Compare this key with the publisher’s public key before allowing full dashboard access.");
    add(signed, "code", subject);
    add(signed, "p", `Features: ${review.manifest.product.profiles.join(", ")} · Clients: ${review.manifest.product.clients.join(", ")}`);
    const evidence = connectEvidence({ ...review.manifest, connect_attested: review.connect_attested });
    if (evidence) add(signed, "p", evidence);
    const list = add(signed, "details", "");
    add(list, "summary", "View signed inventory");
    add(list, "code", JSON.stringify(review.manifest, null, 2));
    action(signed, "Approve publisher and install", async () => {
      if (!confirm(`Allow this publisher full dashboard access on ${registry.hub}, including future signed updates for this product and source?\n${subject}`)) return;
      await publish({ digest });
      registry = await request(base + "products");
      await render();
      focusInstallation(product, review.channel);
    });
    action(signed, "Cancel review", () => {
      signed.replaceChildren();
      publisher.querySelector("button").focus();
    });
  } catch (error) { signed.replaceChildren(); report(error); }
};

const localPicker = document.querySelector('#install input[type="file"]');
localPicker.onchange = () => reviewArchive(localPicker, review);

async function reviewArchive(picker, output, generation) {
  if (lifetime.signal.aborted) return;
  const [file] = picker.files;
  output.replaceChildren();
  errorLine.textContent = "";
  if (!file) return;
  const revision = registry.revision;
  const upload = async review => {
    if (file.size > 64 * 1024 * 1024) throw new Error("Choose an archive no larger than 64 MiB.");
    const body = new Uint8Array(await file.arrayBuffer());
    if (file !== picker.files[0] || revision !== registry?.revision) throw new Error("Review the current file again.");
    if (generation && !review) repairPreviews.set(body, { revision, generation });
    return request(base + "package", { method: "POST", body, review });
  };
  try {
    const { digest, manifest, connect_attested } = await upload();
    if (file !== picker.files[0] || revision !== registry?.revision) return;
    const subject = `${manifest.product.name} ${manifest.version} · ${manifest.product.id}`;
    add(output, "h2", subject);
    add(output, "p", `Unsigned archive · SHA-256 ${digest}`);
    add(output, "p", `Features: ${manifest.product.profiles.join(", ")} · Clients: ${manifest.product.clients.join(", ")}`);
    const evidence = connectEvidence({ ...manifest, connect_attested });
    if (evidence) add(output, "p", evidence);
    let reviewed;
    if (manifest.connect_report) {
      const label = add(output, "label", "");
      reviewed = document.createElement("input");
      reviewed.type = "checkbox";
      label.append(reviewed, " I reviewed this unsigned report and trust this dashboard to share the Connect origin with other hubs.");
    }
    const list = add(output, "details", "");
    add(list, "summary", `${manifest.assets.length} public files`);
    add(list, "code", JSON.stringify(manifest, null, 2));
    action(output, generation ? "Approve and repair" : "Approve and install", async () => {
      if (reviewed && !reviewed.checked) {
        report(new Error("Review the unsigned Connect report before installing."));
        reviewed.focus();
        return;
      }
      const effect = generation ? "Only the reviewed copy will be replaced. The selected version stays the same."
        : "This replaces the current release of the same local product.";
      if (!confirm(`Give this unsigned shell full dashboard access on ${registry.hub}?\n${subject}\nSHA-256 ${digest}\n${effect}`)) return;
      await upload({ digest, revision, repair: generation, reviewedConnect: manifest.connect_report?.tree_sha256 });
      registry = await request(base + "products");
      await render();
      if (lifetime.signal.aborted) return;
      if (generation) statusLine.textContent = `${subject} repaired. The selected version stays the same.`;
      focusInstallation(manifest.product.id);
    });
    action(output, "Cancel review", () => {
      picker.value = "";
      output.replaceChildren();
      picker.focus();
    });
  } catch (error) { if (file === picker.files[0] && revision === registry?.revision) report(error); }
}

// A one-document choice, never an installation, approval or preference
// change. The server still validates the generation at document delivery.
function resolveFocusShortcut(selection, params) {
  const identifier = /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,95}$/;
  if (!params.has("focus") || [...params.keys()].some(key =>
      !["focus", "focusNode", "focusHub", "direct", "__orqella_transport"].includes(key)) ||
      ["focus", "focusNode", "focusHub"].some(key => params.has(key) &&
        (params.getAll(key).length !== 1 || !identifier.test(params.get(key)))) ||
      (params.has("focusNode") && !params.has("focusHub")) ||
      (params.has("focusHub") && params.get("focusHub") !== registry.hub)) return null;
  const matches = registry.products.filter(item => {
    const release = item.releases[0];
    return !item.revoked && (registry.overrides || item.key === registry.default) &&
      release?.approved && release.compatible && release.product.id === "io.orqella.focus" &&
      selection.supports(release.product, release.connect_attested);
  });
  return matches.length === 1 ? matches[0].key : null;
}

async function boot() {
  adapter = discoverAdapter();
  for (const link of document.querySelectorAll("a[href]")) {
    const path = link.getAttribute("href") + location.search;
    link.href = adapter.documentUrl?.(path) ?? path;
  }
  if (!await unlock()) {
    const local = ["orqella.localhost", "localhost", "127.0.0.1", "[::1]"].includes(location.hostname);
    if (adapter.client === "browser" && local) {
      document.title = "Sign in on this computer · Orqella";
      document.querySelector("h1").textContent = "Sign in on this computer";
      statusLine.textContent = "Locked. Run orqella open on this computer to sign in.";
      document.querySelector("#localSignIn").hidden = false;
      const copy = document.querySelector("#copyCommand");
      copy.onclick = async () => {
        try {
          await navigator.clipboard.writeText("orqella open");
          statusLine.textContent = "Command copied. Run it in a terminal on this computer.";
        } catch {
          statusLine.textContent = "Select the command below and copy it manually.";
        }
      };
    } else {
      statusLine.textContent = "Locked. Reconnect to this hub from your original client to sign in.";
    }
    return;
  }
  document.querySelector("#localSignIn").remove();
  registry = await request(base + "products");
  const selection = await shellChoice(registry, adapter);
  preference = selection.preference;
  if (document.body.dataset.mode === "boot") {
    const params = new URLSearchParams(location.search);
    if (["focus", "focusNode", "focusHub"].some(key => params.has(key))) {
      const key = resolveFocusShortcut(selection, params);
      if (key) return launch(key);
      // A failed shortcut cannot carry its destination into recovery.
      for (const key of [...params.keys()]) if (key !== "__orqella_transport") params.delete(key);
      const path = "/__orqella/recovery" + (params.size ? `?${params}` : "");
      history.replaceState(null, "", adapter.documentUrl?.(path) ?? path);
      for (const link of document.querySelectorAll("a[href]")) {
        const url = new URL(link.href);
        url.search = location.search;
        link.href = url;
      }
      report(new Error("Could not open Focus. Check the page link and hub identity, then review the installed, approved dashboards for this client."));
    } else {
      if (selection.allowed) return launch(selection.key, undefined, performance.getEntriesByType("navigation")[0]?.type === "reload");
      report(new Error(`The selected shell is unavailable on this client (${adapter.client}). Open the official UI once or choose another shell.`));
    }
  }
  watchSession();
  const failed = location.pathname.match(/\/__orqella\/ui\/([a-f0-9]{64})(?:~([a-f0-9-]+)(?:~([a-f0-9-]+))?)?$/);
  if (failed && document.body.dataset.mode === "recovery") {
    const [, key, revision, generation] = failed;
    const item = registry.products.find(p => p.key === key && !p.revoked);
    const release = item?.releases.find(r => r.generation === (generation || item.releases[0].generation));
    const path = "/__orqella/recovery" + location.search;
    history.replaceState(null, "", adapter.documentUrl?.(path) ?? path);
    if (revision === registry.revision && (registry.overrides || key === registry.default) &&
      (!generation || (generation === item?.known_good && generation !== item.releases[0].generation)) &&
      release?.approved && release.compatible && selection.supports(release.product, release.connect_attested)) {
      report(new Error(`Could not load ${release.product.name} ${release.version}. Your selections are unchanged.`));
      await render({ key, generation: release.generation }, selection);
      return;
    }
    report(new Error("This dashboard launch is no longer available. Review the current choices below."));
  }
  await render(undefined, selection);
}
boot().catch(error => {
  if (lifetime.signal.aborted) return;
  statusLine.textContent = "Dashboard launch interrupted.";
  if (error.code === "adapter") {
    history.replaceState(null, "", location.pathname + location.search);
    for (const link of document.querySelectorAll("a[href]")) link.remove();
    report(new Error("This client is incompatible with the hub. Update or restore the client and reconnect. You can also open Shells and recovery from a supported browser on the hub."));
    return;
  }
  report(error);
});
