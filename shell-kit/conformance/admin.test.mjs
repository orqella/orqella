import assert from "node:assert/strict";
import { test } from "node:test";
import { connectPairing, directStatus, installOpenCode, revokePairing, saveBuildAgent, saveModuleSettings, setAudit } from "../admin.js";
import { execFileSync } from "node:child_process";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { moduleAdmin } from "../admin.js";
import { daemon, machine } from "./fleet.mjs";

const official = process.env.ORQELLA_OFFICIAL_PACKAGE;
async function openOfficial(t, hub) {
  const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage();
  page.setDefaultTimeout(6000);
  await hub.unlock(page, "/__orqella/recovery");
  await page.locator("#install summary").first().click();
  await page.locator('#install input[type="file"]').setInputFiles(official);
  await page.getByText("Approve and install").waitFor();
  const report = page.getByLabel(/I reviewed this unsigned report/);
  if (await report.count()) await report.check();
  page.once("dialog", dialog => dialog.accept());
  await page.getByText("Approve and install").click();
  const choose = page.locator("article", { hasText: "io.orqella.shell" }).getByText("Use on this client");
  await choose.waitFor();
  return { page, choose };
}

test("unconfirmed setup actions and unsupported module changes never fall back", async () => {
  const sent = [];
  const hub = { request: async path => { sent.push(path); return { ok: true }; } };
  await assert.rejects(installOpenCode(hub), { code: "unconfirmed" });
  await assert.rejects(setAudit(hub, false), { code: "unconfirmed" });
  await assert.rejects(revokePairing(hub, {}, { machine_id: "unknown" }), { code: "unsupported" });
  for (const target_url of ["https://user:pass@machine/", "https://machine/path", "http://machine"]) {
    await assert.rejects(connectPairing(hub, { target_url, transport: "tailnet", code: "sample" }), { code: "field" });
  }
  await assert.rejects(directStatus(hub, "unknown"), { code: "field" });
  assert.deepEqual(sent, ["/api/v1/setup/opencode", "/api/v1/config/audit"]);
  const target = { id: "peer", capabilities: async () => ({ node: "peer", state: "unknown" }) };
  const original = { id: "sample", remote_node: "peer", config_revision: "rev",
    config_schema: { fields: [{ key: "note", type: "text" }, { key: "future", type: "unknown" }] } };
  await assert.rejects(saveModuleSettings(target, original, { note: "test" }), { code: "unsupported" });
  await assert.rejects(saveModuleSettings(target, original, { future: "test" }), { code: "field" });
  await assert.rejects(saveModuleSettings({ id: "local" }, original, { note: "test" }), { code: "target" });
  const cancelled = new AbortController();
  cancelled.abort();
  await assert.rejects(saveModuleSettings(target, original, { note: "test" }, cancelled.signal), { name: "AbortError" });
});

test("lifecycle: old peers, changed signers and uncertain writes need individual review", async () => {
  const plan = { action: "update", id: "sample", source: "git:https://example.test/demo", version: "2.0.0",
    customized: false, source_changed: false, signer_changed: true, git_revision: "a".repeat(40),
    git_signer: `ed25519:${"b".repeat(64)}`, digest: "d".repeat(64), confirmation: "e".repeat(64),
    added_permissions: [], removed_permissions: [], pending_permissions: [], changed_files: [] };
  plan.publisher = { signed: true, trusted: true, fingerprint: plan.git_signer, public_key: "c".repeat(64) };
  const sent = [];
  let known = false;
  const admin = moduleAdmin({
    target: node => ({ capabilities: async () => known
      ? { node, state: "known", support: { features: ["modules.lifecycle.release-review"] } }
      : { node, state: "unknown" } }),
    async request(path, { body }) {
      assert.equal(path, "/api/v1/nodes/peer/modules/lifecycle");
      sent.push(body);
      if (body.preview) return { plan: structuredClone(plan) };
      throw Object.assign(new Error("lost response"), { code: "timeout" });
    },
  }, "peer");
  const request = { action: "update", id: "sample", allow_unsigned: true };
  await assert.rejects(admin.preview(request), { code: "unsupported" });
  await assert.rejects(admin.preview({ action: "remove", id: "sample" }), { code: "field" });
  assert.equal(sent.length, 0);
  known = true;
  await assert.rejects(admin.preview(request), { code: "invalid_response" });
  plan.publisher.fingerprint = plan.git_signer = `ml-dsa-65:${"b".repeat(64)}`;
  await assert.rejects(admin.preview(request), { code: "invalid_response" });
  plan.publisher.public_key = "c".repeat(3904);
  sent.length = 0;
  const controller = new AbortController();
  const review = await admin.preview(request, controller.signal);
  assert.equal(review.bulkEligible, false);
  controller.abort();
  await assert.rejects(review.apply(), { name: "AbortError" });
  plan.signer_changed = false;
  assert.ok((await admin.preview(request)).bulkEligible);
  plan.publisher.trusted = false;
  const individual = await admin.preview(request);
  assert.equal(individual.bulkEligible, false);
  await assert.rejects(individual.apply(), { code: "approval" });
  await assert.rejects(individual.apply({ approveOnce: "unsigned" }), { code: "approval" });
  assert.equal(sent.length, 3);
  request.id = "different";
  await assert.rejects(individual.apply({ approveOnce: individual.approval }), { code: "unconfirmed" });
  await assert.rejects(individual.apply({ approveOnce: individual.approval }), { code: "stale" });
  assert.equal(sent.length, 4);
  assert.equal(sent[3].id, "sample");
  assert.ok(sent.every(body => !("allow_unsigned" in body)));
});

