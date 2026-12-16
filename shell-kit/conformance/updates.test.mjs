import assert from "node:assert/strict";
import { test } from "node:test";
import { once } from "node:events";
import { createServer } from "node:http";
import { join } from "node:path";
import { readFile } from "node:fs/promises";
import { machine } from "./fleet.mjs";
import { updateAdmin } from "../admin.js";

const marker = { "X-Orqella": "1" };
const info = { platform: { features: ["updates.reviewed"] } };
const release = {
  ok: true, signed: true, available: true, machine_id: "machine", review: "a".repeat(64),
  manifest_sha256: "b".repeat(64), current: "1.0.0", latest: "1.1.0",
  sha256: "c".repeat(64), signer: "d".repeat(64), repository: "example/daemon", asset: "archive.zip",
};

test("daemon updates: reject unsigned, stale, foreign and repeated approvals; reconnect without replay", async () => {
  const writes = [], controller = new AbortController();
  let check = { ...release, signed: false }, statusReads = 0, reconnects = 0;
  const hub = {
    async request(path, { body } = {}) {
      if (path.endsWith("/check/local")) return check;
      if (path.endsWith("/status")) {
        if (++statusReads === 1) throw new Error("restarting");
        return { review: release.review, version: release.latest, status: "succeeded", sha256: release.sha256 };
      }
      writes.push([path, body]);
      throw new Error("response lost");
    },
  };
  const admin = updateAdmin(hub, "daemon", info);
  await assert.rejects(updateAdmin(hub, "daemon", {}).check("local"), { code: "unsupported" });
  await assert.rejects(admin.check("local"), { code: "unsupported" });
  check = release;
  const item = await admin.check("local");
  assert.ok(Object.isFrozen(item));
  await assert.rejects(admin.apply({ ...item, latest: "2.0.0" }), { code: "review" });
  await assert.rejects(updateAdmin(hub, "daemon", info).apply(item), { code: "review" });
  await assert.rejects(admin.applyFleet([item, item]), { code: "review" });
  controller.abort();
  await assert.rejects(admin.apply(item, controller.signal), { name: "AbortError" });
  assert.equal((await admin.apply(item)).action, "unconfirmed");
  await assert.rejects(admin.apply(item), { code: "review" });
  const completed = await admin.wait(item, { onReconnect: () => reconnects++ });
  assert.equal(completed.status, "succeeded");
  assert.equal(reconnects, 1);
  assert.deepEqual(writes, [["/api/v1/update/reviewed/local", { review: release.review }]]);
  hub.request = async () => ({ status: "succeeded", review: "f".repeat(64), version: release.latest, sha256: release.sha256 });
  await assert.rejects(admin.wait(item, { timeoutMs: 25 }), { code: "unconfirmed" });
});

async function install(target, page, id) {
  const api = `${target.origin}/api/v1/shell`;
  await target.unlock(page, "/__orqella/recovery");
  await page.locator("#install").waitFor();
  const inventory = async () => (await page.request.get(`${api}/products`)).json();
  const change = async (revision, change) => {
    const response = await page.request.post(`${api}/products`, { headers: marker, data: { revision, change } });
    assert.equal(response.status(), 200);
    return response.json();
  };
  target.shell("init", "starter", "--id", id, "--name", id);
  target.shell("pack", "starter");
  const data = await readFile(join(target.home, "starter/dist/orqella-shell-0.1.0.tar.gz"));
  const review = await (await page.request.post(`${api}/package`, { headers: marker, data })).json();
  const confirmed = await page.request.post(`${api}/package`, {
    headers: { ...marker, "X-Orqella-Approve": review.digest, "X-Orqella-Revision": (await inventory()).revision }, data,
  });
  assert.equal(confirmed.status(), 200);
  const { revision, products } = await inventory();
  const selected = await change(revision, { action: "select", key: products[0].key });
  const status = JSON.parse(target.shell("status"));
  assert.equal(status.default, selected.default);
  assert.equal(status.config.blocked, "unsigned_local");
  assert.equal(status.config.auto_apply, false);
  assert.deepEqual(status, await (await page.request.get(`${api}/status`)).json());
  return selected;
}

