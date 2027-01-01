import assert from "node:assert/strict";
import { test } from "node:test";
import { checkSource, checkTree } from "./boundaries.mjs";

const adapter = { operations: ["settings", "notify"], flags: ["sharedOrigin"] };
const dashboard = source => checkTree(new Map([
  ["index.html", '<script type="module" src="/assets/start.js"></script>'],
  ["start.js", source], ["view.js", "export const title = 'Desk';"],
]), "product", adapter);

test("release lint confines imports, including lazy chunks, to the shipped tree", () => {
  dashboard(`import { title } from "./view.js"; await import("./view.js?build=1");`);
  for (const source of [
    'import "../web/js/frames.js";', 'export { f } from "./missing.js";', 'import("orqella-shell");',
    'import("https://example.com/view.js");', 'import("./../outside.js");', 'import(path);', 'import"../stock.js";',
  ]) assert.throws(() => dashboard(source), /dependency|import/);
});

test("release lint distinguishes product UI from shared runtime and native bridge dependencies", () => {
  dashboard("document.querySelector('article'); window.OrqellaClient?.settings?.();");
  checkSource("app.js", "window.__orqellaSessionReady = true;", "official", adapter);
  checkSource("approvals.js", "global.OrqellaApprovals.mount({});", "official", adapter);
  checkSource("remembered.js", "global.OrqellaRemembered.mount({});", "official", adapter);
  assert.throws(() => checkSource("app.js", "window.OrqellaSecret()", "official", adapter), /hidden global/);
  checkSource("broker.js", "window.__ORQELLA_MODULE_NESTED=true;", "runtime", adapter);
  for (const source of [
    'window.OrqellaStore.read()', 'window["__orqellaSessionReady"]', 'window.OrqellaClient?.readToken()',
    'const device = window.OrqellaClient; device["unknown"]()', 'hub.adapter[computed]()',
    'const { privateMethod: invoke } = hub.adapter;',
    'window.__TAURI__.core.invoke("connect")', 'window.webkit.messageHandlers.bridge.postMessage({})',
    'fetch("/__orqella/native/notify")', 'document.getElementById("appFrame")',
    'for (const [key, label] of [["private", "Test"]]) adapter[key]()',
  ]) assert.throws(() => dashboard(source), /dependency|hidden global|adapter|bridge/);
  for (const role of ["runtime", "bridge"]) {
    assert.throws(() => checkSource("bridge.js", `document.querySelector("#custom")`, role, adapter), /selector|registered/);
  }
});
