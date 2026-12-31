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
    if (["checkpoints.js", "recovery-store.js"].includes(file)) {
      return route.fulfill({ path: fileURLToPath(new URL("../" + file, import.meta.url)), contentType: "text/javascript" });
    }
    return route.fulfill({ body: "<!doctype html><title>Checkpoint fixture</title>", contentType: "text/html" });
  });
  return context;
}
async function open(page, { binding = "machine-one", restore = true } = {}) {
  return page.evaluate(async ({ binding, restore }) => {
    const { createCheckpoints } = await import("/checkpoints.js");
    window.manager = createCheckpoints({ namespace: "build", verify: async () =>
      ({ owner: "a".repeat(64), binding, machine: "one" }) });
    try {
      window.slot = await manager.open("one", { schema: "build.test", restore(state) {
        window.restored = state; return restore;
      } });
      return { state: window.restored };
    } catch (error) { return { error: error.message }; }
  }, { binding, restore });
}
async function rows(page) {
  return page.evaluate(async () => {
    const { openRecoveryStore } = await import("/recovery-store.js");
    const store = openRecoveryStore();
    try { return await store.list(); } finally { await store.close(); }
  });
}
test("trusted-host checkpoints survive repeated reloads and duplicate views own independent writable slots", async t => {
  const context = await fixture(t), page = await context.newPage();
  await page.goto("http://localhost/");
  assert.deepEqual(await open(page), { state: null });
  await page.evaluate(() => slot.save({ text: "Unsent", uncertain: true }));
  for (let i = 0; i < 3; i++) {
    await page.reload();
    assert.deepEqual(await open(page), { state: { text: "Unsent", uncertain: true } });
  }
  await page.evaluate(() => slot.save({ text: "Live original", uncertain: true }));
  const history = await page.evaluate(() => window.history.state);
  const duplicate = await context.newPage();
  await duplicate.goto("http://localhost/");
  await duplicate.evaluate(state => window.history.replaceState(state, ""), history);
  assert.equal((await open(duplicate)).state.text, "Live original");
  await duplicate.evaluate(() => slot.save({ text: "Independent copy", uncertain: false }));
  assert.deepEqual((await rows(page)).map(row => row.state.text).sort(), ["Independent copy", "Live original"]);
  await page.evaluate(() => slot.save({ text: "Still original", uncertain: true }));
  assert.deepEqual((await rows(page)).map(row => row.state.text).sort(), ["Independent copy", "Still original"]);
  await duplicate.evaluate(() => manager.clearOwner());
  assert.deepEqual(await rows(page), []);
  const error = await page.evaluate(() => slot.save({ text: "Late writer" }).then(() => "", error => error.message));
  assert.match(error, /cleared|access ended/);
  assert.deepEqual(await rows(page), []);
});
test("failed restoration and changed identity retain the original checkpoint", async t => {
  const context = await fixture(t), page = await context.newPage();
  await page.goto("http://localhost/");
  await open(page);
  await page.evaluate(() => slot.save({ text: "Retain me" }));
  await page.reload();
  assert.match((await open(page, { binding: "replacement" })).error, /identity/);
  assert.equal((await rows(page))[0].state.text, "Retain me");
  await page.reload();
  assert.match((await open(page, { restore: false })).error, /could not be restored/);
  assert.equal((await rows(page))[0].state.text, "Retain me");
});