test("official peer install: approve one verified Git release, rotate to unsigned and reset grants",
  { skip: !official, timeout: 45000 }, async t => {
    const peer = await machine(t);
    const hub = await machine(t, { peer });
    const source = join(hub.home, "review");
    await mkdir(source);
    await writeFile(join(source, "module.toml"), `schema=1
id="review"
name="Release review"
api_version="1"
entry="index.html"
version="1.0.0"
permissions=["storage","app.open"]
[[config.fields]]
key="caption"
label="Caption"
type="text"
default="original"
`);
    await writeFile(join(source, "index.html"), "<p>Release</p>");
    const env = { ...process.env, ORQELLA_HOME: hub.home, GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: join(hub.home, "gitconfig") };
    const git = (...args) => execFileSync("git", ["-c", "user.name=Fixture", "-c", "user.email=test@example.invalid", ...args],
      { cwd: source, env, stdio: "ignore" });
    git("init", "-b", "main");
    execFileSync(daemon, ["module", "sign", source], { env, stdio: "ignore" });
    const signature = JSON.parse(await readFile(join(source, "ORQELLA_SIGNATURE.json"), "utf8"));
    git("add", ".");
    git("commit", "-m", "release");
    const { page, choose } = await openOfficial(t, hub);
    await choose.click();
    await page.click("#nodeButton");
    await page.click('[data-node-id="peer"]');
    await page.locator('#nodeButton:not([aria-busy])').waitFor();
    await page.click("[data-view=settings]");
    await page.click(".module-install-advanced summary");
    await page.fill("#installPath", pathToFileURL(source).href);
    const endpoint = `${hub.origin}/api/v1/nodes/peer/modules`;
    const inventory = async () => (await (await page.request.get(endpoint)).json()).find(entry => entry.id === "review");
    async function review(selector, approve) {
      const pending = page.waitForEvent("dialog", { timeout: 6000 });
      const click = page.click(selector);
      const dialog = await pending;
      const text = dialog.message();
      await (approve ? dialog.accept() : dialog.dismiss());
      await click;
      return text;
    }
    const text = await review("#installButton", false);
    for (const field of ["unfamiliar publisher", "peer", signature.public_key, signature.fingerprint, signature.digest, "app.open"]) {
      assert.ok(text.includes(field), `Missing review field: ${field}`);
    }
    assert.equal(await inventory(), undefined);
    await review("#installButton", true);
    const update = '[data-git-update="review"]';
    await page.locator(update).waitFor();
    const installed = await inventory();
    assert.deepEqual(installed.granted_permissions, ["storage"]);
    assert.deepEqual(installed.pending_permissions, ["app.open"]);
    assert.equal(installed.git_signer, signature.fingerprint);
    const config = await page.request.post(endpoint + "/review/config/checked", {
      headers: { "X-Orqella": "1" }, data: { config_revision: installed.config_revision, changes: { caption: "saved" } },
    });
    assert.equal(config.status(), 200);
    git("rm", "ORQELLA_SIGNATURE.json");
    git("commit", "-m", "unsigned release");
    const changed = await review(update, true);
    assert.match(changed, /Git signer changed.*to unsigned/);
    assert.match(changed, /All grants reset/);
    await page.locator("p", { hasText: "Last Git release: unsigned" }).waitFor();
    const updated = await inventory();
    assert.deepEqual(updated.granted_permissions, []);
    assert.equal(updated.config.caption, "saved");
    assert.equal((await page.request.get(`${hub.origin}/api/v1/modules/review`)).status(), 404);
  });

