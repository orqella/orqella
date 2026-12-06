// Loads the patched WASM bridge in Node and verifies the Orqella-only API is
// present. This is a build smoke test, not a networking test.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { webcrypto } from "node:crypto";
import vm from "node:vm";
import { fileURLToPath } from "node:url";
import { join } from "node:path";

const root = fileURLToPath(new URL("..", import.meta.url));
const wasmPath = join(root, "vendor", "main.wasm");

globalThis.crypto ??= webcrypto;
globalThis.performance ??= { now: () => Date.now() };
globalThis.process ??= {
  getuid: () => -1,
  getgid: () => -1,
  geteuid: () => -1,
  getegid: () => -1,
  getgroups: () => [],
  pid: -1,
  ppid: -1,
  umask: () => 0,
  cwd: () => "/",
  chdir: () => {},
  argv: ["js"],
  env: {},
};
globalThis.path ??= { resolve: (...parts) => parts.join("/") };

const goRoot = execFileSync("go", ["env", "GOROOT"], { encoding: "utf8" }).trim();
const wasmExec = readFileSync(join(goRoot, "lib/wasm/wasm_exec.js"), "utf8");
vm.runInThisContext(wasmExec);
const go = new Go();
const wasm = await WebAssembly.instantiate(readFileSync(wasmPath), go.importObject);
void go.run(wasm.instance);
await new Promise((resolve) => setTimeout(resolve, 1000));

assert.equal(typeof globalThis.newIPN, "function", "newIPN was not registered");
const ipn = globalThis.newIPN({
  hostname: "orqella-wasm-smoke",
  controlURL: "http://127.0.0.1:1",
});
assert.equal(typeof ipn.dialTLS, "function", "patched dialTLS API is missing");
assert.equal(typeof ipn.dialTCP, "function", "patched dialTCP API is missing");
assert.equal(typeof ipn.fetch, "function", "upstream fetch API is missing");
console.log("patched WASM bridge exposes dialTLS, dialTCP, and fetch");
process.exit(0);
