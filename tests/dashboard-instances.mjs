// Exercise the Core broker directly from a trusted dashboard. The module
// frame's own cancellation must not be what keeps an export result private.
import assert from "node:assert/strict";
import { stat, writeFile } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { machine } from "../shell-kit/conformance/fleet.mjs";

const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");

test("withdrawing a local or peer source grant interrupts an accepted instance read", { timeout: 45000 }, async t => {
  const source = ["instances.read", "instances.query"];
  const destination = ["backend", "instances.export:count.v1"];
  const options = { instances: "operations", permissions: [...source, ...destination, "instances.export:increment.v1"] };
  const peer = await machine(t, { ...options, machineId: "studio" });
  const hub = await machine(t, { ...options, machineId: "hub", routes: [peer.routeAs("studio")] });
  for (const fixture of [hub, peer]) {
    await fixture.stop();
    await writeFile(join(fixture.home, "data/modules/sample/counter.cjs"), `
      require("node:http").createServer((req, res) => {
        if (req.headers["x-orqella-module-token"] !== process.env.ORQELLA_MODULE_TOKEN)
          return res.writeHead(401).end();
        if (req.url === "/health") return res.end("ok");
        if (req.method !== "POST" || req.url !== "/api/instances/count.v1") return res.writeHead(404).end();
        require("node:fs").writeFileSync(${JSON.stringify(join(fixture.home, "accepted"))}, "1");
        // Hold the request open. Only cancellation can complete it before
        // the export timeout, which would instead return a gateway error.
      }).listen(Number(process.env.ORQELLA_MODULE_PORT), "127.0.0.1");`);
    await fixture.restart();
  }
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage();
  await hub.unlock(page, "/?module=sample");
  await page.locator('[data-module="sample"]').first().waitFor();
  const grant = (node, permissions) => page.evaluate(async ({ node, permissions }) => {
    const path = `/api/v1/nodes/${node}/modules`;
    const [sample] = await OrqellaApi.request(path);
    const result = await OrqellaApi.request(`${path}/sample/permissions/reviewed`, { method: "POST",
      body: { permissions, permission_revision: sample.permission_revision, sandbox_acknowledged: true } });
    if (result.sidecar_error) throw Error("Fixture sidecar failed");
  }, { node, permissions });
  for (const [node, target, receiver] of [["local", "studio", peer], ["studio", "local", hub]]) {
    await grant(node, source);
    await grant(target, destination);
    const pending = page.evaluate(async ({ node, target }) => {
      const [m] = await OrqellaApi.request(`/api/v1/nodes/${node}/modules`);
      const call = extra => OrqellaApi.request("/api/v1/instances", { method: "POST",
        body: { node, module: m.id, instance: m.instance_id, grants: m.grant_ids, ...extra } });
      const { members } = await call({ action: "list" });
      const { revision } = members.find(m => m.node === target);
      try { return await call({ action: "query", target, revision, operation: "count.v1" }); }
      catch (error) { return error.status; }
    }, { node, target });
    const deadline = Date.now() + 5000;
    while (!await stat(join(receiver.home, "accepted")).catch(() => null)) {
      assert.ok(Date.now() < deadline, "Destination did not receive the query");
      await delay(40);
    }
    await grant(node, ["instances.read"]);
    assert.equal(await pending, 403);
  }
});
