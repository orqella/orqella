import assert from "node:assert/strict";
import { test } from "node:test";
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { machine } from "./fleet.mjs";
import { destinationPath } from "../destinations.js";

const local = { version: 1, hub: "desk", kind: "module", node: "local", machine: "desk", module: "sample" };
async function client(t, hub, descriptor = local) {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const context = await browser.newContext();
  context.setDefaultTimeout(12000);
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  await hub.unlock(page, destinationPath(descriptor));
  return { page, context, errors };
}
const frame = page => page.frameLocator("main > iframe");
async function ready(page) {
  await frame(page).locator("#draft:not(:disabled)").waitFor();
}
async function edit(page, text) {
  await frame(page).getByLabel("Draft", { exact: true }).fill(text);
  await frame(page).locator("body").evaluate(() => window.saveDraft());
  await frame(page).locator("#saved", { hasText: "Saved" }).waitFor();
}
async function rows(page) {
  return page.evaluate(async () => {
    const { openRecoveryStore } = await import("/__orqella/view-assets/recovery-store.js");
    const store = openRecoveryStore();
    try { return await store.list(); } finally { await store.close(); }
  });
}
async function reload(page) {
  const accept = dialog => dialog.accept();
  page.on("dialog", accept);
  try { await page.reload(); } finally { page.off("dialog", accept); }
}

test("draft checkpoints survive renderer loss and uncertain submissions are never replayed", { timeout: 60000 }, async t => {
  const hub = await machine(t, { machineId: "desk", instances: "recovery", permissions: ["storage"] });
  const started = await client(t, hub);
  let page = started.page;
  const { context, errors } = started;
  await ready(page);
  await edit(page, "Unsent private draft");
  let submits = 0;
  context.on("request", request => {
    if (request.method() === "POST" && new URL(request.url()).pathname.endsWith("/rpc") &&
        request.postDataJSON()?.method === "storage.set") submits++;
  });
  await frame(page).getByRole("button", { name: "Submit", exact: true }).click();
  await frame(page).locator("#saved", { hasText: "Check previous submission" }).waitFor();
  assert.equal(submits, 1);
  const oldRoot = await page.evaluate(() => history.state.orqellaView);
  const protocol = await page.context().newCDPSession(page);
  const crashed = new Promise(resolve => page.once("crash", resolve));
  void protocol.send("Page.crash").catch(() => {});
  await crashed;
  await page.close();
  page = await context.newPage();
  page.on("pageerror", error => errors.push(error.message));
  await page.goto(hub.origin + destinationPath(local));
  await ready(page);
  await page.getByRole("button", { name: "Saved drafts", exact: true }).click();
  const navigated = page.waitForEvent("load");
  await page.getByRole("dialog", { name: "Saved drafts" }).getByRole("button").filter({ hasText: "sample · desk ·" }).click();
  await navigated;
  await ready(page);
  assert.equal(await frame(page).getByLabel("Draft", { exact: true }).inputValue(), "Unsent private draft");
  assert.equal(await frame(page).locator("#saved").textContent(), "Check previous submission");
  assert.equal(submits, 1);
  assert.notEqual(await page.evaluate(() => history.state.orqellaView), oldRoot);
  assert.equal(await page.evaluate(() => JSON.stringify(history.state).includes("Unsent")), false);
  assert.equal(page.url().includes("Unsent"), false);
  assert.equal((await rows(page)).some(row => row.state.text === "Unsent private draft"), true);
  for (let attempt = 0; attempt < 3; attempt++) {
    await reload(page); await ready(page);
    assert.equal(await frame(page).getByLabel("Draft", { exact: true }).inputValue(), "Unsent private draft");
    assert.equal(await frame(page).locator("#saved").textContent(), "Check previous submission");
    assert.equal(submits, 1);
  }
  assert.deepEqual(errors, []);
});

test("oversize drafts stay visible, preserve the last checkpoint and sign-out clears recovery", { timeout: 60000 }, async t => {
  const hub = await machine(t, { machineId: "desk", instances: "recovery" });
  const { page, errors } = await client(t, hub);
  await ready(page); await edit(page, "Last complete draft");
  await frame(page).locator("body").evaluate(async () => {
    document.querySelector("#draft").value = "x".repeat(300000);
    await window.saveDraft();
  });
  await page.locator("#draftStatus", { hasText: "256 KiB" }).waitFor();
  assert.equal((await frame(page).getByLabel("Draft", { exact: true }).inputValue()).length, 300000);
  assert.equal((await rows(page))[0].state.text, "Last complete draft");
  page.once("dialog", dialog => dialog.accept());
  await page.getByRole("button", { name: "Sign out", exact: true }).click();
  await page.locator("#status", { hasText: "Signed out" }).waitFor();
  assert.equal((await rows(page)).length, 0);
  assert.equal(await page.locator("main iframe").count(), 0);
  const session = await (await page.request.get(hub.origin + "/__orqella/session")).json();
  assert.equal(session.privileged, false);
  assert.deepEqual(errors, []);
});

