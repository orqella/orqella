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
