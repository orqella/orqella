import assert from "node:assert/strict";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { compare } from "./compare.mjs";

test("release review covers exact permissions, routes, schemas and declarations", async t => {
  const root = await mkdtemp(join(tmpdir(), "kit-review-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  const old = join(root, "old"), next = join(root, "next");
  const put = (dir, file, value) => writeFile(join(dir, "contracts", file + ".json"), JSON.stringify(value));
  for (const dir of [old, next]) {
    await mkdir(join(dir, "contracts"), { recursive: true });
    await writeFile(join(dir, "package.json"), JSON.stringify({ name: "orqella-shell-kit", version: dir === old ? "0.1.9" : "0.1.10" }));
    await put(dir, "operations", [{ id: "example", method: "GET", handler: dir === old ? "before" : "after" }]);
    await put(dir, "bundle.schema", {});
    await put(dir, "protocols", {});
    await put(dir, "openapi", { paths: {}, info: { version: "1.1" }, components: { schemas: {} } });
    await put(dir, "host-methods", { methods: { call: { grants: ["storage"] } } });
  }
  assert.deepEqual((await compare(old, next)).changes, []);
  await put(next, "host-methods", { methods: { call: { grants: [] } } });
  await put(next, "operations", []);
  await put(next, "bundle.schema", { required: ["additional"] });
  const diff = await compare(old, next);
  assert.equal(diff.reviewed, false);
  assert.deepEqual(diff.changes, ["~ bundle.schema.json", "~ host:call", "- operation:example"]);
  await mkdir(join(next, "shell/migrations"), { recursive: true });
  await writeFile(join(next, diff.note),
    `## Compatibility\nBreaking\n## Migration\nUse replacement\n## Verification\nChecked both\nReviewed contract: ${diff.digest}`);
  assert.equal((await compare(old, next)).reviewed, true);
  await writeFile(join(next, "kit.d.ts"), "export type Action = string;");
  assert.equal((await compare(old, next)).reviewed, false);
});