test("a new window explicitly restores closed work and active copies remain independently writable", async t => {
  const context = await fixture(t), original = await context.newPage();
  await original.goto("http://localhost/");
  await open(original);
  await original.evaluate(() => slot.save({ text: "Closed work", uncertain: true }));
  await original.close();
  const page = await context.newPage();
  await page.goto("http://localhost/");
  assert.deepEqual(await open(page), { state: null });
  const saved = await page.evaluate(() => slot.saved());
  assert.equal(saved.length, 1);
  assert.deepEqual(Object.keys(saved[0]).sort(), ["id", "updated"]);
  await page.evaluate(id => slot.restore(id), saved[0].id);
  assert.equal(await page.evaluate(() => restored.text), "Closed work");
  assert.equal((await rows(page)).length, 1);
  await page.evaluate(() => slot.save({ text: restored.text, uncertain: true }));
  assert.equal((await rows(page)).length, 1);

  const copy = await context.newPage();
  await copy.goto("http://localhost/");
  await open(copy);
  const active = await copy.evaluate(() => slot.saved());
  await copy.evaluate(id => slot.restore(id), active[0].id);
  await copy.evaluate(() => slot.save({ text: "Copy of active work", uncertain: true }));
  assert.equal((await rows(page)).length, 2);
  await page.evaluate(() => slot.save({ text: "Original still writable" }));
  assert.deepEqual((await rows(page)).map(row => row.state.text).sort(), ["Copy of active work", "Original still writable"]);

  const changed = await context.newPage();
  await changed.goto("http://localhost/");
  await open(changed, { binding: "another-machine" });
  assert.deepEqual(await changed.evaluate(() => slot.saved()), []);
  assert.match(await changed.evaluate(id => slot.restore(id).then(() => "", error => error.message), active[0].id), /no longer available/);
  await page.evaluate(() => manager.clearOwner());
  assert.match(await copy.evaluate(() => slot.saved().then(() => "", error => error.message)), /access changed/);
});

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
const scope = (suffix = "A", kind = "module", id = "notes") => ({
  version: 1, installation: ids.installation,
  approval: ids[`approval${suffix}`], generation: ids[`generation${suffix}`],
  device: ids.device, destination: { kind, id },
});

test("remembered mode requires exact verified scope, isolates same-binding approvals and preserves rows on missing or malformed scope", async t => {
  const context = await fixture(t), page = await context.newPage();
  await page.goto("http://localhost/");
  const a = scope("A", "module", "notes");
  const b = scope("B", "board", "ops");
  const result = await page.evaluate(async ({ a, b }) => {
    const { createCheckpoints, clearCheckpointScope } = await import("/checkpoints.js");
    const { openRecoveryStore } = await import("/recovery-store.js");
    const setup = async (namespace, purgeScope) => {
      const manager = createCheckpoints({ namespace, requirePurgeScope: true,
        verify: async () => ({ owner: "a".repeat(64), binding: "machine-one", machine: "one", purgeScope }) });
      const slot = await manager.open("one", { schema: "build.test", restore() { return true; } });
      return { manager, slot };
    };
    const alpha = await setup("build-a", a);
    const beta = await setup("build-b", b);
    await alpha.slot.save({ text: "Module approval" });
    await beta.slot.save({ text: "Board approval" });

    const cleared = await clearCheckpointScope(a);
    const store = openRecoveryStore();
    let rowsAfter;
    try { rowsAfter = await store.list(); } finally { await store.close(); }
    const alphaAfterClear = await alpha.slot.save({ text: "Stale module writer" }).then(() => "", error => error.message);
    await beta.slot.save({ text: "Board continues" });

    const missing = createCheckpoints({ namespace: "build-missing", requirePurgeScope: true,
      verify: async () => ({ owner: "a".repeat(64), binding: "machine-one", machine: "one" }) });
    const missingError = await missing.open("one", { schema: "build.test", restore() { return true; } })
      .then(() => "", error => error.message);
    const malformedValue = { ...a, extra: true };
    const malformedRequired = createCheckpoints({ namespace: "build-malformed-required", requirePurgeScope: true,
      verify: async () => ({ owner: "a".repeat(64), binding: "machine-one", purgeScope: malformedValue }) });
    const malformedRequiredError = await malformedRequired.open("one", { schema: "build.test", restore() { return true; } })
      .then(() => "", error => error.message);
    const malformedOptional = createCheckpoints({ namespace: "build-malformed-optional",
      verify: async () => ({ owner: "a".repeat(64), binding: "machine-one", purgeScope: malformedValue }) });
    const malformedOptionalError = await malformedOptional.open("one", { schema: "build.test", restore() { return true; } })
      .then(() => "", error => error.message);
    const retained = openRecoveryStore();
    let rowsFinal;
    try { rowsFinal = await retained.list(); } finally { await retained.close(); }
    alpha.manager.close(); beta.manager.close(); missing.close();
    malformedRequired.close(); malformedOptional.close();
    return { cleared, rowsAfter, alphaAfterClear, missingError, malformedRequiredError,
      malformedOptionalError, rowsFinal };
  }, { a, b });
  assert.equal(result.cleared.state, "cleared");
  assert.equal(result.rowsAfter.length, 1);
  assert.deepEqual(result.rowsAfter[0].purgeScope, b);
  assert.equal(result.rowsAfter[0].state.text, "Board approval");
  assert.match(result.alphaAfterClear, /cleared|access ended/);
  assert.match(result.missingError, /purge scope/i);
  assert.match(result.malformedRequiredError, /purge scope/i);
  assert.match(result.malformedOptionalError, /purge scope/i);
  assert.equal(result.rowsFinal.length, 1);
  assert.equal(result.rowsFinal[0].state.text, "Board continues");
  assert.deepEqual(result.rowsFinal[0].purgeScope, b);
  await page.close();
});

