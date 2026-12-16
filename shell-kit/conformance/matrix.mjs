// Export only checked, compact run.mjs records for one packaged candidate.
// Never copy diagnostic text, arbitrary JSON fields or filenames into evidence.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { createReadStream } from "node:fs";
import { mkdtemp, readFile, rm, stat } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const connect = "connect-shared-origin";
const tests = {
  core: ["locked", "start", "recovery", "traffic"],
  modules: ["surface"], overview: ["surface"], remote: ["surface"], settings: ["surface"],
  apps: ["start", "handoff", "return", "traffic"],
  workspace: ["start", "create", "sync", "traffic"],
  build: ["start", "review", "apply", "traffic"],
  administration: ["start", "settings", "permissions", "disable", "traffic"],
  fleet: ["start", "review", "traffic"],
  [connect]: ["startup", "tab-binding", "recovery", "reconnect"],
};

async function digest(path) {
  const hash = createHash("sha256");
  for await (const chunk of createReadStream(path)) hash.update(chunk);
  return hash.digest("hex");
}

function summarize(report, inputs, manifest, profiles) {
  const { client, simulated, requested, scenarios } = report;
  assert.ok(["browser", "desktop", "android", "ios"].includes(client));
  assert.equal(simulated, client !== "browser");
  assert.ok(["linux", "darwin", "win32"].includes(report.platform));
  assert.ok(["arm64", "x64"].includes(report.arch));
  assert.match(report.node, /^v\d+\.\d+\.\d+$/);
  const supported = manifest.product.clients.includes(client);
  if (supported) assert.match(report.chromium, /^\d+\.\d+\.\d+\.\d+$/);
  const claimed = profiles.filter(id => manifest.product.profiles.includes(id));
  assert.ok(Array.isArray(requested) && requested[0] === "core" &&
    requested.every(id => profiles.includes(id)) && new Set(requested).size === requested.length);
  const rows = Object.fromEntries(profiles.map(id => [id, "untested"]));
  const expected = ["package.verify"];
  if (!supported) expected.push("core.client");
  else {
    for (const id of requested) {
      if (!claimed.includes(id) || (id === connect && scenarios.some(s => s.id === id))) expected.push(id);
      else for (const step of tests[id]) if (`${id}.${step}` !== "core.traffic") expected.push(`${id}.${step}`);
    }
    expected.push("core.traffic");
  }
  let failed = false, unsupported = false, stopped = false;
  const checked = [];
  for (const { id, status } of scenarios) {
    if (id === "runner.cleanup" || id === "runner.setup") {
      assert.equal(status, "failed");
      failed = stopped = true;
      checked.push({ id, status });
      continue;
    }
    assert.ok(!stopped && typeof id === "string" && id === expected[checked.length]);
    const profile = id.split(".")[0];
    if (id === "core.client" || (!claimed.includes(id) && profiles.includes(id))) {
      unsupported = true;
      checked.push({ id, status: "unsupported", reason: "not-declared" });
      rows[profile] = "unsupported";
    } else if (id === connect) {
      failed = true;
      checked.push({ id, status: "failed", reason: "requires-connect-site-in-browser" });
      rows[profile] = "failed";
    } else {
      assert.ok(status === "passed" || status === "failed");
      checked.push({ id, status });
      if (status === "failed") {
        failed = stopped = true;
        rows[profile === "package" ? "core" : profile] = "failed";
      } else if (id === `${profile}.${tests[profile]?.at(-1)}`) rows[profile] = "passed";
    }
  }
  assert.equal(checked[0].id, "package.verify");
  if (!failed) assert.equal(checked.length, expected.length);
  const status = failed ? "failed" : unsupported ? "unsupported" : "passed";
  const unassessed = claimed.filter(name => !checked.some(s => s.id === name || s.id.startsWith(`${name}.`)));
  const platform = { platform: report.platform, arch: report.arch, node: report.node, client, simulated,
    ...supported && { chromium: report.chromium } };
  const proof = { suite: 1, product_id: manifest.product.id, version: manifest.version,
    tree_sha256: inputs.tree, status: "passed", checks: tests[connect] };
  if (rows[connect] === "passed") {
    assert.equal(client, "browser");
    if (manifest.connect_report) assert.deepEqual(proof, manifest.connect_report);
  }
  assert.deepEqual(report, { ...inputs, ...platform, requested, claimed, unassessed, status, scenarios: checked,
    ...status === "passed" && rows[connect] === "passed" && { connect_report: proof } });
  return { ...platform, status, profiles: rows, scenarios: checked };
}

async function matrix(binary, archive, source) {
  assert.ok((await stat(source)).size <= 256 * 1024);
  const records = (await readFile(source, "utf8")).trimEnd().split("\n");
  assert.ok(records.length <= 4);
  const home = await mkdtemp(join(tmpdir(), "matrix-"));
  try {
    const manifest = JSON.parse(execFileSync(resolve(binary), ["shell", "verify", resolve(archive)], {
      env: { ORQELLA_HOME: home, SystemRoot: process.env.SystemRoot }, stdio: ["ignore", "pipe", "pipe"],
      maxBuffer: 16 * 1024 * 1024, timeout: 30000,
    }));
    const contract = new URL("../contracts/protocols.json", import.meta.url);
    const profiles = Object.keys(JSON.parse(await readFile(contract)).profiles);
    assert.deepEqual(profiles.slice().sort(), Object.keys(tests).sort());
    const inputs = { schema: 1, transport: "loopback", daemon: await digest(binary), archive: await digest(archive),
      tree: manifest.tree_sha256, protocols: await digest(contract),
      kit: JSON.parse(await readFile(new URL("../package.json", import.meta.url))).version };
    const runs = records.map(line => {
      const report = JSON.parse(line);
      assert.equal(JSON.stringify(report), line); // Reject duplicate keys and non-runner text.
      return summarize(report, inputs, manifest, profiles);
    });
    assert.equal(new Set(runs.map(r => r.client)).size, runs.length);
    return { ...inputs, runs, nativeDevices: "untested", liveConnect: "untested",
      connectEvidenceInArchive: !!manifest.connect_report };
  } finally {
    await rm(home, { recursive: true, force: true });
  }
}

try {
  assert.equal(process.argv.length, 5);
  const result = await matrix(...process.argv.slice(2));
  console.log(JSON.stringify(result));
  if (result.runs.some(run => run.status !== "passed")) process.exitCode = 1;
} catch {
  console.error("Invalid evidence. Use the exact daemon, archive and compact runner JSON lines only.");
  process.exitCode = 1;
}