test("fleet respects independent defaults and never applies through a legacy peer", { timeout: 60000 }, async t => {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  let oldWrites = 0;
  const old = createServer((req, res) => {
    if (req.method !== "GET") oldWrites++;
    if (req.url.endsWith("/capabilities")) res.statusCode = 404;
    res.end(JSON.stringify({ active: { version: "0.1.0" } }));
  });
  old.listen(0, "127.0.0.1");
  await once(old, "listening");
  t.after(() => old.close());
  const calls = [];
  let peerApi = "1.1";
  let stallStatus = false;
  const reviewed = createServer(async (req, res) => {
    const reply = data => res.end(JSON.stringify(data));
    if (req.url.endsWith("/capabilities")) return reply({ api: peerApi, sdk: 1, broker: 1, dashboard_document: 3,
      features: ["updates.reviewed", "updates.reviewed", "private"], private: "not projected" });
    if (stallStatus && req.url.endsWith("/status")) {
      res.write('{"active":');
      return;
    }
    if (req.url.endsWith("/check")) return reply({ ...release, installation: "e".repeat(64), product: "example.ui",
      below_previous_high: "2.0.0" });
    if (req.method !== "POST") return reply({});
    let raw = "";
    for await (const chunk of req) raw += chunk;
    const body = JSON.parse(raw);
    calls.push([req.url, body]);
    if (req.url === "/api/v1/peer/update/reviewed") return reply({ ok: true, action: "accepted", review: body.review });
    if (body.review !== release.review) return reply({ ok: true, action: "skipped", reason: "review_changed" });
    return reply({ ok: true, action: "installed", review: body.review, shell: { version: release.latest, product: { id: "example.ui" } } });
  });
  reviewed.listen(0, "127.0.0.1");
  await once(reviewed, "listening");
  t.after(() => reviewed.close());
  const peer = await machine(t);
  const hub = await machine(t, { peer: { route: `${peer.route}
[[peers]]
id = "reviewed"
name = "Reviewed"
transport = "direct"
url = "http://127.0.0.1:${reviewed.address().port}"
token = "fixture"
[[peers]]
id = "old"
name = "Legacy"
transport = "direct"
url = "http://127.0.0.1:${old.address().port}"
token = "fixture"` } });
  const browser = await chromium.launch({ headless: true, executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage();
  const beforePeer = await install(peer, await browser.newPage(), "org.example.one");
  const beforeHub = await install(hub, page, "org.example.two");
  const api = `${hub.origin}/api/v1/shell`;
  const statuses = await (await page.request.get(`${api}/peer-status`, { headers: marker })).json();
  const report = statuses.find(p => p.id === "peer").result;
  assert.equal(report.product.id, "org.example.one");
  assert.equal(report.active.path, null);
  assert.equal(report.config.repository, null);
  const client = {
    async request(path, { method = "GET", body } = {}) {
      const reply = await page.request.fetch(hub.origin + path, { method, headers: marker, data: body });
      assert.equal(reply.status(), 200);
      return reply.json();
    },
  };
  const platform = await client.request("/api/v1/info");
  const shells = updateAdmin(client, "shell", platform);
  const checks = await shells.checkFleet(["local", "peer", "old", "reviewed"]);
  assert.deepEqual(checks.map(c => c.reason), ["unsigned_local", "unsigned_local", "unsupported", undefined]);
  assert.equal(checks[3].belowPreviousHigh, "2.0.0");
  const installed = await shells.applyFleet(checks.filter(c => c.available));
  assert.deepEqual(installed, [{ node: "reviewed", action: "installed", ok: true, version: release.latest }]);
  const daemons = updateAdmin(client, "daemon", platform);
  const queued = await daemons.apply(await daemons.check("reviewed"));
  assert.equal(queued.action, "accepted");
  assert.deepEqual(calls, ["shell", "update"].map(kind => [`/api/v1/peer/${kind}/reviewed`, { review: release.review }]));
  const apply = async suffix => (await page.request.post(`${api}/reviewed${suffix}`, { headers: marker,
    data: suffix ? { review: release.review } : { targets: ["local", "old", "peer", "reviewed"].map(node => ({ node, review: "f".repeat(64) })) } })).json();
  for (const path of ["apply", "reviewed", "reviewed/peer"]) {
    assert.equal((await page.request.post(`${api}/${path}`, { headers: marker, data: {} })).status(), 422);
  }
  const result = await apply("");
  assert.equal(result.local.reason, "unsigned_local");
  assert.equal(result.peers.find(p => p.id === "peer").reason, "unsigned_local");
  assert.equal(result.peers.find(p => p.id === "old").reason, "unsupported_peer");
  assert.equal(result.peers.find(p => p.id === "reviewed").reason, "review_changed");
  assert.equal(oldWrites, 0);
  const capabilities = () => page.request.get(`${hub.origin}/api/v1/nodes/reviewed/capabilities`, { headers: marker });
  peerApi = "2.0";
  assert.deepEqual((await (await capabilities()).json()).support.features, []);
  assert.equal((await apply("/reviewed")).reason, "unsupported_peer");
  peerApi = "1.1.1";
  assert.equal((await (await capabilities()).json()).code, "invalid_target_response");
  assert.equal((await apply("/reviewed")).action, "failed");
  peerApi = "1.1";
  assert.deepEqual((await (await capabilities()).json()).support, {
    api: "1.1", sdk: 1, broker: 1, dashboard_document: 3, features: ["updates.reviewed"],
  });
  stallStatus = true;
  const partial = await shells.peers();
  assert.equal(partial.find(p => p.id === "reviewed").ok, false);
  assert.equal(partial.find(p => p.id === "peer").result.product.id, "org.example.one");
  assert.equal(calls.length, 3);
  assert.deepEqual(JSON.parse(peer.shell("list")).revision, beforePeer.revision);
  assert.deepEqual(JSON.parse(hub.shell("list")).revision, beforeHub.revision);
  await peer.stop();
  assert.equal((await apply("/peer")).action, "failed");
  assert.equal(JSON.parse(hub.shell("list")).revision, beforeHub.revision);
});