test("back-forward suspension retains the document and revalidates access before resuming", { timeout: 60000 }, async t => {
  const hub = await machine(t, { machineId: "desk", instances: "recovery" });
  const { page, errors } = await client(t, hub);
  await ready(page); await edit(page, "History draft");
  const src = await page.locator("main > iframe").getAttribute("src");
  await page.evaluate(() => dispatchEvent(new PageTransitionEvent("pagehide", { persisted: true })));
  await page.locator("#status", { hasText: "Connection interrupted" }).waitFor();
  assert.equal(await frame(page).locator("body").evaluate(() =>
    window.orqella.call("module.info").then(() => "allowed", () => "paused")), "paused");
  await page.evaluate(() => dispatchEvent(new PageTransitionEvent("pageshow", { persisted: true })));
  await page.locator("aside").waitFor({ state: "hidden" });
  assert.equal(await page.locator("main > iframe").getAttribute("src"), src);
  assert.equal(await frame(page).getByLabel("Draft", { exact: true }).inputValue(), "History draft");
  assert.equal(await frame(page).locator("body").evaluate(async () => (await window.orqella.call("module.info")).id), "sample");
  assert.deepEqual(errors, []);
});

test("observed permission withdrawal clears affected draft checkpoints", { timeout: 60000 }, async t => {
  const hub = await machine(t, { machineId: "desk", instances: "recovery", permissions: ["storage"] });
  const { page, errors } = await client(t, hub);
  await ready(page); await edit(page, "Withdrawn draft");
  const [module] = await (await page.request.get(hub.origin + "/api/v1/nodes/local/modules")).json();
  const changed = await page.request.post(hub.origin + "/api/v1/nodes/local/modules/sample/permissions/reviewed", {
    headers: { "X-Orqella": "1" }, data: { permissions: [], permission_revision: module.permission_revision, sandbox_acknowledged: true },
  });
  assert.equal(changed.ok(), true, await changed.text());
  await page.waitForFunction(async () => {
    const { openRecoveryStore } = await import("/__orqella/view-assets/recovery-store.js");
    const store = openRecoveryStore();
    try { return (await store.list()).length === 0; } finally { await store.close(); }
  });
  await reload(page); await ready(page);
  assert.equal(await frame(page).getByLabel("Draft", { exact: true }).inputValue(), "");
  assert.deepEqual(errors, []);
});

test("concurrent checkpoint capacity failures never evict an existing unsaved draft", { timeout: 60000 }, async t => {
  const hub = await machine(t, { machineId: "desk", instances: "recovery" });
  const { page } = await client(t, hub);
  await ready(page); await edit(page, "Keep at capacity");
  const result = await page.evaluate(async () => {
    const { openRecoveryStore } = await import("/__orqella/view-assets/recovery-store.js");
    const first = openRecoveryStore(), second = openRecoveryStore();
    try {
      const [original] = await first.list();
      for (let index = 0; index < 126; index++) {
        await first.put({ ...original, id: `fixture-${index}` });
      }
      const attempts = await Promise.allSettled([
        first.put({ ...original, id: "writer-one" }),
        second.put({ ...original, id: "writer-two" }),
      ]);
      const saved = await first.list();
      return { count: saved.length, statuses: attempts.map(item => item.status).sort(),
        original: saved.find(row => row.id === original.id)?.state.text };
    } finally { await first.close(); await second.close(); }
  });
  assert.deepEqual(result, { count: 128, statuses: ["fulfilled", "rejected"], original: "Keep at capacity" });
});

test("cleared checkpoints cannot be republished by a suspended writer that missed the broadcast", { timeout: 60000 }, async t => {
  const hub = await machine(t, { machineId: "desk", instances: "recovery" });
  const { page } = await client(t, hub);
  await ready(page); await edit(page, "Before clear");
  const result = await page.evaluate(async () => {
    const { openRecoveryStore } = await import("/__orqella/view-assets/recovery-store.js");
    const writer = openRecoveryStore(), manager = openRecoveryStore();
    try {
      const [saved] = await writer.list();
      const oldEpoch = await writer.epoch(saved.owner, saved.binding);
      await manager.invalidate({ owner: saved.owner });
      const attempt = await Promise.allSettled([writer.put(saved, undefined, oldEpoch)]);
      return { result: attempt[0].status, remaining: (await manager.list()).length };
    } finally { await writer.close(); await manager.close(); }
  });
  assert.deepEqual(result, { result: "rejected", remaining: 0 });
});

test("incompatible schemas and rejected restoration preserve the saved copy", { timeout: 60000 }, async t => {
  const hub = await machine(t, { machineId: "desk", instances: "recovery" });
  const { page, errors } = await client(t, hub);
  await ready(page); await edit(page, "Retain incompatible draft");
  const source = await page.evaluate(() => history.state.orqellaView);
  await page.evaluate(async () => {
    const { openRecoveryStore } = await import("/__orqella/view-assets/recovery-store.js");
    const store = openRecoveryStore();
    try { const [row] = await store.list(); await store.put({ ...row, version: 2 }); }
    finally { await store.close(); }
  });
  await reload(page);
  await page.locator("#draftStatus", { hasText: "schema changed" }).waitFor();
  assert.equal((await rows(page))[0].state.text, "Retain incompatible draft");
  await page.evaluate(async source => {
    const { openRecoveryStore } = await import("/__orqella/view-assets/recovery-store.js");
    const store = openRecoveryStore();
    try {
      const [row] = await store.list();
      await store.put({ ...row, version: 1, state: { text: row.state.text, uncertain: "incompatible" } });
    } finally { await store.close(); }
    history.replaceState({ ...history.state, orqellaView: source }, "");
  }, source);
  await reload(page);
  await page.locator("#draftStatus", { hasText: "could not restore" }).waitFor();
  assert.equal((await rows(page))[0].state.text, "Retain incompatible draft");
  assert.deepEqual(errors, []);
});