test("scoped duplicate slots stay independent while scope fence blocks saved and restore before exposing payload and stale writers fail", async t => {
  const context = await fixture(t), a = scope("A");
  const openScoped = async (page, name) => {
    await page.goto("http://localhost/");
    return page.evaluate(async ({ a, name }) => {
      const { createCheckpoints } = await import("/checkpoints.js");
      window.restoreCalls = [];
      window[name] = createCheckpoints({ namespace: "build", requirePurgeScope: true,
        verify: async () => ({ owner: "a".repeat(64), binding: "binding-one", machine: "one", purgeScope: a }) });
      window[name + "Slot"] = await window[name].open("one", { schema: "build.test",
        restore(state, options) { restoreCalls.push({ state, options }); return true; } });
    }, { a, name });
  };
  const first = await context.newPage();
  await openScoped(first, "first");
  await first.evaluate(() => firstSlot.save({ text: "Live original" }));
  const history = await first.evaluate(() => window.history.state);
  const duplicate = await context.newPage();
  await duplicate.goto("http://localhost/");
  await duplicate.evaluate(async ({ a, history }) => {
    window.history.replaceState(history, "");
    const { createCheckpoints } = await import("/checkpoints.js");
    window.dup = createCheckpoints({ namespace: "build", requirePurgeScope: true,
      verify: async () => ({ owner: "a".repeat(64), binding: "binding-one", machine: "one", purgeScope: a }) });
    window.dupSlot = await window.dup.open("one", { schema: "build.test", restore() { return true; } });
  }, { a, history });
  assert.equal(await duplicate.evaluate(() => dupSlot.save({ text: "Duplicate work" }).then(() => 1)), 1);
  assert.equal(await first.evaluate(() => firstSlot.save({ text: "Still original" }).then(() => 1)), 1);
  const savedRows = await rows(first);
  assert.equal(savedRows.length, 2);
  assert.equal(savedRows.every(row => row.purgeScope.approval === a.approval), true);
  assert.equal(savedRows.some(row => row.state.text === "Duplicate work"), true);
  assert.equal(savedRows.some(row => row.state.text === "Still original"), true);

  // Ordinary close keeps the scoped checkpoint and creates no purge fence.
  await first.close();
  const reopened = await context.newPage();
  await openScoped(reopened, "reopened");
  // The fresh document has its own slot; explicitly validate saved metadata and no purge fence.
  const closeCheck = await reopened.evaluate(async ({ a }) => {
    const { openRecoveryStore } = await import("/recovery-store.js");
    const store = openRecoveryStore();
    try {
      const status = await store.purgeStatus(a);
      const saved = await reopenedSlot.saved();
      return { status, saved, calls: restoreCalls };
    } finally { await store.close(); }
  }, { a });
  assert.equal(closeCheck.status, "none");
  assert.ok(closeCheck.saved.length >= 1);
  assert.equal(closeCheck.calls.some(call => call.state?.text === "Still original" && call.options.explicit === true), false);

  // Pending scope fence blocks saved/restore before any payload import, even before deletion.
  const blocked = await reopened.evaluate(async ({ a }) => {
    const { openRecoveryStore } = await import("/recovery-store.js");
    const store = openRecoveryStore();
    const saved = await reopenedSlot.saved();
    await store.beginPurge(a);
    const statusPending = await store.purgeStatus(a);
    const savedError = await reopenedSlot.saved().then(() => "", error => error.message);
    const restoreError = await reopenedSlot.restore(saved[0].id).then(() => "", error => error.message);
    const rowsPending = await store.list();
    const cleared = await store.purgeScope(a);
    const rowsCleared = await store.list();
    await store.close();
    const staleSave = await reopenedSlot.save({ text: "Stale writer after fence" }).then(() => "", error => error.message);
    return { saved, statusPending, savedError, restoreError, restoreCalls,
      rowsPending: rowsPending.length, cleared, rowsCleared: rowsCleared.length, staleSave };
  }, { a });
  assert.equal(blocked.statusPending, "pending");
  assert.match(blocked.savedError, /access changed|cleared/);
  assert.match(blocked.restoreError, /access changed|cleared/);
  assert.deepEqual(blocked.restoreCalls.filter(call => call.options.explicit), []);
  assert.equal(blocked.restoreCalls.some(call => call.state?.text), false);
  assert.ok(blocked.rowsPending >= 1, "pending fence retains rows until delete phase");
  assert.equal(blocked.cleared.state, "cleared");
  assert.equal(blocked.rowsCleared, 0);
  assert.match(blocked.staleSave, /cleared|access ended/);
  assert.equal((await rows(reopened)).length, 0);
  await duplicate.close();
  await reopened.close();
});

