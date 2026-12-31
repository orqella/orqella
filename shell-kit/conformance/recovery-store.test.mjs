import assert from "node:assert/strict";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

async function fixture(t) {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const context = await browser.newContext();
  await context.route("http://localhost/**", route => {
    const file = new URL(route.request().url()).pathname.slice(1);
    if (file === "recovery-store.js") {
      return route.fulfill({ path: fileURLToPath(new URL("../recovery-store.js", import.meta.url)), contentType: "text/javascript" });
    }
    return route.fulfill({ body: "<!doctype html><title>Recovery store fixture</title>", contentType: "text/html" });
  });
  const page = await context.newPage();
  await page.goto("http://localhost/");
  return { browser, context, page };
}

const ids = {
  installation: "11111111-1111-4111-8111-111111111111",
  device: "44444444-4444-4444-8444-444444444444",
  approvalA: "22222222-2222-4222-8222-222222222221",
  generationA: "33333333-3333-4333-8333-333333333331",
  approvalB: "22222222-2222-4222-8222-222222222222",
  generationB: "33333333-3333-4333-8333-333333333332",
  approvalC: "22222222-2222-4222-8222-222222222223",
  generationC: "33333333-3333-4333-8333-333333333333",
};
const scope = (suffix = "A", overrides = {}) => ({
  version: 1, installation: ids.installation,
  approval: ids[`approval${suffix}`], generation: ids[`generation${suffix}`],
  device: ids.device, destination: { kind: "module", id: "notes" }, ...overrides,
});

test("v2 migration preserves rows and moves epoch tokens to the v3 shape", async t => {
  const { page } = await fixture(t);
  const result = await page.evaluate(async () => {
    const legacy = {
      id: "legacy-row", root: "root", slot: "slot", destination: "module:notes",
      machine: "desk", module: "notes", owner: "owner-one", binding: "binding-one",
      schema: "fixture", version: 1, state: { text: "Old draft", uncertain: true },
      dirty: true, updated: 10, bytes: 120,
    };
    const request = indexedDB.open("orqella-view-recovery-v1", 2);
    request.onupgradeneeded = () => {
      request.result.createObjectStore("views", { keyPath: "id" });
      request.result.createObjectStore("epochs", { keyPath: "id" });
    };
    const db = await new Promise((resolve, reject) => {
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => reject(request.error);
    });
    await new Promise((resolve, reject) => {
      const tx = db.transaction(["views", "epochs"], "readwrite");
      tx.objectStore("views").put(legacy);
      tx.objectStore("epochs").put({ id: JSON.stringify(["owner-one", null]), value: "owner-epoch" });
      tx.objectStore("epochs").put({ id: JSON.stringify(["owner-one", "binding-one"]), value: "binding-epoch" });
      tx.oncomplete = resolve;
      tx.onabort = tx.onerror = () => reject(tx.error);
    });
    db.close();
    const { openRecoveryStore } = await import("/recovery-store.js");
    const store = openRecoveryStore();
    try {
      const before = await store.list();
      const epoch = await store.epoch("owner-one", "binding-one");
      const oldShape = JSON.stringify(["owner-epoch", "binding-epoch"]);
      let oldTokenRejected = false;
      try { await store.put({ ...legacy, state: { text: "Rejected" } }, undefined, oldShape); }
      catch { oldTokenRejected = true; }
      await store.put({ ...legacy, state: { text: "Updated" } }, undefined, epoch);
      const after = await store.list();
      const upgraded = await new Promise((resolve, reject) => {
        const open = indexedDB.open("orqella-view-recovery-v1");
        open.onsuccess = () => {
          const upgraded = { version: open.result.version, stores: [...open.result.objectStoreNames] };
          open.result.close(); resolve(upgraded);
        };
        open.onerror = () => reject(open.error);
      });
      return { before, epoch, oldTokenRejected, after, upgraded };
    } finally { await store.close(); }
  });
  assert.equal(result.before.length, 1);
  assert.deepEqual(result.before[0].state, { text: "Old draft", uncertain: true });
  assert.equal(result.before[0].bytes, 120);
  assert.equal(result.upgraded.version, 3);
  assert.deepEqual(result.upgraded.stores.sort(), ["epochs", "purges", "views"]);
  assert.equal(result.oldTokenRejected, true);
  assert.equal(result.after[0].state.text, "Updated");
  assert.equal(result.after[0].owner, "owner-one");
});

