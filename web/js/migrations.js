(function (global) {
  "use strict";

  const DASHBOARDS_KEY = "orqella.dashboards.v1";
  const MIGRATIONS_KEY = "orqella.migrations.v1";
  const LEGACY_OVERVIEW_ID = "overview";

  // The shell's home view is now the built-in Ecosystem page. Older clients
  // stored the protected Overview dashboard in local storage; remove it and
  // the pre-dashboard keys so it cannot be merged back into the dashboard list.
  // Returns true when it updated storage, false when the migration already ran
  // or storage is unavailable.
  function migrateDashboardStorage(storage) {
    try {
      const raw = storage.getItem(MIGRATIONS_KEY);
      const applied = raw ? JSON.parse(raw) || {} : {};
      if (applied.ecosystemHome) return false;
      let changed = false;
      let stored = null;
      try {
        stored = JSON.parse(storage.getItem(DASHBOARDS_KEY) || "null");
      } catch {}
      if (stored && Array.isArray(stored.dashboards)) {
        const dashboards = stored.dashboards.filter(
          (dashboard) => !dashboard || dashboard.id !== LEGACY_OVERVIEW_ID,
        );
        if (dashboards.length !== stored.dashboards.length) {
          storage.setItem(
            DASHBOARDS_KEY,
            JSON.stringify({ ...stored, dashboards }),
          );
          changed = true;
        }
      }
      for (const key of ["orqella.overview.visible", "orqella.overview.layout"]) {
        if (storage.getItem(key) !== null) {
          storage.removeItem(key);
          changed = true;
        }
      }
      applied.dashboardStorage = true;
      applied.ecosystemHome = true;
      storage.setItem(MIGRATIONS_KEY, JSON.stringify(applied));
      return true;
    } catch {
      return false;
    }
  }

  global.OrqellaMigrations = { migrateDashboardStorage };
})(typeof window !== "undefined" ? window : globalThis);
