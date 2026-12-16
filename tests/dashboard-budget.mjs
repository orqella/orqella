// Run serially against the same optimized pair used by the cutover rehearsal.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const [previous, candidate] = process.argv.slice(2);
assert.ok(previous && candidate && previous !== candidate, "Supply baseline and candidate binaries");
const runner = fileURLToPath(new URL("../shell-kit/conformance/measure.mjs", import.meta.url));
const limits = { elapsed: 100, requests: 10, transfer: 192 * 1024, heap: 16 * 1024 * 1024 };

function measure(binary, chooser, peer) {
  const env = { ...process.env, ORQELLA_TEST_DAEMON: binary };
  for (const key of Object.keys(env)) if (key.startsWith("MEASURE_")) delete env[key];
  if (binary === candidate) env.MEASURE_RECOVERY = "1";
  if (chooser) env.MEASURE_CHOOSER = "1";
  if (peer) Object.assign(env, { MEASURE_PEER: "1", MEASURE_LATENCY_MS: "40" });
  const report = execFileSync(process.execPath, [runner], { env, encoding: "utf8", timeout: 120000 });
  process.stdout.write(report);
  const version = JSON.parse(report.split("\n")[0]);
  assert.equal(version.chooser, chooser);
  assert.equal(version.target, peer ? "peer" : "local");
  assert.equal(version.simulatedClientLatencyMs, peer ? 40 : 0);
  if (binary === candidate) {
    const recovery = report.match(/^recovery \{ median: \d+, worst: (\d+) \}$/m);
    assert.ok(recovery, "Missing recovery timing");
    if (!peer) assert.ok(Number(recovery[1]) <= 2000, "Local recovery exceeded two seconds");
  }
  const medians = new Map();
  for (const [, mode, field, value] of report.matchAll(/^(cold|warm) (\w+) \{ median: (\d+), worst: \d+ \}$/gm)) {
    medians.set(`${mode} ${field}`, Number(value));
  }
  return { version, medians };
}

for (const peer of [false, true]) {
  const baseline = measure(previous, false, peer);
  for (const chooser of [false, true]) {
    const current = measure(candidate, chooser, peer);
    assert.equal(current.version.chromium, baseline.version.chromium);
    assert.notEqual(current.version.build, baseline.version.build);
    for (const mode of ["cold", "warm"]) {
      for (const [field, limit] of Object.entries(limits)) {
        const key = `${mode} ${field}`;
        const delta = current.medians.get(key) - baseline.medians.get(key);
        assert.ok(Number.isFinite(delta), `Missing ${key} measurement`);
        // Peer timing includes injected latency and has its own report.
        if (!peer) assert.ok(delta <= limit, `${chooser ? "Chooser" : "Direct"} ${key}: +${delta} exceeds +${limit}`);
      }
    }
  }
}
