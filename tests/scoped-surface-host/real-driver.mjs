import { createServer } from "node:http";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { spawn, spawnSync } from "node:child_process";
import { mkdir, readFile, writeFile, rm, readdir } from "node:fs/promises";
import { join } from "node:path";

const repo = process.env.PROBE_REPO || "/core";
const daemon = process.env.ORQELLA_DAEMON || "/orqella";
const here = "/probe";
const trustedPort = 31910;
const daemonPort = Number(process.env.REAL_DAEMON_PORT || 31920);
const daemonOrigin = `http://127.0.0.1:${daemonPort}`;
const artifacts = "/test-artifacts";
const hub = join(artifacts, "real-hub");
const userHome = join(artifacts, "real-user");
const moduleDir = join(artifacts, "real-module");
const results = join(artifacts, "results");
const profiles = join(artifacts, "profiles");
await rm(hub, { recursive: true, force: true });
await rm(userHome, { recursive: true, force: true });
await rm(moduleDir, { recursive: true, force: true });
await rm(join(profiles, "real"), { recursive: true, force: true });
await mkdir(join(hub, "config"), { recursive: true });
await mkdir(userHome, { recursive: true });
await mkdir(moduleDir, { recursive: true });
await mkdir(results, { recursive: true });
await mkdir(profiles, { recursive: true });

const env = {
  PATH: process.env.PATH, HOME: userHome, ORQELLA_HOME: hub,
  LANG: "C.UTF-8", GIT_CONFIG_NOSYSTEM: "1", GIT_TERMINAL_PROMPT: "0",
};
const moduleDriver = await readFile(join(here, "fixtures/module-driver.js"), "utf8");
await writeFile(join(hub, "config/config.toml"), `config_version = 3
machine_id = "real-hub"
proxy = []
[server]
port = ${daemonPort}
[tailnet]
enabled = false
auto_serve = false
fleet = false
[shell]
auto_check = false
auto_apply = false
[onboarding]
completed = true
`);
await writeFile(join(moduleDir, "module.toml"), `schema = 1
id = "sample"
name = "Sample"
version = "1.0.0"
api_version = "1"
entry = "index.html"
permissions = []
`);
await writeFile(join(moduleDir, "index.html"), `<!doctype html><html><head><meta charset="utf-8"><title>Real Sample</title></head>
<body><p id="module-marker">Real scoped sample module</p><textarea id="draft" aria-label="Draft"></textarea>
<script>${moduleDriver}</script></body></html>`);

const install = spawnSync(daemon, ["module", "install", moduleDir], { env, encoding: "utf8", timeout: 30000 });
if (install.status !== 0) {
  console.error("module install failed", install.status, install.stdout, install.stderr);
  process.exit(1);
}
const daemonLog = join(artifacts, "real-daemon.log");
await writeFile(daemonLog, "");
const daemonProcess = spawn(daemon, ["serve"], { env, stdio: ["ignore", "pipe", "pipe"] });
daemonProcess.stdout.on("data", chunk => writeFile(daemonLog, chunk, { flag: "a" }).catch(() => {}));
daemonProcess.stderr.on("data", chunk => writeFile(daemonLog, chunk, { flag: "a" }).catch(() => {}));
let daemonStopped = false;
async function stopDaemon() {
  if (daemonStopped) return;
  daemonStopped = true;
  daemonProcess.kill("SIGTERM");
  await new Promise(resolve => {
    const timer = setTimeout(() => { daemonProcess.kill("SIGKILL"); resolve(); }, 2000);
    daemonProcess.once("exit", () => { clearTimeout(timer); resolve(); });
  });
}

