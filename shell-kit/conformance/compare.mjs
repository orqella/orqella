// Compare data only. Never import or execute a previous release.
import { createHash } from "node:crypto";
import { readFile, readdir } from "node:fs/promises";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const json = async path => JSON.parse(await readFile(path, "utf8"));
async function surface(dir) {
  const records = new Map();
  const contracts = join(dir, "contracts");
  const files = (await readdir(contracts)).sort();
  for (const name of files) {
    if (!name.endsWith(".json")) continue;
    const value = await json(join(contracts, name));
    if (name === "operations.json") {
      for (const { handler, ...op } of value) records.set(`operation:${op.id}`, op);
    } else if (name === "openapi.json") {
      for (const [path, verbs] of Object.entries(value.paths)) {
        for (const [method, op] of Object.entries(verbs)) records.set(`http:${op.operationId}`, { method, path, op });
      }
      const { schemas, ...rest } = value.components;
      for (const [key, schema] of Object.entries(schemas)) records.set(`schema:${key}`, schema);
      records.set("security", rest);
      records.set("api", value.info.version);
    } else if (name === "host-methods.json") {
      const { methods, ...rest } = value;
      for (const [key, method] of Object.entries(methods)) records.set(`host:${key}`, method);
      records.set("hooks", rest);
    } else records.set(name, value);
  }
  for (const file of ["operations.json", "openapi.json", "host-methods.json", "protocols.json", "bundle.schema.json"]) {
    if (!files.includes(file)) throw new Error(`Missing contract: ${file}`);
  }
  for (const base of ["", "contracts"]) {
    for (const file of await readdir(join(dir, base))) {
      if (file.endsWith(".d.ts")) records.set(join(base, file), await readFile(join(dir, base, file), "utf8"));
    }
  }
  return records;
}

export async function compare(previous, candidate) {
  const [before, after, base, next] = await Promise.all([
    surface(previous), surface(candidate), json(join(previous, "package.json")), json(join(candidate, "package.json")),
  ]);
  if (![base, next].every(pkg => pkg.name === "orqella-shell-kit" && /^\d+\.\d+\.\d+$/.test(pkg.version))) {
    throw new Error("Expected two stable Shell Kit extractions");
  }
  const hash = createHash("sha256").update(`${base.version} -> ${next.version}\n`);
  const changes = [];
  for (const key of [...new Set([...before.keys(), ...after.keys()])].sort()) {
    const left = before.get(key), right = after.get(key);
    if (JSON.stringify(left) === JSON.stringify(right)) continue;
    changes.push(`${!before.has(key) ? "+" : !after.has(key) ? "-" : "~"} ${key}`);
    hash.update(JSON.stringify([key, left, right]) + "\n");
  }
  const order = next.version.localeCompare(base.version, "en", { numeric: true });
  if (order < 0) throw new Error("Candidate predates the latest stable Shell Kit");
  if (!changes.length) return { changes, reviewed: true };
  const digest = hash.digest("hex");
  const note = `shell/migrations/${base.version}-to-${next.version}.md`;
  const text = await readFile(join(candidate, note), "utf8").catch(error => {
    if (error.code !== "ENOENT") throw error;
    return "";
  });
  const reviewed = order > 0 &&
    text.split(/\r?\n/).includes(`Reviewed contract: ${digest}`) &&
    ["Compatibility", "Migration", "Verification"].every(section =>
      new RegExp(`^## ${section}\\s*\\n\\s*[^#\\s]`, "m").test(text));
  return { changes, digest, note, reviewed };
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  if (process.argv.length !== 4) throw new Error("Usage: node compare.mjs PREVIOUS_KIT CANDIDATE_KIT");
  const result = await compare(process.argv[2], process.argv[3]);
  console.log(`${result.changes.length} contract changes`, ...result.changes.map(change => `\n${change}`));
  if (!result.reviewed) {
    console.error(`Bump the kit version and review ${result.note}\nReviewed contract: ${result.digest}`);
    process.exitCode = 1;
  }
}
