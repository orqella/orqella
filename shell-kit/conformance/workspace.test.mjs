import assert from "node:assert/strict";
import { test } from "node:test";
import { createServer } from "node:http";
import { once } from "node:events";
import { fileURLToPath } from "node:url";
import { machine } from "./fleet.mjs";
import { createActivity, createPinQueue, dashboardCards, draftShelf, mergeDashboards, orderDashboards, pinKey, prepareEdit, readWorkspace, retryDashboardSync, saveEdit, syncDashboard, syncFleetDashboard, visibleCard } from "../workspace.js";

async function clientFor(browser, target) {
  const page = await browser.newPage();
  await target.unlock(page, "/__orqella/recovery");
  await page.locator("#install").waitFor();
  const client = {
    describe: () => client.request("/api/v1/info"),
    async request(path, { method = "GET", body } = {}) {
      const response = await page.request.fetch(target.origin + path, {
        method, data: body, headers: { "X-Orqella": "1" },
      });
      if (!response.ok()) throw Object.assign(new Error(await response.text()), { status: response.status() });
      return response.json();
    },
  };
  return client;
}

test("reviewed copy: competing edits stop replacement and both layouts survive recovery", { timeout: 30000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const b = await machine(t, { machineId: "b" });
  const a = await machine(t, { machineId: "a", routes: [b.routeAs("b-link")] });
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const [source, target] = await Promise.all([a, b].map(item => clientFor(browser, item)));
  const boards = "/api/v1/dashboards";
  async function add(client, name) {
    const start = await readWorkspace(client);
    return client.request(boards, { method: "PUT", body: {
      revision: start.revision, dashboards: [...start.dashboards, { id: "ops", name, visible: { sample: true, missing: true } }],
      initialLayouts: { ops: { desktop: { order: ["sample"] }, mobile: { order: ["sample", "missing"] } } },
    } });
  }
  const { revision } = await add(source, "Source");
  const original = await add(target, "Original");
  const copy = (action, template = false) => source.request(`${boards}/ops/copy`, {
    method: "POST", body: { revision, node: "b", action, template },
  });
  const first = await copy("preview");
  assert.deepEqual(first.review.matching, ["Original"]);
  assert.deepEqual(first.review.cards, ["a:missing", "a:sample"]);
  assert.equal((await readWorkspace(target)).revision, original.revision);
  const edit = prepareEdit(await readWorkspace(target), "ops", { name: "Competing edit" });
  await saveEdit(target, edit);
  await assert.rejects(copy({ replace: { review: first.review } }), { status: 409 });
  const preview = await copy("preview");
  assert.deepEqual(preview.review.matching, ["Competing edit"]);
  await assert.rejects(copy({ replace: { review: { ...preview.review, destination: "c" } } }), { status: 409 });
  const result = await copy({ replace: { review: preview.review } });
  const saved = await readWorkspace(target);
  const backup = saved.dashboards.find(d => d.name === result.saved);
  assert.match(backup.name, /Competing edit/);
  assert.deepEqual(saved.layouts[backup.id], original.layouts.ops);
  assert.equal(saved.dashboards.find(d => d.id === "ops").name, "Source");
  await assert.rejects(copy({ replace: { review: preview.review } }), { status: 409 });
  const local = await copy("preview", true);
  assert.deepEqual(local.review.omitted, ["missing"]);
  const created = await copy({ create: { review: local.review } }, true);
  assert.equal(created.saved, null);
  assert.equal(created.name, "Source (copy 1)");
  assert.equal((await readWorkspace(target)).dashboards.length, saved.dashboards.length + 1);
});

