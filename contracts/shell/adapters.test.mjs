import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { test } from "node:test";
import { verifyBridge } from "./adapters.mjs";

test("release gate rejects unofficial hooks and mutable or incomplete adapters", async () => {
  const source = await readFile(new URL("../../client/crates/orqella-desktop-gateway/src/adapter.js", import.meta.url), "utf8");
  verifyBridge(source, "desktop");
  verifyBridge(source.replace("__PRIVATE_BROWSER__", "yes"), "browser");
  for (const [change, error] of [
    [source + '\nObject.defineProperty(window, "token", {value: 1});', /hidden window property/],
    [source.replace("{ value: adapter }", "{ value: adapter, writable: true }"), /replaceable/],
    [source.replace("{ value: adapter }", "{ value: Object.freeze({...adapter, internal() {}}) }"), /adapter drift/],
    [source.replace("{ value: adapter }", "{ value: Object.freeze({...adapter, notify: true}) }"), /notify/],
    [source + '\ndocument.querySelector("iframe")', /registered frames/],
  ]) assert.throws(() => verifyBridge(change, "desktop"), error);
});