test("malformed purge scopes reject everywhere instead of falling back to legacy", async t => {
  const { page } = await fixture(t);
  const result = await page.evaluate(async ({ valid }) => {
    const { openRecoveryStore } = await import("/recovery-store.js");
    const store = openRecoveryStore();
    const row = {
      id: "row-a", root: "root", slot: "slot", destination: "module:notes", machine: "desk",
      module: "notes", owner: "owner-one", binding: "binding-one", schema: "fixture",
      version: 1, state: { text: "Draft" }, dirty: true, updated: 1,
    };
    const malformed = [
      null, {}, { ...valid, version: 2 }, { ...valid, approval: "not-a-uuid" },
      { ...valid, approval: "00000000-0000-0000-0000-000000000000" },
      { ...valid, installation: "123" },
      { ...valid, destination: null },
      { ...valid, destination: { kind: "other", id: "notes" } },
      { ...valid, destination: { kind: "module", id: "notes", extra: 1 } },
      { ...valid, destination: { kind: "module", id: "../escape" } },
      { ...valid, extra: true },
    ];
    const rejected = [];
    try {
      for (const bad of malformed) {
        const outcomes = await Promise.allSettled([
          store.epoch("owner-one", "binding-one", bad),
          store.put({ ...row, purgeScope: bad }, undefined, "token"),
          store.beginPurge(bad),
          store.purgeScope(bad),
          store.purgeStatus(bad),
        ]);
        rejected.push(outcomes.every(item => item.status === "rejected"
          && /purge scope/i.test(item.reason.message)));
      }
      let missingToken = "";
      try { await store.put({ ...row, purgeScope: valid }, undefined); }
      catch (error) { missingToken = error.message; }
      let malformedOwn = "";
      try { await store.put({ ...row, purgeScope: undefined }, undefined, "token"); }
      catch (error) { malformedOwn = error.message; }
      return { rejected, missingToken, malformedOwn, rows: await store.list() };
    } finally { await store.close(); }
  }, { valid: scope("A") });
  assert.deepEqual(result.rejected, Array(11).fill(true));
  assert.match(result.missingToken, /verified epoch/);
  assert.match(result.malformedOwn, /purge scope/i);
  assert.deepEqual(result.rows, []);
});