test("origin fence invalidates captured scoped epoch before saved or restore exposes rows", async t => {
  const context = await fixture(t), a = scope("A");
  const first = await context.newPage();
  await first.goto("http://localhost/");
  await first.evaluate(async a => {
    const { createCheckpoints } = await import("/checkpoints.js");
    window.first = createCheckpoints({ namespace: "build", requirePurgeScope: true,
      verify: async () => ({ owner: "a".repeat(64), binding: "binding-one", purgeScope: a }) });
    window.firstSlot = await window.first.open("one", { schema: "build.test", restore() { return true; } });
    await window.firstSlot.save({ text: "Origin fenced work" });
  }, a);
  await first.close();
  const second = await context.newPage();
  await second.goto("http://localhost/");
  const result = await second.evaluate(async a => {
    const { createCheckpoints } = await import("/checkpoints.js");
    const { openRecoveryStore } = await import("/recovery-store.js");
    window.restoreCalls = [];
    const manager = createCheckpoints({ namespace: "build", requirePurgeScope: true,
      verify: async () => ({ owner: "a".repeat(64), binding: "binding-one", purgeScope: a }) });
    const slot = await manager.open("one", { schema: "build.test",
      restore(state, options) { restoreCalls.push({ state, options }); return true; } });
    const saved = await slot.saved();
    const store = openRecoveryStore();
    const token = (await store.beginOriginPurge()).token;
    const savedError = await slot.saved().then(() => "", error => error.message);
    const restoreError = await slot.restore(saved[0].id).then(() => "", error => error.message);
    const saveError = await slot.save({ text: "Stale against origin fence" }).then(() => "", error => error.message);
    const rowsPending = (await store.list()).map(row => row.state.text);
    const cleared = await store.purgeOrigin(token);
    const rowsCleared = (await store.list()).length;
    await store.close();
    const clearedSave = await slot.save({ text: "Stale after origin clear" }).then(() => "", error => error.message);
    manager.close();
    return { saved: saved.length, savedError, restoreError, restoreCalls, saveError,
      rowsPending, cleared, rowsCleared, clearedSave };
  }, a);
  assert.equal(result.saved, 1);
  assert.match(result.savedError, /access changed|cleared/);
  assert.match(result.restoreError, /access changed|cleared/);
  assert.deepEqual(result.restoreCalls.filter(call => call.options.explicit), []);
  assert.match(result.saveError, /cleared|access ended/);
  assert.deepEqual(result.rowsPending, ["Origin fenced work"]);
  assert.equal(result.cleared.state, "cleared");
  assert.equal(result.rowsCleared, 0);
  assert.match(result.clearedSave, /cleared|access ended/);
  await second.close();
});

