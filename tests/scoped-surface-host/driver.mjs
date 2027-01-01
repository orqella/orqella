import { createServer } from "node:http";
import { readFile, mkdir, writeFile, readdir } from "node:fs/promises";
import { spawn } from "node:child_process";
import { join } from "node:path";

const repo = process.env.PROBE_REPO || "/core";
const here = "/probe";
const port = 31910;
const results = "/test-artifacts/results";
const profiles = "/test-artifacts/profiles";
await mkdir(results, { recursive: true });
await mkdir(profiles, { recursive: true });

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
const requests = [];
let moduleHtml = "";

async function prepare() {
  const sdk = await readFile(join(repo, "src/assets/sdk.js"), "utf8");
  const moduleDriver = await readFile(join(here, "fixtures/module-driver.js"), "utf8");
  moduleHtml = `<!doctype html><html><head><meta charset="utf-8"><title>Sample module</title></head><body>
<p id="module-marker">Scoped sample module</p><textarea id="draft" aria-label="Draft"></textarea>
<script>${sdk}</script><script>${moduleDriver}</script></body></html>`;
}

function send(response, status, body, type = "application/json; charset=utf-8") {
  response.writeHead(status, {
    "Content-Type": type, "Cache-Control": "no-store", "X-Content-Type-Options": "nosniff",
  });
  response.end(body);
}

async function handler(request, response) {
  const url = new URL(request.url, `http://${request.headers.host || "trusted.orqella.localhost"}`);
  const host = (request.headers.host || "").split(":")[0].toLowerCase();
  requests.push({
    at: Date.now(), host, path: url.pathname, method: request.method,
    cookie: request.headers.cookie || null, authorization: request.headers.authorization || null,
    serviceWorker: request.headers["service-worker"] || null,
    destination: request.headers["sec-fetch-dest"] || null,
  });
  try {
    const work = host.endsWith(".modules.orqella.localhost");
    if (work) {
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
      if (url.pathname === "/m/sample/" || url.pathname === "/m/sample") {
        return send(response, 200, moduleHtml, types[".html"]);
      }
      return send(response, 404, "not found", "text/plain");
    }
    if (url.pathname === "/" || url.pathname === "/__orqella/view/v1") {
      let html = await readFile(join(repo, "surface-host/index.html"), "utf8");
      html = html.replace('<script type="module" src="/__orqella/view-assets/host.js"></script>',
        '<script src="/__scoped_fixture__.js"></script>\n  <script type="module" src="/__orqella/view-assets/host.js"></script>');
      return send(response, 200, html, types[".html"]);
    }
    if (url.pathname === "/__scoped_fixture__.js") {
      return send(response, 200, await readFile(join(here, "fixtures/fixture.js")), types[".js"]);
    }
    if (url.pathname === "/__probe/module.html") return send(response, 200, moduleHtml, types[".html"]);
    if (url.pathname === "/assets/theme.css") return send(response, 200, "", types[".css"]);
    if (url.pathname.startsWith("/__orqella/view-assets/")) {
      const name = url.pathname.slice("/__orqella/view-assets/".length);
      if (!Object.hasOwn(assetFiles, name)) return send(response, 404, "not found", "text/plain");
      const type = name.endsWith(".js") ? types[".js"] : types[".html"];
      return send(response, 200, await readFile(assetFiles[name]), type);
    }
    return send(response, 404, "not found", "text/plain");
  } catch (error) {
    return send(response, 500, String(error), "text/plain");
  }
}

await prepare();
const server = createServer(handler);
await new Promise((resolve, reject) => {
  server.once("error", reject);
  server.listen(port, "::", resolve);
});