test("scope purge deletes exact scope across bindings and keeps same-binding scopes, legacy rows and slot discard separate", async t => {
  const { page } = await fixture(t);
  const result = await page.evaluate(async ({ a, b }) => {
    const { openRecoveryStore } = await import("/recovery-store.js");
    const store = openRecoveryStore();
    const row = (id, owner, binding, scope, text) => {
      const value = {
        id, root: "root", slot: "slot", destination: "module:notes", machine: "desk",
        module: "notes", owner, binding, schema: "fixture", version: 1,
        state: { text }, dirty: true, updated: 1,
      };
      return scope ? { ...value, purgeScope: scope } : value;
    };
    const write = async (value, purgeScope) => {
      const expected = await store.epoch(value.owner, value.binding, purgeScope);
      await store.put(value, undefined, expected);
      return expected;
    };
    try {
      const rowA1 = row("a1", "owner-one", "binding-one", a, "A1");
      const rowA2 = row("a2", "owner-one", "binding-two", a, "A2");
      const rowA3 = row("a3", "owner-two", "binding-three", a, "A3");
      const rowB = row("b1", "owner-one", "binding-one", b, "B1");
      const legacy = row("legacy", "owner-one", "binding-one", null, "Legacy");
      const oldA1 = await write(rowA1, a);
      await write(rowA2, a);
      const oldA3 = await write(rowA3, a);
      const epochB = await write(rowB, b);
      await write(legacy, undefined);

      // Explicit discard removes only that slot and does not fence the scope.
      await store.remove(value => value.id === "a3");
      const afterDiscard = await store.purgeStatus(a);
      await store.put({ ...rowA3, state: { text: "A3 replacement" } }, undefined, oldA3);
      const afterReplace = (await store.list()).find(value => value.id === "a3")?.state.text;

      await store.beginPurge(a);
      const statusPending = await store.purgeStatus(a);
      let staleRejected = false;
      try { await store.put({ ...rowA1, state: { text: "Stale" } }, undefined, oldA1); }
      catch { staleRejected = true; }
      let freshRejected = false;
      try {
        const fresh = await store.epoch("owner-one", "binding-one", a);
        await store.put({ ...rowA1, state: { text: "Fresh token" } }, undefined, fresh);
      } catch { freshRejected = true; }

      const first = await store.purgeScope(a);
      const afterFirst = await store.list();
      const statusCleared = await store.purgeStatus(a);
      const repeated = await store.beginPurge(a);
      const second = await store.purgeScope(a);
      const remainingIds = (await store.list()).map(value => value.id).sort();
      await store.put({ ...rowB, state: { text: "B2" } }, undefined, epochB);
      const legacyEpoch = await store.epoch("owner-one", "binding-one");
      await store.put({ ...legacy, state: { text: "Legacy2" } }, undefined, legacyEpoch);
      const afterSurvivors = (await store.list()).map(value => `${value.id}:${value.state.text}`).sort();

      // Existing owner invalidation keeps owner-wide semantics (including scoped rows).
      const rowC = row("c1", "owner-one", "binding-one", null, "Owner work");
      await store.put(rowC, undefined, await store.epoch("owner-one", "binding-one"));
      const unrelated = row("u1", "owner-two", "binding-nine", null, "Other owner");
      await store.put(unrelated, undefined, await store.epoch("owner-two", "binding-nine"));
      const ownerEpoch = await store.epoch("owner-one", "binding-one");
      await store.invalidate({ owner: "owner-one" });
      let ownerStaleRejected = false;
      try { await store.put({ ...rowB, state: { text: "Owner stale" } }, undefined, ownerEpoch); }
      catch { ownerStaleRejected = true; }
      const afterOwner = (await store.list()).map(value => value.id).sort();
      return {
        afterDiscard, afterReplace, statusPending, staleRejected, freshRejected,
        first, afterFirst: afterFirst.map(value => value.id).sort(), statusCleared,
        repeated, second, remainingIds, afterSurvivors, ownerStaleRejected, afterOwner,
      };
    } finally { await store.close(); }
  }, { a: scope("A"), b: scope("B") });
  assert.equal(result.afterDiscard, "none");
  assert.equal(result.afterReplace, "A3 replacement");
  assert.equal(result.statusPending, "pending");
  assert.equal(result.staleRejected, true);
  assert.equal(result.freshRejected, true);
  assert.equal(result.first.state, "cleared");
  assert.equal(result.first.unscopedRetained, 1);
  assert.deepEqual(result.afterFirst, ["b1", "legacy"]);
  assert.equal(result.statusCleared, "cleared");
  assert.equal(result.repeated.state, "cleared");
  assert.equal(result.second.state, "cleared");
  assert.equal(result.second.unscopedRetained, 1);
  assert.deepEqual(result.remainingIds, ["b1", "legacy"]);
  assert.deepEqual(result.afterSurvivors, ["b1:B2", "legacy:Legacy2"]);
  assert.equal(result.ownerStaleRejected, true);
  assert.deepEqual(result.afterOwner, ["u1"]);
});