test("fresh scoped manager rejects pending origin purge, then resumes new drafts after same-token completion while old token fails", async t => {
  const context = await fixture(t), a = scope("A");
  const first = await context.newPage();
  await first.goto("http://localhost/");
  const started = await first.evaluate(async a => {
    const { createCheckpoints } = await import("/checkpoints.js");
    const { openRecoveryStore } = await import("/recovery-store.js");
    window.first = createCheckpoints({ namespace: "build", requirePurgeScope: true,
      verify: async () => ({ owner: "a".repeat(64), binding: "binding-one", purgeScope: a }) });
    window.firstSlot = await window.first.open("one", { schema: "build.test", restore() { return true; } });
    await window.firstSlot.save({ text: "Old origin draft" });
    const store = openRecoveryStore();
    const oldToken = await store.epoch("a".repeat(64), "binding-one", a);
    const origin = await store.beginOriginPurge();
    await store.close();
    return { oldToken, token: origin.token };
  }, a);
  await first.close();

  const pendingPage = await context.newPage();
  await pendingPage.goto("http://localhost/");
  const pending = await pendingPage.evaluate(async ({ a, token }) => {
    const { createCheckpoints } = await import("/checkpoints.js");
    const { openRecoveryStore } = await import("/recovery-store.js");
    let restoreCalls = 0;
    const manager = createCheckpoints({ namespace: "build", requirePurgeScope: true,
      verify: async () => ({ owner: "a".repeat(64), binding: "binding-one", purgeScope: a }) });
    const error = await manager.open("one", { schema: "build.test",
      restore() { restoreCalls++; return true; } }).then(() => "", error => error.message);
    const store = openRecoveryStore();
    const rowsPending = (await store.list()).map(row => row.state.text);
    const cleared = await store.purgeOrigin(token);
    await store.close();
    manager.close();
    return { error, restoreCalls, rowsPending, cleared };
  }, { a, token: started.token });
  assert.match(pending.error, /cleared/);
  assert.equal(pending.restoreCalls, 0);
  assert.deepEqual(pending.rowsPending, ["Old origin draft"]);
  assert.equal(pending.cleared.state, "cleared");
  await pendingPage.close();

  const fresh = await context.newPage();
  await fresh.goto("http://localhost/");
  const resumed = await fresh.evaluate(async ({ a, oldToken }) => {
    const { createCheckpoints } = await import("/checkpoints.js");
    const { openRecoveryStore } = await import("/recovery-store.js");
    const manager = createCheckpoints({ namespace: "build", requirePurgeScope: true,
      verify: async () => ({ owner: "a".repeat(64), binding: "binding-one", purgeScope: a }) });
    let restored;
    const slot = await manager.open("one", { schema: "build.test",
      restore(state) { restored = state; return true; } });
    await slot.save({ text: "New origin draft" });
    const store = openRecoveryStore();
    let oldTokenError = "";
    try {
      await store.put({ id: "old-token-row", root: "old-root", slot: "old-slot", destination: "build",
        machine: "", module: "build", owner: "a".repeat(64), binding: "binding-one", purgeScope: a,
        schema: "build.test", version: 1, state: { text: "Old token" }, dirty: true, updated: 1 },
        undefined, oldToken);
    } catch (error) { oldTokenError = error.message; }
    const rows = (await store.list()).map(row => row.state.text);
    await store.close();
    manager.close();
    return { restored, oldTokenError, rows };
  }, { a, oldToken: started.oldToken });
  assert.equal(resumed.restored, null);
  assert.match(resumed.oldTokenError, /cleared/);
  assert.deepEqual(resumed.rows, ["New origin draft"]);
  await fresh.close();
});