let sequence = 0;
const summary = {};
async function run(label, caseName, { ids = ["one"], profile = caseName, timeout = 30000 } = {}) {
  sequence += 1;
  const out = join(results, `${String(sequence).padStart(2, "0")}-${label}.json`);
  const urls = ids.map(id =>
    `http://trusted.orqella.localhost:${port}/?case=${encodeURIComponent(caseName)}&id=${encodeURIComponent(id)}`).join("\n");
  const profilePath = join(profiles, profile);
  const start = requests.length;
  const started = Date.now();
  const run = await new Promise(resolve => {
    const child = spawn("/test-artifacts/probe-multi", [profilePath, out, String(timeout), urls], {
      env: { ...process.env, WEBKIT_DISABLE_DMABUF_RENDERER: "1", WEBKIT_DMABUF_RENDERER_FORCE_SHM: "1" },
    });
    let stdout = "", stderr = "";
    child.stdout.on("data", chunk => { stdout += chunk; });
    child.stderr.on("data", chunk => { stderr += chunk; });
    const timer = setTimeout(() => child.kill("SIGTERM"), timeout + 5000);
    child.on("close", (status, signal) => {
      clearTimeout(timer);
      resolve({ label, caseName, urls, status, signal, elapsedMs: Date.now() - started,
        stdout: stdout.slice(-1000), stderr: stderr.slice(-3000) });
    });
  });
  let parsed;
  try { parsed = JSON.parse(await readFile(out, "utf8")); }
  catch (error) { parsed = [{ fatal: `missing probe output: ${error}` }]; }
  const seen = requests.slice(start);
  summary[label] = {
    ...run, result: parsed,
    network: {
      count: seen.length,
      cookies: seen.filter(r => r.cookie).length,
      authorizations: seen.filter(r => r.authorization).length,
      serviceWorkerRequests: seen.filter(r => r.serviceWorker || r.destination === "serviceworker").length,
      topPaths: [...new Set(seen.filter(r => !r.host.endsWith(".modules.orqella.localhost")).map(r => r.path))].sort(),
      workPaths: [...new Set(seen.filter(r => r.host.endsWith(".modules.orqella.localhost")).map(r => r.path))].sort(),
    },
  };
  return summary[label];
}

const only = process.env.PROBE_ONLY;
if (!only || only === "basic") await run("basic", "basic");
if (!only || only === "renew") await run("renew", "renew");
if (!only || only === "paused") await run("paused", "paused");
if (!only || only === "race") {
  await run("concurrent-adopt", "concurrent-adopt", { timeout: 40000 });
  await run("suspend-during-adopt", "suspend-during-adopt", { timeout: 40000 });
  await run("conceal-during-adopt", "conceal-during-adopt", { timeout: 40000 });
  await run("dispose-during-adopt", "dispose-during-adopt", { timeout: 40000 });
  await run("cross-purge", "cross-purge", { ids: ["a", "b"], profile: "cross-purge", timeout: 45000 });
}
if (!only || only === "expired") await run("expired", "expired");
if (!only || only === "denied") await run("denied", "denied");
if (!only || only === "transient") await run("transient-probes", "transient-probes", { timeout: 45000 });
if (!only || only === "changed") await run("changed", "changed");
if (!only || only === "split") {
  await run("split-adopt", "split-adopt");
  await run("split-races", "split-races", { timeout: 45000 });
}
if (!only || only === "conceal-scope") await run("conceal-scope", "conceal-scope");
if (!only || only === "mark-changed") await run("mark-changed", "mark-changed");
if (!only || only === "conceal-retry") await run("conceal-retry", "conceal-retry", { timeout: 45000 });
if (!only || only === "forget") await run("forget", "forget");
if (!only || only === "revoke") await run("revoke", "revoke");
if (!only || only === "restart") {
  await run("restart-seed", "restart-seed", { profile: "restart" });
  await run("restart", "restart", { profile: "restart", timeout: 35000 });
}
if (!only || only === "duplicate") await run("duplicate", "duplicate", { ids: ["a", "b"], profile: "duplicate", timeout: 35000 });