test("cross-scope previous and record ids cannot consume or overwrite unrelated drafts", async t => {
  const { page } = await fixture(t);
  const result = await page.evaluate(async ({ a, b }) => {
    const { openRecoveryStore } = await import("/recovery-store.js");
    const store = openRecoveryStore();
    const row = (id, owner, binding, scope, text) => {
      const value = {
        id, root: "root", slot: "slot", destination: "module:notes", machine: "desk",
        module: "notes", owner, binding, schema: "fixture", version: 1,
        state: { text }, dirty: true, updated: 1,
      };
      return scope ? { ...value, purgeScope: scope } : value;
    };
    const write = async (value, purgeScope) => {
      const expected = await store.epoch(value.owner, value.binding, purgeScope);
      await store.put(value, undefined, expected);
      return expected;
    };
    try {
      const epochA = await write(row("a1", "owner-one", "binding-one", a, "A original"), a);
      const epochB = await write(row("b1", "owner-one", "binding-one", b, "B original"), b);
      const epochLegacy = await write(row("legacy", "owner-one", "binding-one", undefined, "Legacy original"), undefined);

      // Exact same-owner/binding/scope replacement remains allowed.
      await write(row("a2", "owner-one", "binding-one", a, "A replace me"), a);
      await store.put(row("a2-new", "owner-one", "binding-one", a, "A replaced"),
        "a2", await store.epoch("owner-one", "binding-one", a));
      const positiveReplace = (await store.list()).map(value => `${value.id}:${value.state.text}`).sort();

      // A previous id from another scope is not retired.
      await store.put(row("b-new", "owner-one", "binding-one", b, "B new"),
        "a1", epochB);
      const afterPrevious = (await store.list()).map(value => `${value.id}:${value.state.text}`).sort();

      const overwriteErrors = [];
      const attempt = async promise => {
        try { await promise; overwriteErrors.push("accepted"); }
        catch (error) { overwriteErrors.push(error.message); }
      };
      await attempt(store.put(row("a1", "owner-one", "binding-one", b, "Wrong scope"), undefined, epochB));
      await attempt(store.put(row("a1", "owner-one", "binding-one", undefined, "Unscoped overwrite"), undefined, epochLegacy));
      await attempt(store.put(row("legacy", "owner-one", "binding-one", b, "Scoped overwrite"), undefined, epochB));
      await attempt(store.put(row("b1", "owner-one", "binding-one", a, "Wrong scope reverse"), undefined, epochA));
      const epochOtherOwner = await store.epoch("owner-two", "binding-two", a);
      await attempt(store.put(row("a1", "owner-two", "binding-two", a, "Wrong owner"), undefined, epochOtherOwner));
      const epochOtherBinding = await store.epoch("owner-one", "binding-two", a);
      await attempt(store.put(row("a1", "owner-one", "binding-two", a, "Wrong binding"), undefined, epochOtherBinding));
      const final = (await store.list()).map(value => `${value.id}:${value.state.text}`).sort();
      return { positiveReplace, afterPrevious, overwriteErrors, final };
    } finally { await store.close(); }
  }, { a: scope("A"), b: scope("B") });
  assert.deepEqual(result.positiveReplace, ["a1:A original", "a2-new:A replaced", "b1:B original", "legacy:Legacy original"]);
  assert.deepEqual(result.afterPrevious,
    ["a1:A original", "a2-new:A replaced", "b-new:B new", "b1:B original", "legacy:Legacy original"]);
  for (const error of result.overwriteErrors) {
    assert.match(error, /different owner, binding or purge scope/);
  }
  assert.deepEqual(result.final, result.afterPrevious);
});

test("pending scope fence survives failed delete, reopen and retry while blocking suspended writers", async t => {
  const { page } = await fixture(t);
  const result = await page.evaluate(async ({ a, b }) => {
    const { openRecoveryStore } = await import("/recovery-store.js");
    const first = openRecoveryStore(), writer = openRecoveryStore();
    const row = (id, value, text) => ({
      id, root: "root", slot: "slot", destination: "module:notes", machine: "desk",
      module: "notes", owner: "owner-one", binding: value, schema: "fixture", version: 1,
      state: { text }, dirty: true, updated: 1,
    });
    try {
      const rowA = row("a1", "binding-one", "A");
      const rowB = { ...row("b1", "binding-one", "B"), purgeScope: b };
      const oldEpochA = await first.epoch("owner-one", "binding-one", a);
      await first.put({ ...rowA, purgeScope: a }, undefined, oldEpochA);
      const epochB = await first.epoch("owner-one", "binding-one", b);
      await first.put(rowB, undefined, epochB);

      const originalDelete = IDBObjectStore.prototype.delete;
      let failOnce = true;
      IDBObjectStore.prototype.delete = function(key) {
        if (failOnce && this.name === "views") {
          failOnce = false;
          throw new DOMException("Fixture delete failure", "UnknownError");
        }
        return originalDelete.call(this, key);
      };
      let failed = false;
      try { await first.purgeScope(a); }
      catch { failed = true; }
      finally { IDBObjectStore.prototype.delete = originalDelete; }
      const pendingAfterFailure = await first.purgeStatus(a);
      first.close();

      const reopened = openRecoveryStore();
      try {
        const rowsAfterReopen = (await reopened.list()).map(value => value.id).sort();
        const pendingAfterReopen = await reopened.purgeStatus(a);
        let staleRejected = false;
        try { await writer.put({ ...rowA, purgeScope: a, state: { text: "Stale" } }, undefined, oldEpochA); }
        catch { staleRejected = true; }
        await writer.put({ ...rowB, state: { text: "B updated" } }, undefined, epochB);
        const retried = await reopened.purgeScope(a);
        const rowsAfterRetry = (await reopened.list()).map(value => `${value.id}:${value.state.text}`).sort();
        const statusAfterRetry = await reopened.purgeStatus(a);
        let permanent = false;
        try {
          const token = await reopened.epoch("owner-one", "binding-one", a);
          await reopened.put({ ...rowA, purgeScope: a }, undefined, token);
        } catch { permanent = true; }
        const idempotent = await reopened.purgeScope(a);
        const finalRows = (await reopened.list()).map(value => value.id);
        return { failed, pendingAfterFailure, rowsAfterReopen, pendingAfterReopen,
          staleRejected, retried, rowsAfterRetry, statusAfterRetry, permanent,
          idempotent, finalRows };
      } finally { reopened.close(); writer.close(); }
    } catch (error) {
      await first.close().catch(() => {});
      await writer.close().catch(() => {});
      throw error;
    }
  }, { a: scope("A"), b: scope("B") });
  assert.equal(result.failed, true);
  assert.equal(result.pendingAfterFailure, "pending");
  assert.deepEqual(result.rowsAfterReopen, ["a1", "b1"]);
  assert.equal(result.pendingAfterReopen, "pending");
  assert.equal(result.staleRejected, true);
  assert.equal(result.retried.state, "cleared");
  assert.deepEqual(result.rowsAfterRetry, ["b1:B updated"]);
  assert.equal(result.statusAfterRetry, "cleared");
  assert.equal(result.permanent, true);
  assert.equal(result.idempotent.state, "cleared");
  assert.deepEqual(result.finalRows, ["b1"]);
});

