// Exercise the extracted public client against disposable daemons. Lose only
// the receipt, after the real server has finished writing the response.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";
import { pathToFileURL } from "node:url";

const kit = pathToFileURL(join(process.env.ORQELLA_SHELL_KIT, "kit.js"));
const { createSession, HubError } = await import(kit);
const { buildAgent, machine } = await import(new URL("conformance/fleet.mjs", kit));
const { buildWorkshop, connectPairing, pairedDevices, revokePairing, saveBuildAgent,
  saveModuleSettings, setAudit, startPairing, themeAdmin } = await import(new URL("admin.js", kit));

async function client(t, fixture) {
  const proof = (await readFile(join(fixture.home, "data/bootstrap.token"), "utf8")).trim();
  const session = await fetch(fixture.origin + "/__orqella/bootstrap", {
    method: "POST", headers: { "X-Orqella": "1", "X-Orqella-Bootstrap": proof },
  });
  assert.equal(session.status, 200);
  const cookie = session.headers.get("set-cookie").split(";")[0];
  await session.body.cancel();
  const wire = (path, options = {}) => fetch(fixture.origin + path, {
    ...options, headers: { ...options.headers, "X-Orqella": "1", cookie },
  });
  const writes = [];
  let drop;
  const hub = createSession({
    host: { location: new URL(fixture.origin) },
    async transport(path, options) {
      if (options.method !== "GET") writes.push(path);
      const response = await wire(path, options);
      if (drop === path && options.method !== "GET" && response.ok) {
        await response.arrayBuffer();
        drop = undefined;
        throw new HubError("timeout", "Fixture lost the receipt");
      }
      return response;
    },
  });
  t.after(() => hub.close());
  assert.equal((await hub.connect()).phase, "authorized");
  return {
    hub,
    async read(path) {
      const response = await wire("/api/v1/" + path);
      assert.equal(response.status, 200, path);
      return response.json();
    },
    async lose(path, operation, code = "timeout") {
      const before = writes.length;
      drop = "/api/v1/" + path;
      await assert.rejects(operation(), { code });
      assert.equal(drop, undefined, `no successful commit at ${path}`);
      assert.equal((await hub.check()).phase, "authorized");
      assert.deepEqual(writes.slice(before), ["/api/v1/" + path], "no replay after session verification");
    },
  };
}

test("lost receipts: reconcile settings, paired devices and a reviewed job without replay", async t => {
  const peer = await machine(t, { machineId: "studio" });
  const fixture = await machine(t, { buildAgent });
  const { hub, read, lose } = await client(t, fixture);
  const info = await read("info");
  await lose("config/audit", () => setAudit(hub, !info.config.audit.enabled));
  assert.equal((await read("info")).config.audit.enabled, !info.config.audit.enabled);
  const themes = themeAdmin(hub);
  const catalog = await themes.catalog();
  const other = catalog.themes.find(theme => theme.id !== catalog.selected).id;
  await lose("config/theme", () => themes.select(catalog, other), "unconfirmed");
  assert.equal((await read("info")).config.theme, other);
  await assert.rejects(themes.select(catalog, catalog.selected), { status: 409 });
  const timeout = info.config.agent.timeout_secs === 60 ? 90 : 60;
  await lose("config/agent/checked", () => saveBuildAgent(hub, info.config.agent, { timeout_secs: timeout }));
  assert.equal((await read("info")).config.agent.timeout_secs, timeout);
  const studio = await client(t, peer);
  assert.deepEqual(await pairedDevices(hub), []);
  const { code } = await startPairing(studio.hub);
  await lose("pairing/connect", () => connectPairing(hub, { code, target_url: peer.origin }));
  const devices = await pairedDevices(hub);
  assert.deepEqual(devices.map(device => device.machine_id), ["studio"]);
  const target = hub.target("studio");
  const [module] = await target.modules();
  const edit = () => saveModuleSettings(target, module, { caption: "On studio" });
  await lose("nodes/studio/modules/sample/config/checked", edit);
  assert.equal((await studio.read("modules"))[0].config.caption, "On studio");
  assert.equal((await read("modules"))[0].config.caption, "Probe");
  await assert.rejects(edit(), { status: 409 });
  await lose("pairing/revoke", () => revokePairing(hub, info, devices[0]));
  assert.equal((await read("pairing")).devices[0].revoked, true);
  const builds = buildWorkshop(hub, "local");
  assert.deepEqual(await builds.list(), []);
  await lose("nodes/local/build/workshop", () => builds.start({ prompt: "Create a fixture", review: true }), "unconfirmed");
  const jobs = await builds.list();
  assert.equal(jobs.length, 1);
  assert.equal(jobs[0].progress.review, true);
  await fixture.restart();
  await assert.rejects(hub.request("/api/v1/info"), { status: 401 });
  assert.equal(hub.state.phase, "locked");
  const reopened = await client(t, fixture);
  assert.deepEqual((await reopened.read("nodes/local/build")).map(job => job.id), [jobs[0].id]);
  assert.equal((await reopened.read("pairing")).devices[0].revoked, true);
  assert.equal((await reopened.read("info")).config.theme, other);
});