test("paired hubs: explicit connection, denied probe after revocation, local route cleanup",
  { skip: !official, timeout: 45000 }, async t => {
    const source = await machine(t);
    const target = await machine(t);
    const { page, choose } = await openOfficial(t, source);
    const other = await page.context().browser().newPage();
    await target.unlock(other, "/__orqella/recovery");
    await other.locator("#install summary").first().waitFor();
    const post = (client, origin, path, data = {}) => client.request.post(origin + "/api/v1/" + path,
      { headers: { "X-Orqella": "1" }, data });
    const start = await (await post(other, target.origin, "pairing/start")).json();
    await choose.click();
    await page.click("[data-view=settings]");
    await page.click("#pairingPanel summary");
    const devices = page.locator("#pairedDevices");
    await devices.getByText("No active pairings", { exact: false }).waitFor();
    await page.fill("#pairTargetUrl", target.origin);
    await page.fill("#pairCodeInput", start.code);
    await page.click("#pairConnect");
    await devices.getByText(start.machine_id, { exact: false }).waitFor();
    assert.equal(await page.inputValue("#pairCodeInput"), "");
    const route = `nodes/${start.machine_id}/probe`;
    const probe = async () => (await (await post(page, source.origin, route)).json()).find(n => n.id === start.machine_id);
    assert.equal((await probe()).online, true);
    const { devices: reverse } = await (await other.request.get(target.origin + "/api/v1/pairing")).json();
    assert.equal(reverse.length, 1);
    const remove = () => execFileSync(daemon, ["machines", "remove", reverse[0].machine_id],
      { env: { ...process.env, HOME: target.home, ORQELLA_HOME: target.home }, stdio: "pipe" });
    assert.match(remove().toString(), /^removed/);
    assert.throws(remove, error => error.stderr.toString().includes("no active pairing"));
    const denied = await probe();
    assert.equal(denied.access_denied, true);
    assert.equal(denied.wake, false);
    page.once("dialog", dialog => dialog.dismiss());
    await devices.getByText("Revoke pairing").click();
    page.once("dialog", dialog => dialog.accept());
    await devices.getByText("Revoke pairing").click();
    await devices.getByText("No active pairings", { exact: false }).waitFor();
    assert.equal((await post(page, source.origin, route)).status(), 404);
  });