test("origin purge fences legacy and scoped writers, keeps permanent scope tombstones and allows fresh tokens only after completion", async t => {
  const { page } = await fixture(t);
  const result = await page.evaluate(async ({ a, b, c }) => {
    const { openRecoveryStore } = await import("/recovery-store.js");
    const store = openRecoveryStore();
    const row = (id, scope, text) => {
      const value = {
        id, root: "root", slot: "slot", destination: "module:notes", machine: "desk",
        module: "notes", owner: "owner-one", binding: "binding-one", schema: "fixture",
        version: 1, state: { text }, dirty: true, updated: 1,
      };
      return scope ? { ...value, purgeScope: scope } : value;
    };
    const put = async (value, purgeScope) => {
      const expected = await store.epoch("owner-one", "binding-one", purgeScope);
      await store.put(value, undefined, expected);
      return expected;
    };
    try {
      await put(row("a1", a, "A"), a);
      const purgedA = await store.purgeScope(a);
      const rowB = row("b1", b, "B");
      const oldScoped = await put(rowB, b);
      const legacy = row("legacy", undefined, "Legacy");
      const oldLegacy = await put(legacy, undefined);

      const pending = await store.beginOriginPurge();
      const originToken = pending.token;
      const pendingPutOld = await store.put({ ...legacy, state: { text: "Old token" } }, undefined, oldLegacy)
        .then(() => false, () => true);
      const pendingPutNoToken = await store.put({ ...legacy, state: { text: "No token" } })
        .then(() => false, () => true);
      let epochPendingError = "", epochPendingScopedError = "";
      try { await store.epoch("owner-one", "binding-one"); }
      catch (error) { epochPendingError = error.message; }
      try { await store.epoch("owner-one", "binding-one", b); }
      catch (error) { epochPendingScopedError = error.message; }

      // A failed origin delete leaves the durable pending fence in place.
      const originalDelete = IDBObjectStore.prototype.delete;
      let failOnce = true;
      IDBObjectStore.prototype.delete = function(key) {
        if (failOnce && this.name === "views") {
          failOnce = false;
          throw new DOMException("Fixture origin delete failure", "UnknownError");
        }
        return originalDelete.call(this, key);
      };
      let originDeleteFailed = false;
      try { await store.purgeOrigin(originToken); }
      catch { originDeleteFailed = true; }
      finally { IDBObjectStore.prototype.delete = originalDelete; }
      const rowsAfterFailedOrigin = (await store.list()).map(value => value.id).sort();
      const probe = await store.beginOriginPurge();
      const pendingAfterFailedOrigin = probe.state;
      const pendingTokenSame = probe.token === originToken;
      let oldDuringPendingOrigin = false;
      try { await store.put({ ...legacy, state: { text: "Still fenced" } }, undefined, oldLegacy); }
      catch { oldDuringPendingOrigin = true; }

      const completed = await store.purgeOrigin(originToken);
      const rowsAfterOrigin = await store.list();
      const scopeTombstoneAfterOrigin = await store.purgeStatus(a);
      const scopePurgedAfterOrigin = await store.purgeStatus(b);
      const oldLegacyAfter = await store.put({ ...legacy, state: { text: "Stale legacy" } }, undefined, oldLegacy)
        .then(() => false, () => true);
      const oldScopedAfter = await store.put({ ...rowB, state: { text: "Stale scoped" } }, undefined, oldScoped)
        .then(() => false, () => true);
      const noTokenAfter = await store.put({ ...legacy, state: { text: "No token after" } })
        .then(() => false, () => true);
      let tombstoneRejected = false;
      try {
        const freshAToken = await store.epoch("owner-one", "binding-one", a);
        await store.put({ ...row("a2", a, "New A attempt"), purgeScope: a }, undefined, freshAToken);
      } catch { tombstoneRejected = true; }
      const newLegacyToken = await store.epoch("owner-one", "binding-one");
      await store.put({ ...legacy, id: "new-legacy", state: { text: "New legacy" } }, undefined, newLegacyToken);
      const newScopeToken = await store.epoch("owner-one", "binding-one", c);
      await store.put({ ...row("c1", c, "New scope"), purgeScope: c }, undefined, newScopeToken);
      const finalRows = (await store.list()).map(value => value.id).sort();
      return { purgedA, pending, pendingToken: originToken, pendingPutOld, pendingPutNoToken,
        epochPendingError, epochPendingScopedError, originDeleteFailed, rowsAfterFailedOrigin,
        pendingAfterFailedOrigin, pendingTokenSame, oldDuringPendingOrigin, completed,
        rowsAfterOrigin, scopeTombstoneAfterOrigin, scopePurgedAfterOrigin,
        oldLegacyAfter, oldScopedAfter, noTokenAfter, tombstoneRejected, finalRows };
    } finally { await store.close(); }
  }, { a: scope("A"), b: scope("B"), c: scope("C") });
  assert.equal(result.purgedA.state, "cleared");
  assert.equal(result.pending.state, "pending");
  assert.match(result.pendingToken, /^[a-f0-9-]{36}$/);
  assert.equal(result.pendingPutOld, true);
  assert.equal(result.pendingPutNoToken, true);
  assert.match(result.epochPendingError, /cleared/);
  assert.match(result.epochPendingScopedError, /cleared/);
  assert.equal(result.originDeleteFailed, true);
  assert.deepEqual(result.rowsAfterFailedOrigin, ["b1", "legacy"]);
  assert.equal(result.pendingAfterFailedOrigin, "pending");
  assert.equal(result.pendingTokenSame, true);
  assert.equal(result.oldDuringPendingOrigin, true);
  assert.equal(result.completed.state, "cleared");
  assert.equal(result.completed.token, result.pendingToken);
  assert.deepEqual(result.rowsAfterOrigin, []);
  assert.equal(result.scopeTombstoneAfterOrigin, "cleared");
  assert.equal(result.scopePurgedAfterOrigin, "none");
  assert.equal(result.oldLegacyAfter, true);
  assert.equal(result.oldScopedAfter, true);
  assert.equal(result.noTokenAfter, true);
  assert.equal(result.tombstoneRejected, true);
  assert.deepEqual(result.finalRows, ["c1", "new-legacy"]);
});