const assetFiles = {
  "host.js": join(repo, "surface-host/host.js"),
  "scoped-adapter.js": join(repo, "surface-host/scoped-adapter.js"),
  "scoped-host.js": join(repo, "surface-host/scoped-host.js"),
  "recovery.js": join(repo, "surface-host/recovery.js"),
  "board.js": join(repo, "surface-host/board.js"),
  "app.js": join(repo, "surface-host/app.js"),
  "services.js": join(repo, "surface-host/services.js"),
  "instance-tabs.js": join(repo, "surface-host/instance-tabs.js"),
  "kit.js": join(repo, "shell-kit/kit.js"),
  "recovery-store.js": join(repo, "shell-kit/recovery-store.js"),
  "apps.js": join(repo, "shell-kit/apps.js"),
  "workspace.js": join(repo, "shell-kit/workspace.js"),
  "destinations.js": join(repo, "shell-kit/destinations.js"),
  "surfaces.js": join(repo, "shell-kit/surfaces.js"),
  "origins.js": join(repo, "shell-kit/origins.js"),
  "broker.js": join(repo, "shell-kit/broker.js"),
  "recording.js": join(repo, "shell-kit/recording.js"),
  "checkpoints.js": join(repo, "shell-kit/checkpoints.js"),
};
const types = { ".html": "text/html; charset=utf-8", ".js": "application/javascript; charset=utf-8", ".css": "text/css; charset=utf-8" };
let activeLease = null, candidateLease = null, useCandidate = false, candidateInvalid = false;
let appliedCandidateRevision = null;
let receipt = null, credential = null, bootstrapToken = null;
const nativeRequests = [];
const workRequests = [];

function send(response, status, body, type = "application/json; charset=utf-8", extra = {}) {
  response.writeHead(status, {
    "Content-Type": type, "Cache-Control": "no-store", "X-Content-Type-Options": "nosniff", ...extra,
  });
  response.end(body);
}
function currentLease() {
  if (useCandidate && candidateLease) {
    return { ...candidateLease, cookie: candidateInvalid ? "invalid-token" : candidateLease.cookie };
  }
  return activeLease;
}
function extractCookie(response, name) {
  const values = response.headers.getSetCookie?.() || [];
  for (const value of values) {
    if (value.startsWith(`${name}=`)) return value.split(";", 1)[0].slice(name.length + 1);
  }
  const raw = response.headers.get("set-cookie") || "";
  const match = raw.match(new RegExp(`(?:^|,\\s*)${name}=([^;]+)`));
  return match?.[1] || null;
}
async function daemonFetch(lease, path, method = "GET", headers = {}, body = null) {
  const target = new URL(path, daemonOrigin);
  const response = await fetch(target, {
    method, redirect: "manual", body: body === undefined ? null : body,
    headers: {
      ...headers,
      "X-Orqella-Page-Host": lease.pageHost,
      Cookie: `orqella_app_access=${lease.cookie}`,
    },
  });
  return response;
}
async function sessionRevision(lease) {
  const response = await daemonFetch(lease, "/__orqella/session");
  if (!response.ok) throw new Error(`page session failed: ${response.status} ${await response.text()}`);
  const session = await response.json();
  if (session.privileged !== true || !/^[a-f0-9]{64}$/.test(session.session_revision || "")) {
    throw new Error("real page session is not privileged");
  }
  return session.session_revision;
}
async function redeemGrant() {
  const response = await fetch(daemonOrigin + "/__orqella/approvals/v1/renew", {
    method: "POST",
    headers: {
      "X-Orqella": "1", "X-Orqella-Bootstrap": bootstrapToken,
      "Content-Type": "application/json", Cookie: homeCookie,
      "X-Orqella-Session-Revision": homeRevision,
    },
    body: JSON.stringify({ receipt, credential }),
  });
  if (!response.ok) throw new Error(`renew failed: ${response.status} ${await response.text()}`);
  const grant = await response.json();
  if (!/^[a-f0-9]{32}$/.test(grant.code || "")) throw new Error("renew grant code is invalid");
  const pageHost = new URL(grant.origin).hostname;
  const redeem = await fetch(`${daemonOrigin}/?__orqella_access=${grant.code}`, {
    method: "GET", redirect: "manual", headers: { "X-Orqella-Page-Host": pageHost },
  });
  if (![302, 303].includes(redeem.status)) throw new Error(`page redeem failed: ${redeem.status} ${await redeem.text()}`);
  const cookie = extractCookie(redeem, "orqella_app_access");
  if (!cookie) throw new Error("page redeem did not set the scoped cookie");
  const lease = { pageHost, cookie };
  lease.revision = await sessionRevision(lease);
  return lease;
}

