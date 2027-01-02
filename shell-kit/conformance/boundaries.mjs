// Release lint for unbundled ES modules. Read candidate text, never execute
// it in Node. This supplements the browser scenarios; it is not a sandbox.
import assert from "node:assert/strict";
import { readFile, readdir } from "node:fs/promises";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const kit = fileURLToPath(new URL("../", import.meta.url));
const runtime = ["kit", "surfaces", "origins", "broker", "recording", "apps", "workspace", "admin", "destinations", "checkpoints", "recovery-store"].map(n => `${n}.js`);
const officialGlobals = /^(?:Orqella(?:Api|Store|Session|Settings|Build|Dashboard|Fleet|Frames|Persistence|Home|Workspace|Ecosystem|Search|History|Recipes|Onboarding|Approvals|Remembered)|__orqellaSession(?:Ready|Error))$/;
const stock = /\b(?:moduleFrame|appFrame|overviewGrid|settingsPanel|pageTabs|data-overview-frame|data-module-frame)\b|\/assets\/(?:js\/(?:store|session|frames|persistence|home|dashboard|ecosystem)\.js|ecosystem\.css)/;
const privateBridge = /(?:\/__orqella\/native\/|X-Orqella-Native|__TAURI\w*|__orqella(?:MobileReply|ConnectFrame)|orqellaNativeChannel|webkit\s*\.\s*messageHandlers|Orqella(?:Native|Desktop|Mobile|Android|IOS)\b)/i;
const lookup = /\b(?:querySelector(?:All)?|getElementById|getElementsBy(?:Name|ClassName|TagName))\s*\(/;

export function checkSource(name, source, role, adapter) {
  if (role !== "official") {
    assert.doesNotMatch(source, stock, `${name}: official UI dependency`);
    for (const [key] of source.matchAll(/\b(?:Orqella|__orqella)\w+/g)) {
      assert.ok(!officialGlobals.test(key), `${name}: official UI dependency ${key}`);
    }
  }
  if (role === "bridge") {
    assert.doesNotMatch(source, lookup, `${name}: adapter must use registered frames`);
    return;
  }
  if (role === "runtime") {
    // The broker parses a module document. It must not search the dashboard.
    assert.doesNotMatch(source.replace(/\bdoc\.querySelectorAll\(/g, ""), lookup, `${name}: dashboard selector`);
  }
  assert.doesNotMatch(source, privateBridge, `${name}: private client bridge`);
  const globals = source.matchAll(/\b(?:window|globalThis|global|host|parent|top)\s*(?:\??\.\s*|\[\s*["'])(_*orqella\w*)/gi);
  for (const [, key] of globals) {
    if (["OrqellaShell", "OrqellaClient"].includes(key)) continue;
    if (role === "official" && officialGlobals.test(key)) continue;
    if (name.endsWith("broker.js") && /^__ORQELLA_MODULE_(NESTED|ID|URL|HOST|PROTOCOL)$/.test(key)) continue;
    assert.fail(`${name}: hidden global ${key}`);
  }
  const members = new Set(["version", "client", ...adapter.operations, ...adapter.flags]);
  const receivers = new Set(["OrqellaClient", "adapter"]);
  for (const [, alias] of source.matchAll(/\b(?:const|let|var)\s+(\w+)\s*=\s*(?:\w+\.)*(?:(?:OrqellaClient|adapter)\s*(?:[;,]|\?\?|\|\|)|discoverAdapter\()/g)) {
    receivers.add(alias);
  }
  for (const [, keys] of source.matchAll(/\b(?:const|let|var)\s*\{([^{}]+)\}\s*=\s*(?:\w+\.)*(?:OrqellaClient|adapter|discoverAdapter\(\))(?=\s*[,;])/g)) {
    for (const field of keys.split(",")) {
      const key = field.split(/[:=]/)[0].trim();
      if (key) assert.ok(members.has(key), `${name}: unknown adapter member ${key}`);
    }
  }
  const access = new RegExp(String.raw`\b(?:${[...receivers].join("|")})\s*(?:\??\.\s*(\w+)|(?:\?\.)?\s*\[\s*([^\]]+)\])`, "g");
  // A loop over an explicit list of [operation, label] pairs is also
  // reviewable. Check the names, never the product's button labels.
  const loops = source.matchAll(/for\s*\(const\s*\[(\w+),\s*\w+\]\s+of\s+(\[\[.*?\]\])\s*\)/g);
  const actions = new Map([...loops].map(([, key, list]) => [key, list]));
  for (const [, member, index] of source.matchAll(access)) {
    if (index === "action" && name.endsWith("kit.js") && source.includes("Object.hasOwn(adapter, action)")) continue;
    if (actions.has(index)) {
      for (const [op] of JSON.parse(actions.get(index))) assert.ok(adapter.operations.includes(op), `${name}: unknown adapter operation ${op}`);
      continue;
    }
    const key = member ?? index.trim().match(/^["'`]([\w$]+)["'`]$/)?.[1];
    assert.ok(members.has(key), `${name}: unknown adapter member ${key ?? index}`);
  }
}

async function files(dir, prefix = "") {
  const result = new Map();
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name);
    const key = prefix + entry.name;
    assert.ok(!entry.isSymbolicLink(), `Symlink in static files: ${key}`);
    if (entry.isDirectory()) {
      for (const [name, text] of await files(path, key + "/")) result.set(name, text);
    } else if (/\.(?:m?js|html|css)$/i.test(key)) result.set(key, await readFile(path, "utf8"));
  }
  return result;
}

export function checkTree(tree, role, adapter) {
  if (role !== "runtime") assert.ok(tree.has("index.html"), "Missing dashboard entry");
  for (const [name, source] of tree) {
    checkSource(name, source, role, adapter);
    const requireFile = specifier => {
      const bare = specifier.split(/[?#]/)[0];
      assert.match(bare, /^(?:\.{1,2}\/|\/assets\/)[\w./-]+$/, `${name}: nonlocal dependency ${bare}`);
      const url = new URL(bare, `https://dashboard.invalid/assets/${name}`);
      assert.ok(url.pathname.startsWith("/assets/") && tree.has(url.pathname.slice(8)),
        `${name}: dependency outside static inventory: ${bare}`);
    };
    if (name.endsWith(".html")) {
      for (const [, path] of source.matchAll(/<script\b[^>]*\bsrc\s*=\s*["']([^"']+)["']/gi)) requireFile(path);
      for (const [tag] of source.matchAll(/<link\b[^>]*>/gi)) {
        if (!/\brel\s*=\s*["'](?:stylesheet|modulepreload)["']/i.test(tag)) continue;
        const path = tag.match(/\bhref\s*=\s*["']([^"']+)["']/i)?.[1];
        assert.ok(path, `${name}: missing link target`);
        if (!/^\/assets\/(?:theme|module)\.css(?:[?#]|$)/.test(path)) requireFile(path);
      }
    } else if (name.endsWith(".css")) {
      for (const [, path] of source.matchAll(/@import\s+(?:url\(\s*)?["']([^"']+)["']/gi)) requireFile(path);
    } else {
      assert.doesNotMatch(source, /\bimport\s*\(\s*(?![\s"'])/, `${name}: computed import needs review`);
      // Match declarations at a statement boundary, not an HTML class or
      // an API path ending in "import" inside a string.
      const imports = /(?:\bimport\s*\(\s*|(?:^|;)\s*(?:import|export)\b(?:[\w$*,{}\s]*\bfrom)?\s*)["']([^"'\r\n]+)["']/gm;
      for (const [, path] of source.matchAll(imports)) requireFile(path);
    }
  }
}

async function checkKit(adapter) {
  const modules = new Map();
  for (const name of runtime) {
    modules.set(name, await readFile(join(kit, name), "utf8"));
    // Load only the kit's own modules. Product trees are text only.
    const types = await readFile(join(kit, name.replace(/\.js$/, ".d.ts")), "utf8");
    const declared = [...types.matchAll(/^export (?:function|class|const) (\w+)|^export \{ ([^}]+) \}/gm)]
      .flatMap(([, key, list]) => key ?? list.split(", "));
    assert.deepEqual(Object.keys(await import(`../${name}`)).sort(), declared.sort(), `${name}: runtime/declaration drift`);
  }
  checkTree(modules, "runtime", adapter);
  const atlas = await files(join(kit, "examples/atlas/site"));
  for (const [name, text] of modules) atlas.set(`runtime/${name}`, text);
  checkTree(atlas, "product", adapter);
  checkTree(await files(join(kit, "starter")), "product", adapter);
  checkTree(await files(join(kit, "conformance/probe")), "product", adapter);
  checkSource("reader.js", await readFile(join(kit, "conformance/reader.js"), "utf8"), "product", adapter);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [, , role, dir] = process.argv;
  const { adapter } = JSON.parse(await readFile(join(kit, "contracts/protocols.json")));
  if (role === "kit" && !dir) await checkKit(adapter);
  else if (["product", "official"].includes(role) && dir) checkTree(await files(dir), role, adapter);
  else throw Error("Usage: node boundaries.mjs kit | product WEB_DIRECTORY | official WEB_DIRECTORY");
  console.log(`Checked ${role} dependencies against adapter ${adapter.version}.`);
}