function expect(condition, label, detail) {
  if (!condition) {
    console.error(`scoped-surface-host check failed: ${label}`, JSON.stringify(detail || null));
    process.exitCode = 1;
  }
}
if (summary["split-adopt"]?.result?.[0]) {
  const r = summary["split-adopt"].result[0];
  expect(r.verify?.ok === true && r.verify?.state === "candidate_verified" &&
    r.verify?.revision === "2".repeat(64) && r.verify?.attemptGeneration === 7,
    "split verify exact", r);
  expect(r.midControl?.paused === true && r.midControl?.changed === false &&
    r.midControl?.phase !== "authorized", "split verify stays paused", r);
  expect(r.midInfo?.marker === r.before?.marker && r.midInfo?.draft === "split-draft" &&
    r.moduleDuringVerify === 0, "split verify retains DOM without module I/O", r);
  expect(r.mismatch?.ok === false && r.mismatch?.state === "paused" &&
    r.mismatch?.attemptGeneration === 6 && r.afterMismatch?.paused === true &&
    r.afterMismatch?.changed === false && r.afterMismatch?.phase !== "authorized",
    "split commit rejects wrong attempt generation without mutating", r);
  expect(r.commit?.ok === true && r.commit?.state === "authorized" &&
    r.commit?.revision === "2".repeat(64) && r.commit?.attemptGeneration === 7 &&
    r.after?.marker === r.before?.marker &&
    r.after?.draft === "split-draft" && r.iframeCount === 1 && r.bootMessages === 1,
    "split commit retains single DOM", r);
}
if (summary["split-races"]?.result?.[0]) {
  const r = summary["split-races"].result[0];
  expect(r.verify?.ok === true && r.verify?.attemptGeneration === 9 &&
    r.suspend?.ok === true && r.commit?.ok === false &&
    r.commit?.state === "paused" && r.commit?.attemptGeneration === 9 &&
    r.suspendedControl?.paused === true &&
    r.after?.marker === r.before?.marker && r.after?.draft === "split-race-draft" &&
    r.moduleDuringCommit === 0 && r.iframeCount === 1 && r.bootMessages === 1,
    "split suspend during commit cancels resume and retains DOM", r);
}
if (summary["conceal-scope"]?.result?.[0]) {
  const r = summary["conceal-scope"].result[0];
  expect(r.wrong?.ok === false && r.wrong?.retryable === false && r.wrongIframe === 1 &&
    r.wrongRows?.includes("scope-exact-draft") && r.wrongRows?.includes("sibling-survives"),
    "wrong conceal scope rejected before hide", r);
  expect(r.right?.ok === true && r.right?.state === "concealed" &&
    r.right?.purgeState === "cleared" &&
    r.right?.purgeScope?.approval === "22222222-2222-4222-8222-222222222222" &&
    r.right?.purgeScope?.destination?.id === "sample",
    "exact conceal clears", r);
  expect(Array.isArray(r.finalRows) && r.finalRows.length === 1 &&
    r.finalRows[0] === "sibling-survives" && r.iframeCount === 0,
    "exact conceal preserves sibling row", r);
}
if (summary["mark-changed"]?.result?.[0]) {
  const r = summary["mark-changed"].result[0];
  expect(r.first?.ok === true && r.first?.state === "changed" &&
    r.firstState?.changed === true && r.firstState?.paused === true &&
    r.statusText?.includes("access changed") && r.retryHidden === false &&
    r.afterInfo?.marker === r.before?.marker && r.afterInfo?.draft === "mark-changed-draft" &&
    r.second?.ok === true && r.changedAdopt?.ok === false && r.changedAdopt?.changed === true &&
    r.rowsAfter?.includes("mark-changed-draft") && r.iframeCount === 1 && r.bootMessages === 1,
    "markChanged retains copyable DOM and blocks adopt", r);
}
const files = {};
for (const name of await readdir(profiles)) {
  const walk = async dir => {
    const list = [];
    for (const item of await readdir(dir, { withFileTypes: true })) {
      if (item.isDirectory()) list.push(...await walk(join(dir, item.name)));
      else list.push(join(dir, item.name));
    }
    return list;
  };
  try { files[name] = await walk(join(profiles, name)); } catch {}
}
summary.profileFiles = files;
await writeFile(join(results, "summary.json"), JSON.stringify(summary, null, 2));
console.log(JSON.stringify(summary, null, 2));
await new Promise(resolve => server.close(resolve));