let homeCookie = null, homeRevision = null;

async function proxyNative(request, response) {
  let raw = "";
  for await (const chunk of request) raw += chunk;
  const input = JSON.parse(raw || "{}");
  const method = String(input.method || "GET").toUpperCase();
  const headers = { ...(input.headers || {}) };
  delete headers.Cookie; delete headers.cookie; delete headers.Authorization; delete headers.authorization;
  const lease = currentLease();
  if (!lease) return send(response, 503, JSON.stringify({ error: "no scoped lease" }));
  const forwarded = await daemonFetch(lease, input.path, method, headers,
    input.body === null || input.body === undefined ? null : input.body);
  const body = await forwarded.text();
  const entry = {
    at: Date.now(), path: input.path, method,
    revision: headers["X-Orqella-Session-Revision"] || null,
    pageRevision: lease.revision, cookieInvalid: lease.cookie === "invalid-token",
    status: forwarded.status,
  };
  nativeRequests.push(entry);
  return send(response, forwarded.status, body, forwarded.headers.get("content-type") || "application/json");
}

async function handler(request, response) {
  const url = new URL(request.url, `http://${request.headers.host || "trusted.orqella.localhost"}`);
  const host = (request.headers.host || "").split(":")[0].toLowerCase();
  if (host.endsWith(".modules.orqella.localhost")) {
    workRequests.push({ path: url.pathname, method: request.method,
      cookie: request.headers.cookie || null, authorization: request.headers.authorization || null });
    if (url.pathname === "/module-bootstrap.html") {
      return send(response, 200, await readFile(join(repo, "web-client/module-bootstrap.html")), types[".html"]);
    }
    if (url.pathname === "/module-bootstrap.js") {
      return send(response, 200, await readFile(join(repo, "web-client/module-bootstrap.js")), types[".js"]);
    }
    if (url.pathname === "/module-sw.js") {
      return send(response, 200, await readFile(join(repo, "web-client/module-sw.js")), types[".js"]);
    }
    if (url.pathname === "/module-bridge.js") {
      return send(response, 200, await readFile(join(repo, "web-client/module-bridge.js")), types[".js"]);
    }
    const lease = activeLease;
    if (!lease) return send(response, 503, "no active scoped lease", "text/plain");
    const forwarded = await daemonFetch(lease, url.pathname + url.search, request.method);
    const body = await forwarded.arrayBuffer();
    return send(response, forwarded.status, Buffer.from(body),
      forwarded.headers.get("content-type") || "application/octet-stream");
  }
  if (url.pathname === "/__native/transport" && request.method === "POST") return proxyNative(request, response);
  if (url.pathname === "/__native/state") {
    return send(response, 200, JSON.stringify({
      activeRevision: activeLease?.revision || null,
      candidateRevision: candidateLease?.revision || null,
      useCandidate, candidateInvalid, requestCount: nativeRequests.length, requests: nativeRequests,
    }));
  }
  if (url.pathname === "/__native/renew" && request.method === "POST") {
    candidateLease = await redeemGrant();
    useCandidate = false;
    candidateInvalid = false;
    return send(response, 200, JSON.stringify({ ok: true, revision: candidateLease.revision }));
  }
  if (url.pathname === "/__native/use-candidate" && request.method === "POST") {
    if (!candidateLease) return send(response, 409, JSON.stringify({ error: "no candidate" }));
    useCandidate = true;
    candidateInvalid = url.searchParams.get("invalid") === "1";
    return send(response, 200, JSON.stringify({ ok: true, invalid: candidateInvalid }));
  }
  if (url.pathname === "/__native/commit-candidate" && request.method === "POST") {
    if (!candidateLease) return send(response, 409, JSON.stringify({ error: "no candidate" }));
    activeLease = candidateLease;
    appliedCandidateRevision = candidateLease.revision;
    candidateLease = null;
    useCandidate = false;
    candidateInvalid = false;
    return send(response, 200, JSON.stringify({ ok: true }));
  }
  if (url.pathname === "/" || url.pathname === "/__orqella/view/v1") {
    let html = await readFile(join(repo, "surface-host/index.html"), "utf8");
    html = html.replace('<script type="module" src="/__orqella/view-assets/host.js"></script>',
      '<script src="/__real_fixture__.js"></script>\n  <script type="module" src="/__orqella/view-assets/host.js"></script>');
    return send(response, 200, html, types[".html"]);
  }
  if (url.pathname === "/__real_fixture__.js") {
    return send(response, 200, await readFile(join(here, "fixtures/real-fixture.js")), types[".js"]);
  }
  if (url.pathname === "/assets/theme.css") return send(response, 200, "", types[".css"]);
  if (url.pathname.startsWith("/__orqella/view-assets/")) {
    const name = url.pathname.slice("/__orqella/view-assets/".length);
    if (!Object.hasOwn(assetFiles, name)) return send(response, 404, "not found", "text/plain");
    return send(response, 200, await readFile(assetFiles[name]), name.endsWith(".js") ? types[".js"] : types[".html"]);
  }
  return send(response, 404, "not found", "text/plain");
}