test("fleet sync: stable owners, unavailable cards, implicit defaults and exact retries", { timeout: 60000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const b = await machine(t, { machineId: "b", secondCard: true });
  const c = await machine(t, { machineId: "c" });
  const a = await machine(t, { machineId: "a", routes: [b.routeAs("b-link"), c.routeAs("c-link")] });
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const [source, target] = await Promise.all([a, b].map(item => clientFor(browser, item)));
  const start = await readWorkspace(source);
  let sent = false;
  await assert.rejects(syncFleetDashboard({
    describe: () => ({ platform: { features: ["dashboards.sync.checked", "dashboards.sync.retry"] } }),
    request: () => { sent = true; },
  }, start, "dashboard-default"), /Update this hub/);
  assert.equal(sent, false);
  const order = ["sample", "b:sample", "c:sample", "missing:sample"];
  const doc = await source.request("/api/v1/dashboards", { method: "PUT", body: {
    revision: start.revision, dashboards: [...start.dashboards, { id: "ops", name: "Ops",
      visible: Object.fromEntries(order.map(key => [key, true])), homeIcon: "1abc123", private: 42 }],
    initialLayouts: { ops: { desktop: { order, sizes: { "b:sample": { height: 5 } } },
      mobile: { order: order.slice().reverse() } } },
  } });
  await c.stop();
  await assert.rejects(syncFleetDashboard(source, start, "dashboard-default"), { status: 409 });
  const report = await syncFleetDashboard(source, doc, "ops");
  assert.deepEqual(report.peers.filter(p => p.ok).map(p => p.id), ["b"], JSON.stringify(report));
  const saved = await readWorkspace(target);
  const board = saved.dashboards.find(d => d.id === "ops");
  assert.equal(board.homeIcon, "1abc123");
  assert.equal(board.private, undefined);
  const keys = ["a:sample", "sample", "c:sample", "missing:sample"];
  assert.deepEqual(saved.layouts.ops.desktop.order, keys);
  assert.deepEqual(saved.layouts.ops.mobile.order, keys.slice().reverse());
  assert.deepEqual(saved.layouts.ops.desktop.sizes, { sample: { height: 5 } });
  const local = await target.request("/api/v1/modules");
  const cards = dashboardCards(board, [["local", local]], saved.layouts.ops.desktop);
  assert.deepEqual(cards.map(card => card.key), keys);
  assert.deepEqual(cards.filter(card => card.module).map(card => card.key), ["sample"]);
  await c.restart();
  const retry = await retryDashboardSync(source, "ops", report);
  assert.deepEqual(retry.peers.map(p => [p.id, p.ok]), [["c", true]]);
  const third = await readWorkspace(await clientFor(browser, c));
  assert.deepEqual(third.layouts.ops.desktop.order, ["a:sample", "b:sample", "sample", "missing:sample"]);
  assert.deepEqual(await readWorkspace(target), saved);
  await assert.rejects(retryDashboardSync(source, "ops", report), { status: 409 });
  await syncFleetDashboard(source, doc, "dashboard-default");
  const fixed = (await readWorkspace(target)).dashboards.find(d => d.id === "dashboard-default");
  assert.equal(fixed.fixedCards, true);
  assert.equal(visibleCard(fixed, "local", { id: "second" }), false);
  assert.equal(visibleCard(fixed, "a", { id: "sample" }), true);
});

test("fleet sync: a different machine at the saved address cannot receive the board", async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const other = await machine(t, { machineId: "replacement" });
  const hub = await machine(t, { machineId: "a", routes: [other.routeAs("saved-route", "b")] });
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const [source, destination] = await Promise.all([hub, other].map(m => clientFor(browser, m)));
  const before = await readWorkspace(destination);
  const report = await syncFleetDashboard(source, await readWorkspace(source), "dashboard-default");
  assert.deepEqual(report.peers.map(p => [p.id, p.ok]), [["b", false]]);
  assert.deepEqual(await readWorkspace(destination), before);
});

