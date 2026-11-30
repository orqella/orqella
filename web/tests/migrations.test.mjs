import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const source = readFileSync(new URL("../js/migrations.js", import.meta.url), "utf8");

function migrations() {
  const window = {};
  vm.runInNewContext(source, { window, JSON, console });
  return window.OrqellaMigrations;
}

class MemoryStorage {
  constructor(initial = {}) {
    this.values = new Map(Object.entries(initial));
  }
  getItem(key) {
    return this.values.has(key) ? this.values.get(key) : null;
  }
  setItem(key, value) {
    this.values.set(key, String(value));
  }
  removeItem(key) {
    this.values.delete(key);
  }
}

test("the legacy Overview dashboard and overview keys are removed", () => {
  const storage = new MemoryStorage({
    "orqella.dashboards.v1": JSON.stringify({
      version: 1,
      dashboards: [
        { id: "overview", name: "Overview", visible: { system: true } },
        { id: "studio", name: "Studio", visible: { terminal: true } },
      ],
    }),
    "orqella.overview.visible": JSON.stringify({ system: true }),
    "orqella.overview.layout": JSON.stringify({ columns: 2 }),
  });
  assert.equal(migrations().migrateDashboardStorage(storage), true);
  const dashboards = JSON.parse(storage.getItem("orqella.dashboards.v1"));
  assert.equal(dashboards.dashboards.length, 1);
  assert.equal(dashboards.dashboards[0].id, "studio");
  assert.equal(storage.getItem("orqella.overview.visible"), null);
  assert.equal(storage.getItem("orqella.overview.layout"), null);
  const applied = JSON.parse(storage.getItem("orqella.migrations.v1"));
  assert.equal(applied.ecosystemHome, true);
  assert.equal(applied.dashboardStorage, true);
});

test("the migration marker prevents a second pass", () => {
  const storage = new MemoryStorage({
    "orqella.dashboards.v1": JSON.stringify({
      version: 1,
      dashboards: [{ id: "overview", name: "Overview" }],
    }),
  });
  const migration = migrations();
  assert.equal(migration.migrateDashboardStorage(storage), true);
  const first = storage.getItem("orqella.dashboards.v1");
  assert.equal(migration.migrateDashboardStorage(storage), false);
  assert.equal(storage.getItem("orqella.dashboards.v1"), first);
});

test("a fresh install gets the marker without inventing a dashboard", () => {
  const storage = new MemoryStorage();
  assert.equal(migrations().migrateDashboardStorage(storage), true);
  assert.equal(storage.getItem("orqella.dashboards.v1"), null);
  assert.equal(
    JSON.parse(storage.getItem("orqella.migrations.v1")).ecosystemHome,
    true,
  );
});

test("dashboards without a legacy overview record are left untouched", () => {
  const existing = JSON.stringify({
    version: 1,
    dashboards: [{ id: "studio", name: "Studio" }],
  });
  const storage = new MemoryStorage({ "orqella.dashboards.v1": existing });
  assert.equal(migrations().migrateDashboardStorage(storage), true);
  assert.equal(storage.getItem("orqella.dashboards.v1"), existing);
});