// Wait for the real disposable daemon.
for (let attempt = 0; attempt < 200; attempt++) {
  try {
    const health = await fetch(daemonOrigin + "/healthz", { signal: AbortSignal.timeout(500) });
    if (health.ok) break;
  } catch {}
  if (attempt === 199) throw new Error("real daemon did not become ready");
  await new Promise(resolve => setTimeout(resolve, 50));
}
bootstrapToken = (await readFile(join(hub, "data/bootstrap.token"), "utf8")).trim();
const bootstrapResponse = await fetch(daemonOrigin + "/__orqella/bootstrap", {
  method: "POST", headers: { "X-Orqella": "1", "X-Orqella-Bootstrap": bootstrapToken },
});
if (!bootstrapResponse.ok) throw new Error(`bootstrap failed: ${bootstrapResponse.status} ${await bootstrapResponse.text()}`);
homeCookie = extractCookie(bootstrapResponse, "orqella_session");
if (!homeCookie) throw new Error("Home bootstrap cookie missing");
const homeSessionResponse = await fetch(daemonOrigin + "/__orqella/session", {
  headers: { Cookie: `orqella_session=${homeCookie}` },
});
const homeSession = await homeSessionResponse.json();
homeRevision = homeSession.session_revision;
if (!homeRevision) throw new Error("Home session revision missing");
const review = await fetch(daemonOrigin + "/api/v1/views/approvals/review", {
  method: "POST",
  headers: {
    "X-Orqella": "1", Cookie: `orqella_session=${homeCookie}`,
    "X-Orqella-Session-Revision": homeRevision, "Content-Type": "application/json",
  },
  body: JSON.stringify({
    machine: "real-hub", destination: { kind: "module", id: "sample" },
    device: randomUUID(), action: randomUUID(), label: "Real scoped host probe",
  }),
});
if (!review.ok) throw new Error(`approval review failed: ${review.status} ${await review.text()}`);
const reviewed = await review.json();
credential = randomBytes(32).toString("base64url");
if (credential.length !== 43) throw new Error("invalid fixture credential length");
const commit = await fetch(daemonOrigin + "/api/v1/views/approvals/commit", {
  method: "POST",
  headers: {
    "X-Orqella": "1", Cookie: `orqella_session=${homeCookie}`,
    "X-Orqella-Session-Revision": homeRevision, "Content-Type": "application/json",
  },
  body: JSON.stringify({ review: reviewed.review, credential }),
});
if (!commit.ok) throw new Error(`approval commit failed: ${commit.status} ${await commit.text()}`);
receipt = (await commit.json()).receipt;
if (!receipt) throw new Error("approval receipt missing");
activeLease = await redeemGrant();
const initialPageRevision = activeLease.revision;

const server = createServer(async (request, response) => {
  try { await handler(request, response); }
  catch (error) { send(response, 500, JSON.stringify({ error: String(error?.stack || error) })); }
});
await new Promise((resolve, reject) => {
  server.once("error", reject);
  server.listen(trustedPort, "::", resolve);
});

