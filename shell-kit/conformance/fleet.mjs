import { execFileSync, fork, spawn } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { once } from "node:events";
import { existsSync, readFileSync } from "node:fs";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";

export const daemon = resolve(process.env.ORQELLA_TEST_DAEMON || fileURLToPath(
  new URL(`../../target/debug/orqella${process.platform === "win32" ? ".exe" : ""}`, import.meta.url)));

// Never invoke a configured agent. This program only writes a fixture in
// the disposable daemon's workshop, including a file omitted from previews.
export const buildAgent = `
const fs = require("node:fs");
if (!fs.existsSync("module.toml")) fs.writeFileSync("module.toml",
  "schema=1\\nid='fixture'\\nname='Fixture'\\napi_version='1'\\nversion='1.0.0'\\nentry='index.html'\\npermissions=['app.open']\\n");
fs.appendFileSync("index.html", "<p>new line</p>");
fs.writeFileSync("data.bin", Buffer.alloc(150000 + fs.statSync("index.html").size));
console.log(JSON.stringify({session_id:"fixture-session"}));
`;

export async function catalogFixture(t, { backend = false } = {}) {
  const versions = [], archives = new Map();
  const index = { schema: 1, modules: [{ id: "widget", name: "Widget", publisher: { name: "Fixture" }, versions }] };
  const server = createServer((req, res) => {
    if (req.url === "/index.json") return res.end(JSON.stringify(index));
    if (archives.has(req.url)) return res.end(archives.get(req.url));
    res.writeHead(404).end();
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => { server.closeAllConnections(); server.close(); });
  const origin = `http://127.0.0.1:${server.address().port}`;
  const indexUrl = `${origin}/index.json`;
  const peer = await machine(t, { indexUrl });
  const source = join(peer.home, "source");
  await mkdir(source);
  async function publish(version, program) {
    await writeFile(join(source, "module.toml"), `schema=1
id="widget"
name="Widget"
version="${version}"
api_version="1"
permissions=${JSON.stringify(backend ? ["storage", "backend"] : ["storage", "app.open"])}
entry="index.html"
${backend ? `[backend]
kind="sidecar"
command=${JSON.stringify([process.execPath, "server.cjs"])}
sandbox=false
ready_timeout_ms=3000` : ""}
`);
    await writeFile(join(source, "index.html"), `<p>${version}</p>`);
    if (backend) await writeFile(join(source, "server.cjs"), program);
    const env = { PATH: process.env.PATH, SystemRoot: process.env.SystemRoot, HOME: join(peer.home, "user"), ORQELLA_HOME: peer.home };
    execFileSync(daemon, ["module", "sign", source], { stdio: "ignore", env });
    const { digest } = JSON.parse(await readFile(join(source, "ORQELLA_SIGNATURE.json"), "utf8"));
    const files = ["module.toml", "index.html"];
    if (backend) files.push("server.cjs");
    const bytes = execFileSync("tar", ["-czf", "-", ...files], { cwd: source, env, stdio: ["ignore", "pipe", "ignore"] });
    const path = `/${version}.tar.gz`;
    archives.set(path, bytes);
    versions.push({ version, distributions: [{ tree_sha256: digest, source: {
      type: "archive", url: origin + path, format: "tar.gz", size: bytes.length,
      sha256: createHash("sha256").update(bytes).digest("hex"),
    } }] });
  }
  return { peer, source, publish, versions, indexUrl };
}

export function atlasArchive(hub) {
  const kit = fileURLToPath(new URL("../", import.meta.url));
  const build = join(hub.home, "atlas");
  const examples = existsSync(join(kit, "examples")) ? join(kit, "examples") : join(kit, "../examples");
  execFileSync("sh", ["build.sh", kit, build], { cwd: join(examples, "atlas"),
    env: { PATH: process.env.PATH, ORQELLA_HOME: hub.home, ORQELLA: daemon } });
  const { version } = JSON.parse(readFileSync(join(build, "shell.json"), "utf8"));
  return join(build, `dist/orqella-shell-${version}.tar.gz`);
}

export async function installProducts(hub, page) {
  const archivePath = atlasArchive(hub);
  await hub.unlock(page, "/__orqella/recovery");
  await page.locator("#install summary").first().click();
  for (const [archive, id] of [[process.env.ORQELLA_OFFICIAL_PACKAGE, "io.orqella.shell"],
    [archivePath, "io.orqella.examples.atlas"]]) {
    await page.locator('#install input[type="file"]').setInputFiles(archive);
    await page.getByText("Approve and install").waitFor();
    const report = page.getByLabel(/I reviewed this unsigned report/);
    if (await report.count()) await report.check();
    page.once("dialog", dialog => dialog.accept());
    await page.getByText("Approve and install").click();
    await page.locator("#products article", { hasText: id }).waitFor();
  }
}

async function freePort() {
  const socket = createServer();
  socket.listen(0, "127.0.0.1");
  await once(socket, "listening");
  const { port } = socket.address();
  await new Promise(resolve => socket.close(resolve));
  return port;
}

// Only synthetic credentials, inside a fresh portable home. Never log argv
// containing proof, a configuration file, or browser requests.
export async function machine(t, { peer, web, version = "1.0.0", permissions = [], providers = [], secondCard = false, serve = false,
  machineId = randomUUID().replaceAll("-", ""), apps = false, routes = [], fresh = false, buildAgent, instances = false, loopbackFleet,
  indexUrl = "http://127.0.0.1:1/index.json" } = {}) {
  const owner = fork(new URL("./fixture-owner.mjs", import.meta.url), [daemon], {
    env: { TMPDIR: tmpdir(), TEMP: tmpdir(), SystemRoot: process.env.SystemRoot },
    execArgv: [], detached: true, stdio: ["ignore", "ignore", "ignore", "ipc"],
  });
  const exited = once(owner, "exit").then(([code]) => code, () => -1);
  t.after(async () => {
    if (owner.connected) owner.disconnect();
    if (await exited !== 0) throw new Error("Fixture cleanup failed");
  });
  async function command(message) {
    const reply = once(owner, "message");
    if (message && owner.connected) owner.send(message, () => {});
    const result = await Promise.race([reply, exited]);
    if (!Array.isArray(result)) throw new Error("Fixture owner exited");
    return result[0];
  }
  const home = await command();
  const stop = () => command({ stop: true });
  const env = { PATH: process.env.PATH, SystemRoot: process.env.SystemRoot,
    HOME: join(home, "user"), SHELL: "/bin/sh", PIP_NO_INDEX: "1",
    ORQELLA_HOME: home, GIT_CONFIG_NOSYSTEM: "1",
    GIT_CONFIG_GLOBAL: join(home, "gitconfig"), GIT_TERMINAL_PROMPT: "0" };
  await mkdir(env.HOME);
  if (web) env.ORQELLA_WEB_DIR = web;
  if (serve || loopbackFleet) {
    // Simulate Serve identity on the fixture listener only. Never call a
    // real Tailscale CLI, change Serve configuration or discover peers.
    const status = { BackendState: "Running", Self: { DNSName: "127.0.0.1." } };
    if (loopbackFleet) {
      if (!Number.isInteger(loopbackFleet.port) || loopbackFleet.port < 1 || loopbackFleet.port > 65535) {
        throw new Error("Invalid loopback fixture port");
      }
      env.SSL_CERT_FILE = loopbackFleet.cert;
      status.Self = { ID: "hub-1", DNSName: "hub.example.ts.net." };
      status.Peer = { studio: { ID: "peer-1", DNSName: "127.0.0.1.", HostName: "Peer", Online: true } };
    }
    env.ORQELLA_TAILSCALE_BIN = join(home, "test-tailnet");
    await writeFile(env.ORQELLA_TAILSCALE_BIN, `#!/bin/sh
case "$1" in
  status) echo '${JSON.stringify(status)}' ;;
  serve) [ "$2" = status ] && echo '{}' ;;
  whois) [ "$3" = 100.64.0.9 ] && echo '{"Node":{"StableID":"test","MachineAuthorized":true},"UserProfile":{"LoginName":"fixture@example.test"}}' ;;
  *) exit 1 ;;
esac
`, { mode: 0o700 });
  }
  const token = randomUUID().replaceAll("-", "");
  const port = await freePort();
  const origin = `http://127.0.0.1:${port}`;
  const config = join(home, "config");
  await mkdir(config);
  if (buildAgent) await writeFile(join(home, "build-agent.cjs"), buildAgent);
  await writeFile(join(config, "config.toml"), `
config_version = 3
machine_id = "${machineId}"
peer_token = "${token}"
${apps ? "" : "proxy = []"}
${buildAgent ? `[agent]
preset = "custom"
command = ${JSON.stringify(process.execPath)}
args = [${JSON.stringify(join(home, "build-agent.cjs"))}]` : ""}
${apps ? `[[proxy]]
id = "demo"
base_url = "http://127.0.0.1:${Number.isInteger(apps) ? apps : 1}"
host = "demo.orqella.localhost"
[agent.viewer]
kind = "module"
module = "sample"
path = "/?session={session}"` : ""}
${fresh ? '[agent]\npreset = ""\ncommand = ""\nargs = []' : ""}
[server]
port = ${port}
[tailnet]
enabled = ${serve || !!loopbackFleet}
auto_serve = false
fleet = ${!!loopbackFleet}
${loopbackFleet ? `serve_port = ${loopbackFleet.port}` : ""}
[shell]
auto_check = false
auto_apply = false
[onboarding]
completed = ${!fresh}
[modules]
index_url = ${JSON.stringify(indexUrl)}
${peer ? peer.route : ""}
${routes.join("\n")}`);
  await writeFile(join(config, "theme.css"), ":root { --private-override: present; }");
  const sample = join(home, "sample");
  await mkdir(sample);
  if (instances === "operations") {
    await writeFile(join(sample, "counter.cjs"), `
      let count = 0;
      require("node:http").createServer((req,res) => {
        if (req.headers["x-orqella-module-token"] !== process.env.ORQELLA_MODULE_TOKEN)
          return res.writeHead(401).end();
        if (req.url === "/health") return res.end("ok");
        if (req.method !== "POST") return res.writeHead(405).end();
        if (req.url === "/api/instances/increment.v1") count++;
        else if (req.url !== "/api/instances/count.v1") return res.writeHead(404).end();
        res.end(JSON.stringify({count}));
      }).listen(Number(process.env.ORQELLA_MODULE_PORT),"127.0.0.1");`);
  }
  await mkdir(join(home, "folders", `only-${version}`), { recursive: true });
  await writeFile(join(sample, "module.toml"), `schema = 1
id = "sample"
name = "Probe"
version = "${version}"
api_version = "1"
entry = "index.html"
overview = "index.html"
settings = "index.html"
permissions = ${JSON.stringify(permissions)}
${instances ? "[instances]\nnavigation = 1" : ""}
${instances === "operations" ? `
[[instances.exports]]
name="count.v1"
kind="query"
output={count="number"}
[[instances.exports]]
name="increment.v1"
kind="action"
output={count="number"}
[backend]
kind="sidecar"
command=${JSON.stringify([process.execPath, "counter.cjs"])}
sandbox=false
ready_timeout_ms=4000` : ""}
[ui]
frame_origins = ${JSON.stringify(providers)}
[[config.fields]]
key = "caption"
type = "text"
label = "Caption"
default = "Probe"
[[config.fields]]
key = "scale"
type = "number"
label = "Scale"
min = 0
max = 4
step = 0.25
default = 1
[[config.fields]]
key = "compact"
type = "boolean"
label = "Compact"
default = true
[[config.fields]]
key = "unit"
type = "select"
label = "Unit"
default = "metric"
options = [{ value = "metric", label = "Metric" }, { value = "other", label = "Other" }]
`);
  if (providers.length) {
    await writeFile(join(sample, "nested.html"), '<html><head><link rel="stylesheet" href="/assets/theme.css"></head><body><b>nested</b><script src="child.js"></script></body></html>');
    await writeFile(join(sample, "child.js"), `document.querySelector("b").textContent = "child-${version}";`);
  }
  await writeFile(join(sample, "index.html"), `<!doctype html>
<head><link rel="stylesheet" href="/assets/theme.css"><link rel="stylesheet" href="/assets/module.css"></head>
<body><p class="card">waiting</p>${providers.length ? '<iframe src="nested.html"></iframe>' : ""}<script>
window.orqella.ready(async context => {
  let info;
  try { info = await window.orqella.call("module.info"); }
  catch (error) {
    if (error.message === "Module disconnected.") return;
    throw error;
  }
  document.querySelector("p").textContent = [context.node.id, context.surface, info.id, info.version].join(":");
  if (context.instances?.navigation === 1) {
    const pick = document.createElement("button");
    pick.textContent = "Switch machine";
    pick.onclick = () => window.orqella.call("instances.pick");
    document.body.append(pick);
  }
  ${instances === "recovery" ? `
  if (context.surface !== "page" || context.view_state !== 1) return;
  const input = document.createElement("textarea");
  input.id = "draft"; input.setAttribute("aria-label", "Draft"); input.disabled = true;
  const status = document.createElement("p"); status.id = "saved";
  const submit = document.createElement("button"); submit.textContent = "Submit"; submit.disabled = true;
  document.body.append(input, submit, status);
  let uncertain = false;
  try {
    const recovery = await window.orqella.viewState({
      schema: "fixture.draft", version: 1,
      restore(state) {
        if (state && (typeof state.text !== "string" || typeof state.uncertain !== "boolean")) return false;
        input.value = state?.text || ""; uncertain = state?.uncertain || false;
        status.textContent = uncertain ? "Check previous submission" : "Ready";
        return true;
      },
    });
    let running = false, pending = false;
    window.saveDraft = async () => {
      status.textContent = "Saving";
      pending = true;
      if (running) return;
      running = true;
      try {
        while (pending) {
          pending = false;
          await recovery.save({ text: input.value, uncertain }, { dirty: !!input.value || uncertain });
        }
        status.textContent = uncertain ? "Check previous submission" : "Saved";
      } catch (error) { status.textContent = error.message; }
      finally { running = false; }
    };
    window.discardDraft = () => recovery.discard();
    input.oninput = window.saveDraft;
    submit.onclick = async () => {
      uncertain = true; await window.saveDraft();
      await window.orqella.call("storage.set", { key: "submitted", value: input.value }).catch(() => {});
    };
    input.disabled = submit.disabled = false;
  } catch (error) { status.textContent = error.message; }
  ` : ""}
  ${instances === "tabs" ? `
  if (context.instances?.tabs !== 1) return;
  const secondary = new URLSearchParams(location.search).get("__orqella_pane") === "1";
  const nonce = new URLSearchParams(location.hash.slice(1)).get("__orqella_frame");
  const { port1: port, port2 } = new MessageChannel();
  window.tabCommands = [];
  window.fixtureTabs = [];
  const drafts = new Map();
  let selected, serial = 0, recovery, saving, pending = false;
  window.saveTabs = () => {
    if (!recovery) return Promise.resolve();
    pending = true;
    saving ??= (async () => {
      while (pending) {
        pending = false;
        const tabs = window.fixtureTabs.map(tab => ({ ...tab, text: drafts.get(tab.id).value }));
        await recovery.save({ tabs, selected: selected || null, serial }, { dirty: tabs.some(tab => tab.text) });
      }
    })().finally(() => { saving = undefined; });
    return saving;
  };
  function report() {
    port.postMessage({ type: "tabs", tabs: window.fixtureTabs, selected });
    window.saveTabs().catch(error => { window.recoveryError = error.message; });
  }
  function choose(id) {
    selected = id;
    for (const [key, field] of drafts) field.hidden = key !== id;
    report();
  }
  function field(id, text = "") {
    const field = document.createElement("textarea");
    field.dataset.tab = id;
    field.setAttribute("aria-label", "Draft " + id);
    document.body.append(field);
    drafts.set(id, field);
    field.value = text;
    field.oninput = () => window.saveTabs().catch(error => { window.recoveryError = error.message; });
  }
  function addTab() {
    const id = String(++serial);
    field(id);
    window.fixtureTabs.push({ id, title: "Task " + id });
    choose(id);
  }
  port.onmessage = ({ data }) => {
    if (data.type === "join") {
      if (data.secondary !== secondary) return;
      port.postMessage({ type: "joined" });
      if (!secondary && !window.fixtureTabs.length) addTab(); else report();
      return;
    }
    window.tabCommands.push(data);
    if (data.type === "new") addTab();
    if (data.type === "select" && drafts.has(data.id)) choose(data.id);
    if (data.type === "close" && drafts.has(data.id)) {
      drafts.get(data.id).remove(); drafts.delete(data.id);
      window.fixtureTabs = window.fixtureTabs.filter(tab => tab.id !== data.id);
      choose(window.fixtureTabs.at(-1)?.id);
    }
  };
  window.askMachine = () => port.postMessage({ type: "choose" });
  if (context.view_state === 1) recovery = await window.orqella.viewState({
    schema: "fixture.tabs", version: 1,
    restore(state) {
      if (!state) return true;
      if (!Array.isArray(state.tabs) || !Number.isSafeInteger(state.serial)) return false;
      serial = state.serial; selected = state.selected;
      for (const tab of state.tabs) {
        if (typeof tab.id !== "string" || typeof tab.title !== "string" || typeof tab.text !== "string") return false;
        field(tab.id, tab.text); drafts.get(tab.id).hidden = tab.id !== selected;
        window.fixtureTabs.push({ id: tab.id, title: tab.title });
      }
      return true;
    },
  });
  parent.postMessage({ type: "orqella:instance-tabs", nonce }, context.origin, [port2]);
  ` : ""}
});
</script></body>`);
  if (!fresh) {
    const install = spawn(daemon, ["module", "install", sample], { env, stdio: "ignore", timeout: 15000 });
    if ((await once(install, "exit"))[0] !== 0) throw new Error("Test module installation failed");
  }
  if (secondCard) {
    const other = join(home, "second");
    await mkdir(other);
    await writeFile(join(other, "module.toml"), `schema = 1
id = "second"
name = "Second"
version = "1.0.0"
api_version = "1"
overview = "index.html"
`);
    await writeFile(join(other, "index.html"), "<!doctype html><p>Second probe</p>");
    execFileSync(daemon, ["module", "install", other], { env, timeout: 15000, stdio: "ignore" });
  }
  async function start() {
    await command({ start: env });
    for (let attempt = 0; attempt < 150; attempt++) {
      if (!owner.connected) throw new Error("Fixture owner exited");
      if (await fetch(origin + (serve ? "/__orqella/session" : "/healthz"), { signal: AbortSignal.timeout(1000) })
        .then(async r => r.ok && (!serve || (await r.json()).tailnet), () => false)) return;
      await delay(50);
    }
    throw new Error("Fixture daemon did not become ready");
  }
  await start();
  return {
    origin, stop, folders: join(home, "folders"), home,
    async restart() { await stop(); await start(); },
    shell(...args) {
      return execFileSync(daemon, ["shell", ...args], { env, cwd: home, encoding: "utf8",
        timeout: 30000, stdio: ["ignore", "pipe", "pipe"] });
    },
    route: `[[peers]]\nid = "peer"\nname = "Peer"\ntransport = "direct"\nurl = "${origin}"\ntoken = "${token}"`,
    routeAs: (id, machine = machineId) =>
      `[[peers]]\nid = "${id}"\nmachine_id = "${machine}"\nname = "Peer"\ntransport = "direct"\nurl = "${origin}"\ntoken = "${token}"`,
    async unlock(page, path = "/?start", canonical = false) {
      const proof = (await readFile(join(home, "data/bootstrap.token"), "utf8")).trim();
      try {
        const base = canonical ? `http://orqella.localhost:${port}` : origin;
        await page.goto(`${base}${path}#orqella_bootstrap=${proof}`);
      } catch {
        throw new Error("Fixture bootstrap navigation failed");
      }
    },
  };
}