test("sync: failed destinations only, no fallback on old peers, stale or repeated retries", { timeout: 60000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const writes = [];
  const old = createServer((req, res) => {
    if (req.method === "POST") writes.push(req.url);
    res.writeHead(404).end();
  });
  old.listen(0, "127.0.0.1");
  await once(old, "listening");
  t.after(() => old.close());
  const good = await machine(t), blocked = await machine(t), offline = await machine(t);
  await offline.stop();
  const hub = await machine(t, { peer: good, routes: [
    blocked.routeAs("blocked", "blocked"), offline.routeAs("offline", "offline"),
    `[[peers]]\nid = "old"\nname = "Legacy"\ntransport = "direct"\nurl = "http://127.0.0.1:${old.address().port}"\ntoken = "fixture"`,
  ] });
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const [source, first, second] = await Promise.all([hub, good, blocked].map(item => clientFor(browser, item)));
  const id = "ops";
  async function create(client, id, name) {
    const doc = await readWorkspace(client);
    return (await saveEdit(client, prepareEdit(doc, id, { create: true, name, visible: { sample: true } }))).document;
  }
  const doc = await create(source, id, "Ops");
  const before = await create(first, id, "Prior");
  assert.deepEqual((await syncDashboard(first, before, id)).peers, []);
  await create(second, id, "Personal");
  const collision = await create(second, "another", "OPS");
  const report = await syncDashboard(source, doc, id);
  assert.equal(report.peers.length, 4);
  assert.deepEqual(report.peers.filter(r => r.ok).map(r => r.id), ["peer"]);
  assert.match(report.peers.find(r => r.id === "old").error, /update Orqella/i);
  assert.match(report.peers.find(r => r.id === "blocked").error, /different dashboards/);
  assert.deepEqual(await readWorkspace(second), collision);
  const saved = await readWorkspace(first);
  assert.equal(saved.dashboards.find(d => d.id === id).name, "Ops");
  assert.deepEqual(saved.layouts.ops, { desktop: {}, mobile: {} });
  assert.equal(saved.revision, before.revision + 1);
  const localEdit = await saveEdit(first, prepareEdit(saved, id, { name: "Keep me" }));
  await saveEdit(second, prepareEdit(collision, "another", { name: "Renamed" }));
  const next = await retryDashboardSync(source, id, report);
  assert.deepEqual(next.peers.map(peer => peer.id).sort(), ["blocked", "offline", "old"]);
  assert.ok(next.peers.find(peer => peer.id === "blocked").ok);
  assert.deepEqual(await readWorkspace(first), localEdit.document);
  const repaired = await readWorkspace(second);
  assert.equal(repaired.dashboards.find(d => d.id === id).name, "Ops");
  assert.equal(repaired.dashboards.find(d => d.id === "another").name, "Renamed");
  await assert.rejects(retryDashboardSync(source, id, report), { status: 409 });
  await saveEdit(source, prepareEdit(doc, id, { name: "Ops 2" }));
  await assert.rejects(retryDashboardSync(source, id, next), { status: 409 });
  assert.deepEqual(await readWorkspace(second), repaired);
  assert.deepEqual(writes, Array(2).fill("/api/v1/peer/dashboards/sync/checked"));
});

test("dashboard list: overlapping or independent reorders keep the hub choice and merge other edits", () => {
  const [a, b, c, d, e, added] = [..."abcdef"].map(id => ({ id, name: id, visible: {} }));
  const original = [a, b, c, d, e];
  const local = [b, { ...a, name: "Mine" }, c, d, e];
  const remoteB = { ...b, visible: { offline: false } };
  const result = mergeDashboards(original, local, [a, added, remoteB, d, c]);
  assert.deepEqual(result.orderConflict, ["b", "a", "c", "d"]);
  assert.deepEqual(result.dashboards, [local[1], added, remoteB, d, c]);
  assert.deepEqual(orderDashboards(result.dashboards, result.orderConflict), [remoteB, added, local[1], c, d]);
  assert.deepEqual(orderDashboards([added, c, remoteB], result.orderConflict), [added, remoteB, c]);
  for (const current of [[a, added, b, c], [b, added, a, c]]) {
    const automatic = mergeDashboards(original, local, current);
    assert.equal(automatic.orderConflict, undefined);
    assert.deepEqual(automatic.dashboards, [b, added, local[1], c]);
  }
});

test("workspace: scoped writers survive stale acknowledgements, quota and denied storage", () => {
  const values = new Map();
  const storage = {
    get length() { return values.size; },
    key: index => [...values.keys()][index],
    getItem: key => values.get(key) ?? null,
    removeItem: key => values.delete(key),
    setItem: (key, value) => values.set(key, value),
  };
  const scope = { hub: "hub", product: "atlas", installation: "example", target: "a:b", storage };
  const first = draftShelf(scope), second = draftShelf(scope);
  const old = first.save("a", { layout: 1 }).record;
  second.save("b", { layout: 2 });
  first.save("a", { layout: 3 });
  assert.equal(second.clear(old), false);
  assert.deepEqual(draftShelf(scope).list().map(item => item.data.layout).sort(), [2, 3]);
  for (const key of ["hub", "product", "installation", "target"]) {
    assert.deepEqual(draftShelf({ ...scope, [key]: "elsewhere" }).list(), []);
  }
  storage.setItem = () => { throw new Error("quota"); };
  const newer = first.save("a", { layout: 4 });
  assert.equal(newer.durable, false);
  assert.equal(first.get("a").data.layout, 4);
  assert.equal(second.get("a").data.layout, 3);
  const denied = draftShelf({ ...scope, storage: new Proxy({}, { get() { throw new Error("denied"); } }) });
  const { record, durable } = denied.save("denied", { layout: 5 });
  assert.equal(durable, false);
  assert.deepEqual(denied.list(), [record]);
  denied.clear(record);
  assert.deepEqual(denied.list(), []);
});

