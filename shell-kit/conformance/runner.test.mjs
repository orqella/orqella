import assert from "node:assert/strict";
import { execFileSync, spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import { existsSync } from "node:fs";
import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { daemon } from "./fleet.mjs";

test("a killed test worker releases its daemon, running sidecar and disposable home", { timeout: 20000 }, async t => {
  const worker = spawn(process.execPath, ["--input-type=module", "-e", `
    import { machine } from ${JSON.stringify(new URL("./fleet.mjs", import.meta.url).href)};
    const { home, origin } = await machine({ after() {} }, { fresh: true });
    process.send({ home, origin });
  `], { stdio: ["ignore", "ignore", "ignore", "ipc"] });
  t.after(() => worker.kill("SIGKILL"));
  const exit = once(worker, "exit");
  const [{ home, origin }] = await Promise.race([once(worker, "message"), exit.then(() => {
    throw new Error("Test worker failed to start");
  })]);
  const path = join(home, "watch");
  await mkdir(path);
  await writeFile(join(path, "module.toml"), `schema=1
id="watch"
name="Watch"
version="1.0.0"
entry="index.html"
permissions=["backend"]
[backend]
kind="sidecar"
command=${JSON.stringify([process.execPath, "watch.cjs"])}
sandbox=false
`);
  await writeFile(join(path, "index.html"), "<p>Watch</p>");
  await writeFile(join(path, "watch.cjs"), `
    const port = process.env.ORQELLA_MODULE_PORT;
    require("node:http").createServer((_, response) => response.end("ok"))
      .listen(Number(port), "127.0.0.1", () =>
        require("node:fs").writeFileSync(process.env.ORQELLA_HOME + "/port", port));
  `);
  const proof = (await readFile(join(home, "data/bootstrap.token"), "utf8")).trim();
  const session = await fetch(origin + "/__orqella/bootstrap", {
    method: "POST", headers: { "X-Orqella": "1", "X-Orqella-Bootstrap": proof },
  });
  assert.equal(session.status, 200);
  const headers = { Cookie: session.headers.get("set-cookie").split(";")[0],
    "X-Orqella": "1", "Content-Type": "application/json" };
  async function post(route, data) {
    const response = await fetch(origin + "/api/v1/nodes/local/modules/" + route,
      { method: "POST", headers, body: JSON.stringify(data) });
    assert.equal(response.status, 200, route);
    return response.json();
  }
  const request = { action: "install", path };
  const { plan } = await post("lifecycle", { ...request, preview: true });
  const { module } = await post("lifecycle", { ...request, confirmation: plan.confirmation });
  const saved = await post("watch/permissions/reviewed", {
    permissions: ["backend"], permission_revision: module.permission_revision, sandbox_acknowledged: true,
  });
  assert.ok(!saved.sidecar_error);
  const sidecar = "http://127.0.0.1:" + await readFile(join(home, "port"), "utf8");
  assert.equal((await fetch(sidecar)).status, 200);
  worker.kill("SIGKILL");
  await exit;
  const deadline = Date.now() + 7000;
  while (existsSync(home) && Date.now() < deadline) await delay(50);
  assert.equal(existsSync(home), false);
  for (const url of [sidecar, origin + "/healthz"]) {
    await assert.rejects(fetch(url, { signal: AbortSignal.timeout(1000) }),
      error => error.cause?.code === "ECONNREFUSED");
  }
});

test("candidate reports distinguish absent, broken and unassessed claims, redact failures and clean up", {
  timeout: 60000,
}, async t => {
  const dir = await mkdtemp(join(tmpdir(), "runner-private-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  let kit = fileURLToPath(new URL("../", import.meta.url));
  if (!existsSync(join(kit, "contracts/protocols.json"))) {
    execFileSync("sh", [join(kit, "archive.sh"), dir]);
    const archive = (await readdir(dir)).find(name => name.endsWith(".tar.gz"));
    execFileSync("tar", ["-xzf", join(dir, archive), "-C", dir]);
    kit = dir;
  }
  const secret = "private-fixture-123456";
  const project = join(dir, secret);
  const spec = join(project, "shell.json");
  execFileSync(daemon, ["shell", "init", project, "--id", "example.test.runner", "--name", secret]);
  async function run(code, ...args) {
    const result = spawnSync(process.execPath, [join(kit, "conformance/run.mjs"), daemon, project, ...args], {
      env: { ...process.env, ORQELLA_CONNECT_SITE: "", TMPDIR: dir, TMP: dir, TEMP: dir }, encoding: "utf8", timeout: 25000,
    });
    assert.ok(![secret, dir].some(value => (result.stdout + result.stderr).includes(value)));
    assert.equal(result.status, code);
    assert.ok(!(await readdir(dir)).some(name => name.startsWith("orqella-kit-")));
    return JSON.parse(result.stdout);
  }
  const absent = await run(2, "modules,connect-shared-origin");
  assert.equal(absent.status, "unsupported");
  assert.ok(absent.scenarios.some(s => s.id === "modules" && s.reason === "not-declared"));
  assert.equal(Object.hasOwn(absent, "connect_report"), false);
  const unsupportedClient = await run(2, "core", "--simulate=desktop");
  assert.deepEqual(unsupportedClient.scenarios.at(-1), { id: "core.client", status: "unsupported", reason: "not-declared" });
  const specData = JSON.parse(await readFile(spec));
  specData.product.profiles.push("modules");
  await writeFile(spec, JSON.stringify(specData));
  const partial = await run(0, "core");
  assert.deepEqual(partial.unassessed, ["modules"]);
  const broken = await run(1, "modules");
  assert.deepEqual(broken.scenarios.at(-1), { id: "modules.surface", status: "failed" });
  const evidence = join(dir, "results.jsonl");
  const archive = join(project, "dist/orqella-shell-0.1.0.tar.gz");
  execFileSync(daemon, ["shell", "pack", project]);
  async function matrix(records, expected) {
    await writeFile(evidence, records.map(row => typeof row === "string" ? row : JSON.stringify(row)).join("\n"));
    const result = spawnSync(process.execPath, [join(kit, "conformance/matrix.mjs"), daemon, archive, evidence],
      { encoding: "utf8", timeout: 10000 });
    assert.equal(result.status, expected);
    assert.ok(![secret, dir].some(value => (result.stdout + result.stderr).includes(value)));
    return result.stdout;
  }
  const summary = JSON.parse(await matrix([partial], 0));
  assert.equal(summary.runs[0].profiles.core, "passed");
  assert.equal(summary.runs[0].profiles.modules, "untested");
  assert.equal(summary.nativeDevices, "untested");
  assert.equal(JSON.parse(await matrix([broken], 1)).runs[0].profiles.modules, "failed");
  for (const records of [
    [partial, partial], [partial, absent], [{ ...partial, daemon: "0".repeat(64) }],
    [{ ...partial, scenarios: partial.scenarios.slice(0, -1) }],
    [{ ...partial, client: "android" }], [{ ...partial, unassessed: [] }],
    [{ ...partial, screenshot: secret }], [{ ...partial, fixture: { prompt: secret } }],
    [{ ...partial, scenarios: [{ ...partial.scenarios[0], ticket: secret }, ...partial.scenarios.slice(1)] }],
    [`{"node":"${secret}",${JSON.stringify(partial).slice(1)}`], [partial, `log: ${secret}`],
  ]) assert.equal(await matrix(records, 1), "");
  specData.product.profiles.push("connect-shared-origin");
  specData.product.clients.push("connect");
  await writeFile(spec, JSON.stringify(specData));
  const unavailable = await run(1, "connect-shared-origin");
  assert.ok(unavailable.scenarios.some(s => s.reason === "requires-connect-site-in-browser"));
  assert.deepEqual(unavailable.unassessed, ["modules"]);
  assert.equal(Object.hasOwn(unavailable, "connect_report"), false);
  await writeFile(spec, secret);
  const invalid = await run(1);
  assert.deepEqual(invalid.scenarios, [{ id: "package.verify", status: "failed" }]);
});
