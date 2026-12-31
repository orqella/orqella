import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { cp, mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, relative, sep } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../", import.meta.url));
const sourceDirs = ["shell-kit", "docs", "examples", "contracts", "src", "client", "web-client"];
const junkDirs = new Set(["__pycache__", "node_modules", ".git", "target", "dist", "vendor", ".build"]);
const junkFile = name => name === ".DS_Store"
  || /\.(?:pyc|pyo|log|orqella-module\.zip)$/.test(name);

function sha256(data) {
  return createHash("sha256").update(data).digest("hex");
}

async function copyCleanSource(destination) {
  await mkdir(destination, { recursive: true });
  for (const file of ["LICENSE", "NOTICE"]) {
    await cp(join(root, file), join(destination, file));
  }
  for (const dir of sourceDirs) {
    await cp(join(root, dir), join(destination, dir), {
      recursive: true,
      filter(source) {
        const rel = relative(root, source);
        if (!rel) return true;
        const parts = rel.split(sep);
        return !parts.some(part => junkDirs.has(part)) && !junkFile(parts.at(-1));
      },
    });
  }
}

async function injectGeneratedJunk(source) {
  const artifacts = [
    "shell-kit/conformance/__pycache__/check-http.cpython-312.pyc",
    "shell-kit/conformance/probe/__pycache__/nested.cpython-312.pyc",
    "shell-kit/conformance/orphan.pyc",
    "shell-kit/conformance/leftover.pyo",
    "shell-kit/conformance/.DS_Store",
    "shell-kit/conformance/debug.log",
    "shell-kit/conformance/module.orqella-module.zip",
    "shell-kit/conformance/node_modules/generated/index.js",
    "shell-kit/starter/__pycache__/starter.cpython-312.pyc",
    "shell-kit/starter/leftover.pyc",
    "docs/shell/__pycache__/guide.cpython-312.pyc",
    "examples/atlas/__pycache__/atlas.cpython-312.pyc",
    "examples/atlas/site/.DS_Store",
  ];
  for (const artifact of artifacts) {
    const path = join(source, artifact);
    await mkdir(dirname(path), { recursive: true });
    await writeFile(path, `disposable generated artifact: ${artifact}\n`);
  }
  return artifacts;
}

async function filesUnder(directory, base = directory) {
  const result = [];
  for (const entry of await readdir(directory, { withFileTypes: true })) {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) result.push(...await filesUnder(path, base));
    else if (entry.isFile()) result.push(relative(base, path).split(sep).join("/"));
  }
  return result.sort();
}

function buildArchive(source, output) {
  execFileSync("sh", [join(source, "shell-kit/archive.sh"), output], {
    cwd: source,
    env: { ...process.env, TZ: "UTC" },
    stdio: ["ignore", "pipe", "pipe"],
  });
}

test("Shell Kit archive bytes exclude injected caches and keep all required assets", { timeout: 120000 }, async t => {
  const workspace = await mkdtemp(join(tmpdir(), "orqella-kit-archive-"));
  t.after(() => rm(workspace, { recursive: true, force: true }));
  const clean = join(workspace, "clean");
  const dirty = join(workspace, "dirty");
  await copyCleanSource(clean);
  await cp(clean, dirty, { recursive: true });
  const injected = await injectGeneratedJunk(dirty);

  const version = JSON.parse(await readFile(join(clean, "shell-kit/package.json"), "utf8")).version;
  const archiveName = `orqella-shell-kit-${version}.tar.gz`;
  const cleanOut = join(workspace, "clean-out");
  const dirtyOut = join(workspace, "dirty-out");
  buildArchive(clean, cleanOut);
  buildArchive(dirty, dirtyOut);

  const cleanBytes = await readFile(join(cleanOut, archiveName));
  const dirtyBytes = await readFile(join(dirtyOut, archiveName));
  assert.equal(dirtyBytes.equals(cleanBytes), true,
    "Generated caches/build junk must not change archive bytes");
  assert.equal(sha256(dirtyBytes), sha256(cleanBytes));
  assert.equal(await readFile(join(dirtyOut, `${archiveName}.sha256`), "utf8"),
    await readFile(join(cleanOut, `${archiveName}.sha256`), "utf8"));

  const listing = execFileSync("tar", ["-tzf", join(dirtyOut, archiveName)], {
    encoding: "utf8", maxBuffer: 4 * 1024 * 1024,
  }).split("\n").filter(Boolean).map(entry => entry.replace(/^\.\//, ""));
  const entries = new Set(listing);
  for (const artifact of injected) {
    assert.equal(entries.has(artifact), false, `unexpected generated artifact in archive: ${artifact}`);
  }
  for (const entry of listing) {
    assert.doesNotMatch(entry, /(?:^|\/)(?:__pycache__|node_modules)(?:\/|$)/, entry);
    assert.doesNotMatch(entry, /\.(?:pyc|pyo|log|orqella-module\.zip)$|(?:^|\/)\.DS_Store$/, entry);
  }

  const required = [
    "kit.js", "kit.d.ts", "surfaces.js", "surfaces.d.ts", "broker.js", "broker.d.ts",
    "origins.js", "origins.d.ts", "recording.js", "recording.d.ts", "apps.js", "apps.d.ts",
    "workspace.js", "workspace.d.ts", "admin.js", "admin.d.ts",
    "destinations.js", "destinations.d.ts", "checkpoints.js", "checkpoints.d.ts",
    "recovery-store.js", "recovery-store.d.ts", "package.json", "README.md",
    "starter/index.html", "starter/start.js", "starter/kit.js",
    "conformance/run.mjs", "conformance/check-http.mjs", "conformance/check-http.py",
    "conformance/boundaries.mjs", "conformance/products.json", "conformance/reader.js",
    "conformance/consumer.ts", "conformance/probe/index.html", "conformance/probe/probe.js",
    "conformance/probe/entry.js", "conformance/probe/isolated.js",
    "contracts/operations.json", "contracts/protocols.json", "contracts/host-methods.json",
    "contracts/openapi.json", "contracts/bundle.schema.json",
    "HOST_API.md", "MODULE_SPEC.md", "RECOVERY.md", "SHELL.md", "RELEASE.md",
    "shell/WIRE.md", "shell/AUTHOR.md", "shell/migrations/cutover.md",
    "examples/atlas/build.sh", "examples/atlas/check.sh", "examples/atlas/shell.json",
    "examples/atlas/site/index.html", "examples/atlas/site/atlas.js",
  ];
  for (const file of required) assert.equal(entries.has(file), true, `missing required asset: ${file}`);

  const extracted = join(workspace, "extracted");
  await mkdir(extracted);
  execFileSync("tar", ["-xzf", join(dirtyOut, archiveName), "-C", extracted]);
  const conformance = await filesUnder(join(clean, "shell-kit/conformance"));
  assert.ok(conformance.includes("check-http.py"));
  assert.ok(conformance.includes("probe/probe.js"));
  for (const file of conformance) {
    const entry = `conformance/${file}`;
    assert.equal(entries.has(entry), true, `missing conformance asset: ${entry}`);
    assert.deepEqual(await readFile(join(extracted, entry)),
      await readFile(join(clean, "shell-kit/conformance", file)), entry);
  }
});