test("pin queue: quota, rapid reversal during a delayed save and unconfirmed replies", async () => {
  const key = pinKey("peer", "sample");
  const shelf = draftShelf({ hub: "hub", product: "atlas", installation: "example", target: "pins", storage: {} });
  const base = { patch: true, revision: crypto.randomUUID(), pins: {} };
  const reply = { patch: true, revision: crypto.randomUUID(), pins: { [key]: 4 }, conflicts: [] };
  const first = Promise.withResolvers(), started = Promise.withResolvers();
  const writes = [], errors = [];
  let view;
  const activity = createActivity({ request: async (_, options) => {
    if (!options.body) return base;
    writes.push(options.body);
    if (writes.length === 1) {
      started.resolve();
      return first.promise;
    }
    return { ...reply, conflicts: [] }; // Reports success but still pinned.
  } });
  const queue = createPinQueue(activity, shelf, { changed: value => { view = value; }, failed: e => errors.push(e) });
  await queue.refresh();
  assert.equal(queue.change(key, 4), false);
  await started.promise;
  assert.equal(queue.change(key, null), false);
  first.resolve(reply);
  await queue.refresh();
  assert.deepEqual(writes[1], { changes: { [key]: null }, expected: { [key]: reply.revision } });
  assert.deepEqual(view.visible, {});
  assert.equal(view.pending, 1);
  assert.equal(shelf.list()[0].data.value, null);
  assert.match(errors[0].message, /did not confirm/);
});