test("duplicated views fork writable draft slots and cannot discard the live original", { timeout: 60000 }, async t => {
  const hub = await machine(t, { machineId: "desk", instances: "recovery" });
  const { page, context, errors } = await client(t, hub);
  await ready(page); await edit(page, "Original");
  const state = await page.evaluate(() => history.state);
  const duplicate = await context.newPage();
  await duplicate.goto(hub.origin);
  await duplicate.evaluate(state => history.replaceState(state, ""), state);
  await duplicate.goto(hub.origin + destinationPath(local));
  await ready(duplicate);
  // Cross-document navigation creates its own history entry; reproduce a
  // browser's Duplicate Tab history snapshot before the recovering reload.
  await duplicate.evaluate(state => history.replaceState(state, ""), state);
  await reload(duplicate); await ready(duplicate);
  assert.equal(await frame(duplicate).getByLabel("Draft", { exact: true }).inputValue(), "Original");
  await edit(duplicate, "Duplicate");
  assert.equal(await frame(page).getByLabel("Draft", { exact: true }).inputValue(), "Original");
  const saved = await rows(page);
  assert.equal(saved.some(row => row.state.text === "Original"), true);
  assert.equal(saved.some(row => row.state.text === "Duplicate"), true);
  await frame(duplicate).locator("body").evaluate(() => window.discardDraft());
  await reload(page); await ready(page);
  assert.equal(await frame(page).getByLabel("Draft", { exact: true }).inputValue(), "Original");
  assert.deepEqual(errors, []);
});

test("remote draft recovery validates machine and installation across restart and denies replacement", { timeout: 60000 }, async t => {
  const peer = await machine(t, { machineId: "studio", instances: "recovery" });
  const hub = await machine(t, { machineId: "desk", instances: "recovery", routes: [peer.routeAs("alias")] });
  const { page, errors } = await client(t, hub, { ...local, node: "studio", machine: "studio" });
  await ready(page); await edit(page, "Studio draft");
  await peer.restart();
  await reload(page); await ready(page);
  assert.equal(await frame(page).getByLabel("Draft", { exact: true }).inputValue(), "Studio draft");
  await edit(page, "Studio after restart");
  const config = join(peer.home, "config/config.toml");
  await writeFile(config, (await readFile(config, "utf8")).replace('machine_id = "studio"', 'machine_id = "replacement"'));
  await peer.restart();
  await reload(page);
  await page.locator("#status", { hasText: "Cannot verify" }).waitFor();
  assert.equal(await page.locator("main iframe").count(), 0);
  assert.equal((await rows(page)).some(row => row.state.text === "Studio after restart"), true);
  assert.deepEqual(errors, []);
});

test("interrupted edits checkpoint locally; clearing drafts propagates across views without republishing", { timeout: 60000 }, async t => {
  const peer = await machine(t, { machineId: "studio", instances: "recovery" });
  const hub = await machine(t, { machineId: "desk", instances: "recovery", routes: [peer.routeAs("alias")] });
  const { page, context, errors } = await client(t, hub, { ...local, node: "studio", machine: "studio" });
  await ready(page); await edit(page, "Before interruption");
  const other = await context.newPage();
  await other.goto(hub.origin + destinationPath(local));
  await ready(other); await edit(other, "Other window");
  await peer.stop();
  await page.locator("#status", { hasText: "Connection interrupted" }).waitFor();
  await edit(page, "Edited offline");
  assert.equal((await rows(page)).some(row => row.state.text === "Edited offline"), true);
  await other.getByRole("button", { name: "Saved drafts", exact: true }).click();
  other.once("dialog", dialog => dialog.accept());
  await other.getByRole("button", { name: "Clear saved drafts", exact: true }).click();
  await other.locator("#draftStatus", { hasText: "were cleared" }).waitFor();
  await page.waitForFunction(async () => {
    const { openRecoveryStore } = await import("/__orqella/view-assets/recovery-store.js");
    const store = openRecoveryStore();
    try { return (await store.list()).length === 0; } finally { await store.close(); }
  });
  await frame(page).getByLabel("Draft", { exact: true }).fill("Still visible");
  await frame(page).locator("body").evaluate(() => window.saveDraft());
  assert.equal((await rows(page)).length, 0);
  assert.equal(await frame(page).getByLabel("Draft", { exact: true }).inputValue(), "Still visible");
  assert.deepEqual(errors, []);
});
