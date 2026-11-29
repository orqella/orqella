import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const source = readFileSync(new URL("../js/store.js", import.meta.url), "utf8");

function load() {
  const values = new Map();
  const localStorage = {
    getItem: (key) => (values.has(key) ? values.get(key) : null),
    setItem: (key, value) => values.set(key, String(value)),
    removeItem: (key) => values.delete(key),
  };
  const window = { localStorage };
  vm.runInNewContext(source, { window, console });
  return { Store: window.OrqellaStore, values };
}

const entries = (Store) => JSON.parse(JSON.stringify(Store.pendingLayoutEntries()));

test("a pending layout is durable until it is acknowledged", () => {
  const { Store, values } = load();
  Store.markPendingLayout("overview", "desktop");
  Store.markPendingLayout("overview", "mobile");
  Store.markPendingLayout("studio", "desktop");
  assert.deepEqual(entries(Store).sort((a, b) =>
    `${a.id}:${a.profile}`.localeCompare(`${b.id}:${b.profile}`)), [
    { id: "overview", profile: "desktop" },
    { id: "overview", profile: "mobile" },
    { id: "studio", profile: "desktop" },
  ]);

  Store.clearPendingLayout("overview", "desktop");
  assert.deepEqual(entries(Store), [
    { id: "overview", profile: "mobile" },
    { id: "studio", profile: "desktop" },
  ]);
  Store.clearPendingLayout("overview", "mobile");
  Store.clearPendingLayout("studio", "desktop");
  assert.deepEqual(entries(Store), []);
  assert.equal(values.get("orqella.layout.pending.v1"), "{}");
});

test("invalid pending entries are ignored", () => {
  const { Store, values } = load();
  values.set("orqella.layout.pending.v1", JSON.stringify({
    "broken": 1,
    "overview\u0000bogus": 2,
    "overview\u0000desktop": 3,
  }));
  assert.deepEqual(entries(Store), [
    { id: "overview", profile: "desktop" },
  ]);
  values.set("orqella.layout.pending.v1", "not json");
  assert.deepEqual(entries(Store), []);
});

test("marking the same layout twice keeps one current entry", () => {
  const { Store } = load();
  Store.markPendingLayout("overview", "desktop");
  Store.markPendingLayout("overview", "desktop");
  assert.equal(entries(Store).length, 1);
});