test("workspace: concurrent editors, offline retries, extension fields and checked peer sync", { timeout: 60000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const peer = await machine(t);
  const hub = await machine(t, { peer, web: fileURLToPath(new URL("./probe/", import.meta.url)) });
  const browser = await chromium.launch({ headless: true, executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const client = await clientFor(browser, hub);
  const start = await readWorkspace(client);
  const a = createActivity(client), b = createActivity(client);
  const local = pinKey("local", "sample"), remote = pinKey("peer", "sample");
  const { revision } = await a.readPins();
  const change = (actor, key, value, base) => actor.updatePins({ [key]: value }, { [key]: base });
  await Promise.all([change(a, local, 1, revision), change(b, remote, 2, revision)]);
  const offline = await a.readPins();
  assert.deepEqual(offline.pins, { [local]: 1, [remote]: 2 });
  // Same timestamp after removal is still a different choice.
  const removed = await change(b, local, null, offline.revision);
  await change(b, local, 1, removed.revision);
  const partial = await a.updatePins({ [local]: null, [remote]: null },
    { [local]: offline.revision, [remote]: offline.revision });
  assert.deepEqual(partial.conflicts, [local]);
  assert.deepEqual(partial.pins, { [local]: 1 });
  assert.deepEqual((await change(b, remote, 2, revision)).conflicts, [remote]);
  const applied = await change(a, local, null, partial.revision);
  assert.deepEqual(applied.pins, {});
  assert.deepEqual(await change(a, local, null, partial.revision), applied);
  assert.deepEqual((await change(a, local, 1, null)).conflicts, [local]);
  assert.deepEqual((await change(b, remote, 2, applied.revision)).pins, { [remote]: 2 });
  const ref = { kind: "module", node: "peer", id: "sample" };
  await a.record({ ...ref, prompt: "private", path: "/private" });
  const [recent] = await b.recent();
  assert.deepEqual(recent, { ...ref, at: recent.at });
  await assert.rejects(a.record({ ...ref, id: "private/path" }), /Invalid recent/);
  await Promise.all([a.record({ ...ref, node: "local" }), a.clearRecent()]);
  assert.deepEqual(await b.recent(), []);
  assert.deepEqual((await a.readPins()).pins, { [remote]: 2 });
  assert.deepEqual(await readWorkspace(client), start);
  const history = await b.history();
  assert.ok(history.events.some(event => event.module === "sample"));
  assert.ok(!JSON.stringify(history).includes("private"));
  const id = "ops";
  const base = await client.request("/api/v1/dashboards", { method: "PUT", body: {
    revision: start.revision,
    dashboards: [...start.dashboards, { id, name: "Ops", future: { keys: [1] },
      visible: { sample: false, "peer:sample": true, unknown: false } }],
    initialLayouts: { ops: { desktop: { order: ["sample", "offline", "peer:sample"], future: 7,
      sizes: { sample: { width: 2, height: 2, future: true }, "peer:sample": { height: 7 } } }, mobile: {} } },
  } });
  assert.equal(visibleCard(base.dashboards[1], "local", { id: "sample" }), false);
  assert.equal(visibleCard(base.dashboards[1], "peer", { id: "sample" }), true);
  const rename = prepareEdit(base, id, { name: "NOC" });
  const mobile = prepareEdit(base, id, { profile: "mobile", layout: { order: ["peer:sample", "sample"] } });
  const desktop = prepareEdit(base, id, { profile: "desktop", layout: {
    order: ["peer:sample", "sample"], sizes: { sample: { width: 3 } },
  } });
  const deletion = prepareEdit(base, id, { deleteConfirmed: true });
  await saveEdit(client, desktop);
  await saveEdit(client, mobile);
  const { document: doc } = await saveEdit(client, rename);
  assert.deepEqual(doc.dashboards[1], { ...base.dashboards[1], name: "NOC" });
  assert.deepEqual(doc.layouts.ops.mobile.order, ["peer:sample", "sample"]);
  assert.deepEqual(doc.layouts.ops.desktop.order, ["peer:sample", "offline", "sample"]);
  assert.deepEqual(doc.layouts.ops.desktop.sizes.sample, { width: 3, height: 2, future: true });
  assert.equal(doc.layouts.ops.desktop.future, 7);
  assert.equal((await saveEdit(client, deletion)).deletionPaused, true);
  await assert.rejects(syncDashboard(client, base, id), { status: 409 });
  const synced = await syncDashboard(client, doc, id);
  assert.equal(synced.peers[0].ok, true);
  assert.deepEqual(synced.peers[0].omitted, ["offline", "unknown"]);
  const conflict = prepareEdit(base, id, { profile: "desktop", layout: { columns: 6 } });
  const { copy, document: kept } = await saveEdit(client, conflict);
  assert.equal(kept.layouts[copy.id].desktop.columns, 6);
  assert.deepEqual(kept.layouts[copy.id].mobile, {});
  assert.deepEqual(kept.layouts.ops, doc.layouts.ops);
  const retry = await saveEdit(client, JSON.parse(JSON.stringify(conflict)));
  assert.deepEqual(retry.document, kept);
  const deleted = await saveEdit(client, prepareEdit(kept, id, { deleteConfirmed: true }));
  assert.equal(deleted.document.layouts.ops, undefined);
  const recovered = await saveEdit(client, prepareEdit(kept, id, { profile: "mobile", layout: { sizes: { sample: { height: 8 } } } }));
  assert.equal(recovered.document.layouts[recovered.copy.id].mobile.sizes.sample.height, 8);
  assert.equal(recovered.document.layouts.ops, undefined);
  const full = await client.request("/api/v1/dashboards", { method: "PUT", body: {
    revision: recovered.document.revision,
    dashboards: Array.from({ length: 50 }, (_, i) => ({ id: `item-${i}`, name: `Item ${i}`, visible: {} })),
  } });
  const edit = prepareEdit(full, "item-0", { name: "Mine" });
  const other = await saveEdit(client, prepareEdit(full, "item-0", { name: "Theirs" }));
  await assert.rejects(saveEdit(client, edit), /50 dashboards/);
  assert.deepEqual(await readWorkspace(client), other.document);
  await saveEdit(client, prepareEdit(other.document, "item-1", { deleteConfirmed: true }));
  const resumed = await saveEdit(client, edit);
  assert.equal(resumed.copy.id, edit.copyId);
  assert.equal(resumed.document.dashboards.length, 50);
  assert.equal(resumed.document.dashboards[0].name, "Theirs");
});