const out = join(results, "real-probe.json");
const url = `http://trusted.orqella.localhost:${trustedPort}/?case=real`;
const started = Date.now();
const probeRun = await new Promise(resolve => {
  const child = spawn("/test-artifacts/probe-multi", [join(profiles, "real"), out, "50000", url], {
    env: { ...process.env, WEBKIT_DISABLE_DMABUF_RENDERER: "1", WEBKIT_DMABUF_RENDERER_FORCE_SHM: "1" },
  });
  let stderr = "", stdout = "";
  child.stdout.on("data", chunk => { stdout += chunk; });
  child.stderr.on("data", chunk => { stderr += chunk; });
  const timer = setTimeout(() => child.kill("SIGTERM"), 60000);
  child.on("close", (status, signal) => {
    clearTimeout(timer);
    resolve({ status, signal, elapsedMs: Date.now() - started,
      stdout: stdout.slice(-1000), stderr: stderr.slice(-4000) });
  });
});
let parsed;
try { parsed = JSON.parse(await readFile(out, "utf8")); }
catch (error) { parsed = [{ fatal: `missing real probe output: ${error}` }]; }
const real = parsed[0] || {};
const checks = {
  noFatal: !real.fatal,
  startupSessionFirst: real.startup?.requests?.[0]?.path === "/__orqella/session",
  startupRevisionBound: (real.startup?.requests || [])
    .filter(item => item.path.startsWith("/api/"))
    .every(item => item.revision === item.pageRevision && item.status === 200),
  invalidCookie401IsPaused: real.denied?.ok === false && real.denied?.changed === false &&
    real.denied?.state === "paused" && real.deniedControl?.paused === true &&
    real.deniedControl?.concealed === false,
  expiryDenialRetainsDraft: Array.isArray(real.deniedRows) && real.deniedRows.includes("real-draft") &&
    real.deniedRequests?.some(item => item.status === 401 && item.cookieInvalid === true),
  candidateAdoptionRetainsDom: real.adopted?.ok === true && real.after?.marker === real.before?.marker &&
    real.after?.draft === "real-draft" && real.afterIframeCount === 1 && real.afterBootMessages === 1,
  candidateProbesRevisionBound: (real.adoptRequests || [])
    .filter(item => item.path.startsWith("/api/"))
    .every(item => item.revision === item.pageRevision && item.status === 200),
  candidateAdoptionNoModuleFetch: !(real.adoptRequests || []).some(item =>
    !item.path.startsWith("/__orqella/session") && !item.path.startsWith("/api/")),
  explicitConcealExactScopePurge: real.concealed?.ok === true &&
    real.beforeConceal?.includes("real-draft") && real.beforeConceal?.includes("real-sibling-survives") &&
    real.afterConceal?.length === 1 && real.afterConceal[0] === "real-sibling-survives" &&
    real.iframeCount === 0,
  nativeHadNoBrowserCookies: workRequests.every(item => !item.cookie && !item.authorization),
};
const failedChecks = Object.entries(checks).filter(([, ok]) => !ok).map(([name]) => name);
const summary = {
  run: { url, ...probeRun },
  checks,
  result: parsed,
  network: {
    nativeCount: nativeRequests.length,
    native: nativeRequests,
    workCount: workRequests.length,
    workCookies: workRequests.filter(item => item.cookie).length,
    workAuthorizations: workRequests.filter(item => item.authorization).length,
    work: workRequests,
  },
  revisions: { initial: initialPageRevision, final: activeLease.revision, candidate: appliedCandidateRevision },
  profileFiles: await (async () => {
    const walk = async dir => {
      const list = [];
      for (const item of await readdir(dir, { withFileTypes: true })) {
        if (item.isDirectory()) list.push(...await walk(join(dir, item.name)));
        else list.push(join(dir, item.name));
      }
      return list;
    };
    try { return await walk(join(profiles, "real")); } catch { return []; }
  })(),
};
await writeFile(join(results, "summary.json"), JSON.stringify(summary, null, 2));
console.log(JSON.stringify(summary, null, 2));
await new Promise(resolve => server.close(resolve));
await stopDaemon();
if (failedChecks.length) {
  console.error(`Real scoped host checks failed: ${failedChecks.join(", ")}`);
  process.exitCode = 1;
}