test("origin purge tokens make same-token retries idempotent and stale operations harmless", async t => {
  const { page } = await fixture(t);
  const result = await page.evaluate(async () => {
    const { openRecoveryStore } = await import("/recovery-store.js");
    const store = openRecoveryStore();
    const row = (id, text) => ({
      id, root: "root", slot: "slot", destination: "module:notes", machine: "desk",
      module: "notes", owner: "owner-one", binding: "binding-one", schema: "fixture",
      version: 1, state: { text }, dirty: true, updated: 1,
    });
    const write = async value => {
      const expected = await store.epoch(value.owner, value.binding);
      await store.put(value, undefined, expected);
    };
    try {
      await write(row("old", "Old"));
      const started = await store.beginOriginPurge();
      const token = started.token;
      const samePending = await store.beginOriginPurge();
      const [first, second] = await Promise.all([
        store.purgeOrigin(token), store.purgeOrigin(token),
      ]);
      await write(row("after", "After origin"));
      const retriedSame = await store.purgeOrigin(token);
      const rowsAfterSameTokenRetry = (await store.list()).map(value => value.id);

      const next = await store.beginOriginPurge();
      const nextPendingRetry = await store.beginOriginPurge();
      let staleWhilePending = "";
      try { await store.purgeOrigin(token); }
      catch (error) { staleWhilePending = error.message; }
      const rowsWhileNextPending = (await store.list()).map(value => value.id);
      const completedNext = await store.purgeOrigin(next.token);
      const rowsAfterNext = await store.list().then(rows => rows.map(value => value.id));
      await write(row("newer", "Newer"));
      let staleAfterComplete = "";
      try { await store.purgeOrigin(token); }
      catch (error) { staleAfterComplete = error.message; }
      const currentRetry = await store.purgeOrigin(next.token);
      const rowsAfterCurrentRetry = (await store.list()).map(value => value.id);
      let invalidToken = "";
      try { await store.purgeOrigin("not-a-uuid"); }
      catch (error) { invalidToken = error.message; }
      return { started, samePending, first, second, retriedSame, rowsAfterSameTokenRetry,
        next, nextPendingRetry, staleWhilePending, rowsWhileNextPending, completedNext,
        rowsAfterNext, staleAfterComplete, currentRetry, rowsAfterCurrentRetry, invalidToken };
    } finally { await store.close(); }
  });
  assert.equal(result.started.state, "pending");
  assert.match(result.started.token, /^[a-f0-9-]{36}$/);
  assert.equal(result.samePending.token, result.started.token);
  assert.equal(result.first.state, "cleared");
  assert.equal(result.second.state, "cleared");
  assert.equal(result.first.token, result.started.token);
  assert.equal(result.second.token, result.started.token);
  assert.equal(result.retriedSame.state, "cleared");
  assert.equal(result.retriedSame.token, result.started.token);
  assert.deepEqual(result.rowsAfterSameTokenRetry, ["after"]);
  assert.notEqual(result.next.token, result.started.token);
  assert.equal(result.nextPendingRetry.token, result.next.token);
  assert.match(result.staleWhilePending, /stale/);
  assert.deepEqual(result.rowsWhileNextPending, ["after"]);
  assert.equal(result.completedNext.state, "cleared");
  assert.equal(result.completedNext.token, result.next.token);
  assert.deepEqual(result.rowsAfterNext, []);
  assert.match(result.staleAfterComplete, /stale/);
  assert.equal(result.currentRetry.state, "cleared");
  assert.equal(result.currentRetry.token, result.next.token);
  assert.deepEqual(result.rowsAfterCurrentRetry, ["newer"]);
  assert.match(result.invalidToken, /origin purge token/);
});