test("empty hub: selecting a dashboard does not configure the machine; dismissal is global",
  { skip: !official, timeout: 45000 }, async t => {
    const hub = await machine(t, { fresh: true });
    const { page, choose } = await openOfficial(t, hub);
    const info = async () => (await page.request.get(hub.origin + "/api/v1/info")).json();
    const before = await info();
    assert.equal(before.config.agent.command, "");
    assert.equal(before.agent_available, false);
    assert.equal(before.config.tailnet.enabled, false);
    assert.deepEqual(await (await page.request.get(hub.origin + "/api/v1/modules")).json(), []);
    const writes = [];
    page.on("request", req => {
      const path = new URL(req.url()).pathname;
      if (req.method() === "POST" && /^\/api\/v1\/(config|onboarding|setup|tailnet)\//.test(path)) writes.push(path);
    });
    await choose.click();
    await page.locator("#onboarding").waitFor();
    assert.equal((await info()).onboarding.completed, false);
    assert.deepEqual(writes, []);
    await page.click("#finishOnboarding");
    await page.locator("#onboarding").waitFor({ state: "hidden" });
    assert.deepEqual(writes, ["/api/v1/onboarding/complete"]);
    const other = await page.context().browser().newPage();
    await hub.unlock(other, "/__orqella/recovery");
    await other.locator("#install summary").first().waitFor();
    const second = await (await other.request.get(hub.origin + "/api/v1/info")).json();
    assert.equal(second.onboarding.completed, true);
    assert.deepEqual(second.config.agent, before.config.agent);
    assert.equal(second.config.machine_id, before.config.machine_id);
    assert.equal(second.config.tailnet.enabled, false);
    await page.click("[data-view=settings]");
    await page.click("#auditToggle");
    await page.locator("#auditToggle:enabled").waitFor();
    assert.equal((await info()).config.audit.enabled, !before.config.audit.enabled);
  });

test("generated settings: validation, sparse edits, reset and conflict across a real peer",
  { skip: !official, timeout: 45000 }, async t => {
    const peer = await machine(t);
    const hub = await machine(t, { peer });
    const { page, choose } = await openOfficial(t, hub);
    const inventory = async node => (await (await page.request.get(`${hub.origin}/api/v1/nodes/${node}/modules`)).json())[0];
    const local = await inventory("local");
    const original = await inventory("peer");
    const path = "/api/v1/nodes/peer/modules/sample/config/checked";
    const post = (config_revision, changes) => page.request.post(hub.origin + path, {
      headers: { "X-Orqella": "1" }, data: { config_revision, changes },
    });
    assert.equal((await post(local.config_revision, { compact: false })).status(), 409);
    for (const changes of [{ scale: -1 }, { scale: 5 }, { unit: "invalid" }, { compact: 1 }, { future: 7 }]) {
      assert.equal((await post(original.config_revision, changes)).status(), 400);
    }
    const writes = [];
    page.on("request", req => { if (req.url().endsWith(path)) writes.push(req.postDataJSON()); });
    await choose.click();
    await page.click("#nodeButton");
    await page.click('[data-node-id="peer"]');
    await page.locator('#nodeButton:not([aria-busy])').waitFor();
    await page.click("[data-view=settings]");
    await page.click("[data-settings-tab=modules]");
    const field = name => page.locator(`[data-config-field="${name}"]`);
    const save = () => page.locator("[data-config-form] [type=submit]").click();
    const status = text => page.locator("[data-config-status]", { hasText: text }).waitFor();
    await field("scale").fill("");
    await save();
    await status("Invalid value");
    assert.deepEqual(writes, []);
    await field("scale").fill("0");
    await field("compact").uncheck();
    await save();
    await status("Saved");
    assert.deepEqual(writes, [{ config_revision: original.config_revision, changes: { scale: 0, compact: false } }]);
    const updated = await inventory("peer");
    assert.deepEqual(updated.config, { ...original.config, scale: 0, compact: false });
    assert.deepEqual((await inventory("local")).config, local.config);
    await page.click("[data-reset-config]");
    await save();
    await page.waitForFunction(() => document.querySelector("[data-config-form]").inert === false);
    const reset = await inventory("peer");
    assert.deepEqual(reset.config, original.config);
    assert.equal((await post(reset.config_revision, { unit: "other" })).status(), 200);
    await field("caption").fill("Draft");
    await save();
    await status("Refresh and review");
    assert.equal(await field("caption").inputValue(), "Draft");
    assert.equal((await inventory("peer")).config.unit, "other");
    assert.equal(writes.length, 3);
  });

test("Build settings: opaque credentials, stale edits and explicit replacement in the packaged UI",
  { skip: !official && "requires a packaged official UI", timeout: 45000 }, async t => {
    const hub = await machine(t);
    const { page, choose } = await openOfficial(t, hub);
    const read = async () => (await (await page.request.get(hub.origin + "/api/v1/info")).json()).config.agent;
    const writes = [];
    const client = {
      async request(path, { method, body }) {
        writes.push(path);
        const response = await page.request.fetch(hub.origin + path, {
          method, data: body, headers: { "X-Orqella": "1" },
        });
        if (!response.ok()) throw Object.assign(new Error(await response.text()), { status: response.status() });
        return response.json();
      },
    };
    const original = await read();
    const { agent } = await saveBuildAgent(client, original, {
      command: "test-missing-cli", preset: "custom", env: { EXAMPLE: "fake-key" },
      args: ["--token", "fake-token", "", "--secret=fake-secret"], viewer: { kind: "none", title: "Keep" },
    });
    assert.ok(!JSON.stringify(agent).includes("fake-"));
    await assert.rejects(saveBuildAgent(client, agent, { command: "other" }), { code: "credentials" });
    await assert.rejects(saveBuildAgent(client, {}, { command: "other" }), { code: "unsupported" });
    assert.deepEqual(writes, ["/api/v1/config/agent/checked"]);
    const edits = [];
    page.on("request", req => {
      if (req.url().endsWith("/config/agent/checked")) edits.push(req.postDataJSON());
    });
    await choose.click();
    await page.click("[data-view=settings]");
    await page.click("[data-settings-tab=agents]");
    await page.fill("#agentTimeout", "23");
    await page.click("#saveAgent");
    const status = text => page.locator("#agentSaveStatus", { hasText: text }).waitFor();
    await status("Command not found");
    assert.deepEqual(edits, [{ revision: agent.revision, changes: { timeout_secs: 23 } }]);
    const changed = await read();
    assert.deepEqual(changed.viewer, agent.viewer);
    assert.deepEqual(changed.args, agent.args);
    assert.deepEqual(changed.env, agent.env);
    await page.selectOption("#agentPreset", "codex");
    await page.click("#saveAgent");
    await status("Replace or remove");
    assert.equal(edits.length, 1);
    await page.click("#usePresetArgs");
    await page.fill("#agentEnv", "");
    await page.fill("#agentCommand", "second-test-cli");
    await page.click("#saveAgent");
    await status("Command not found");
    const replacement = await read();
    assert.equal(replacement.command, "second-test-cli");
    assert.deepEqual(replacement.env, {});
    assert.ok(!replacement.args.join("").includes("[redacted]"));
    await saveBuildAgent(client, replacement, { timeout_secs: 11 });
    await page.fill("#agentTimeout", "29");
    await page.click("#saveAgent");
    await status("Refresh and review");
    assert.equal(await page.locator("#agentTimeout").inputValue(), "29");
    assert.equal((await read()).timeout_secs, 11);
    assert.equal(await page.locator("#saveAgent").isDisabled(), true);
  });