test("capacity refusal preserves existing rows without eviction", async t => {
  const { page } = await fixture(t);
  const result = await page.evaluate(async ({ a }) => {
    const { openRecoveryStore } = await import("/recovery-store.js");
    const store = openRecoveryStore();
    const row = id => ({
      id, root: "root", slot: "slot", destination: "module:notes", machine: "desk",
      module: "notes", owner: "owner-one", binding: "binding-one", schema: "fixture",
      version: 1, state: { text: `Draft ${id}` }, dirty: true, updated: 1,
    });
    try {
      for (let index = 0; index < 128; index++) await store.put(row(`fixture-${index}`));
      const before = await store.list();
      let legacyFailure = "", scopedFailure = "";
      try { await store.put(row("overflow-legacy")); }
      catch (error) { legacyFailure = error.message; }
      const epoch = await store.epoch("owner-one", "binding-one", a);
      try { await store.put({ ...row("overflow-scoped"), purgeScope: a }, undefined, epoch); }
      catch (error) { scopedFailure = error.message; }
      const after = await store.list();
      return { count: before.length, before: before[0], after: after.length,
        afterFirst: after[0], legacyFailure, scopedFailure };
    } finally { await store.close(); }
  }, { a: scope("A") });
  assert.equal(result.count, 128);
  assert.equal(result.after, 128);
  assert.match(result.legacyFailure, /full/);
  assert.match(result.scopedFailure, /full/);
  assert.deepEqual(result.before, result.afterFirst);
});
