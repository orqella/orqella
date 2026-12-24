// Each optional workflow gets fresh machines and its own browser profile.
// The candidate's navigation file selects controls, never the expected result.
import assert from "node:assert/strict";
import { once } from "node:events";
import { createServer } from "node:http";
import { buildAgent, catalogFixture, machine } from "./fleet.mjs";
import { trafficRecorder } from "./traffic.mjs";

const headers = { "X-Orqella": "1" };
const recovery = "/__orqella/recovery";
const offline = { indexUrl: "http://127.0.0.1:1/index.json" };

async function appFixture(t) {
  const requests = [];
  const server = createServer((req, res) => {
    const path = req.url;
    requests.push([path, req.headers.cookie ?? ""]);
    if (path === "/pair") res.setHeader("Set-Cookie", "fixture=ok; Path=/; HttpOnly; SameSite=None; Secure; Partitioned");
    res.writeHead(200, { "Content-Type": "text/html" });
    res.end(path === "/destination" ? "<p>Fixture application</p>" : "<p>Pair</p>");
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => { server.closeAllConnections(); server.close(); });
  return { port: server.address().port, requests };
}

async function json(page, hub, path, data) {
  const response = await page.request.fetch(`${hub.origin}/api/v1/${path}`, {
    headers, method: data ? "POST" : "GET", data, timeout: 8000, maxRedirects: 0,
  });
  assert.ok(response.ok());
  return response.json();
}

async function seedCatalog(read, publish) {
  await publish("1.0.0");
  for (const node of ["local", "peer"]) {
    const path = `nodes/${node}/modules/lifecycle`;
    const action = { action: "install", index_id: "widget", index_version: "1.0.0" };
    const { plan } = await read(path, { ...action, preview: true });
    assert.equal(plan.id, "widget");
    const result = await read(path, { ...action, confirmation: plan.confirmation });
    assert.equal(result.module.version, "1.0.0");
  }
  await publish("2.0.0");
}

export async function exercise({ browser, name, path, manifest, driver, scenario, navigate, simulate, simulation }) {
  const cleanups = [], audits = [];
  const t = { after: fn => cleanups.push(fn) };
  const test = (id, run) => scenario(`${name}.${id}`, run);
  let page, hub, peer, application, generation, failed = false;
  const read = (path, body) => json(page, hub, path, body);
  const find = async (id, node = "local") => (await read(`nodes/${node}/modules`)).find(m => m.id === id);
  const steps = key => navigate(page, driver[key]);
  const receipt = (path, method = "POST") => page.waitForResponse(r =>
    r.url() === hub.origin + "/api/v1/" + path && r.request().method() === method && r.ok());
  const act = async (key, path, method) => {
    // A product may use an inline review or a native confirm for the
    // fixture's exact permission and disable actions.
    const accept = dialog => dialog.type() === "confirm" ? dialog.accept() : dialog.dismiss();
    if (["administrationGrant", "administrationDisable"].includes(key)) page.once("dialog", accept);
    try {
      const [response] = await Promise.all([receipt(path, method), steps(key)]);
      return response;
    } finally { page.off("dialog", accept); }
  };
  try {
    await test("start", async () => {
      const catalog = name === "fleet" ? await catalogFixture(t) : null;
      if (name === "apps") application = await appFixture(t);
      peer = catalog?.peer ?? await machine(t, { ...offline, version: "2.0.0", machineId:"peer" });
      hub = await machine(t, {
        ...offline, peer, indexUrl: catalog?.indexUrl ?? offline.indexUrl,
        permissions: ["administration", "apps"].includes(name) ? ["app.open"] : [],
        buildAgent: name === "build" ? buildAgent : undefined, apps: application?.port,
      });
      const review = JSON.parse(hub.shell("install", path, "--activate"));
      assert.deepEqual(review.manifest, manifest);
      hub.shell("install", path, "--activate", "--approve", review.digest,
        ...manifest.connect_report ? ["--reviewed-connect", manifest.connect_report.tree_sha256] : []);
      generation = JSON.parse(hub.shell("list")).products[0].releases[0].generation;
      page = await browser.newPage();
      t.after(() => page.close());
      page.setDefaultTimeout(10000);
      if (simulation) await simulate(page, simulation);
      await hub.unlock(page, recovery);
      await page.locator("#install").waitFor();
      if (catalog) await seedCatalog(read, catalog.publish);
      if (application) {
        const { permission_revision } = await find("sample");
        await read("nodes/local/modules/sample/permissions/reviewed", { permission_revision, permissions: ["app.open"] });
      }
      const record = await trafficRecorder({ after: fn => audits.push(fn) }, "browser", ["launch.product", "hub.info"]);
      page.on("pageerror", () => { failed = true; });
      page.on("request", request => {
        const url = new URL(request.url());
        if (url.origin === hub.origin) record(url, request.method(), request.headers());
      });
      await page.addInitScript(() => {
        window.addEventListener("orqella:shell-ready", () => { window.__probeReady = true; });
      });
      await page.goto(hub.origin + (application && !driver.modules ? "/?module=sample" : "/"));
      await page.waitForFunction(id => window.__probeReady && window.OrqellaShell?.generation === id, generation);
    });

    if (name === "apps") {
      await test("handoff", async () => {
        await steps("modules");
        const module = page.frameLocator("iframe:visible").getByText("local:page:sample:1.0.0", { exact: true });
        // Chromium can evict the response body as the login frame closes.
        // Observe the one real POST before handing its unchanged reply back
        // to the page. A handoff ID is single-use: never replay the request.
        const deliveries = [];
        await page.route(`${hub.origin}/api/v1/apps/handoff`, async route => {
          try {
            const response = await route.fetch({ maxRedirects: 0 });
            deliveries.push((await response.json()).delivered);
            await route.fulfill({ response });
          } catch {
            await route.abort();
          }
        });
        await Promise.all([receipt("apps/handoff"), module.evaluate(() => {
          void orqella.call("app.open", { mount: "demo", handoff: "/pair", path: "/destination" }).catch(() => {});
        })]);
        assert.deepEqual(deliveries, [true]);
        await page.frameLocator('iframe[src*="demo.orqella.localhost"]:visible').getByText("Fixture application").waitFor();
        if (simulation) await page.waitForFunction(() => window.probeAppCount() === 1);
        assert.deepEqual(application.requests, [["/pair", ""], ["/destination", "fixture=ok"]]);
      });
      await test("return", async () => {
        if (simulation === "android" || simulation === "ios") await page.evaluate(() => window.probeCloseApp());
        else await page.goBack();
        await steps("appsReturn");
        await page.frameLocator("iframe:visible").getByText("local:page:sample:1.0.0", { exact: true }).waitFor();
        if (simulation) assert.equal(await page.evaluate(() => window.probeAppCount()), 0);
        assert.equal(application.requests.length, 2);
      });
    } else if (name === "workspace") {
      let id;
      await test("create", async () => {
        await act("workspace", "dashboards", "PUT");
        const created = (await read("dashboards")).dashboards.filter(item => item.name === "Fixture board");
        assert.equal(created.length, 1);
        id = created[0].id;
        await act("workspaceCard", "dashboards", "PUT");
        assert.equal((await read("dashboards")).dashboards.find(d => d.id === id).visible.sample, true);
      });
      await test("sync", async () => {
        const base = `dashboards/${encodeURIComponent(id)}`;
        if (driver.workspaceCopy) {
          const preview = await act("workspaceSync", `${base}/copy`);
          const result = await preview.json();
          assert.equal(result.preview, true);
          assert.equal(result.destination, "peer");
          const applied = await act("workspaceCopy", `${base}/copy`);
          assert.deepEqual(applied.request().postDataJSON().action, { create:{review:result.review} });
          assert.equal((await applied.json()).preview, false);
        } else await act("workspaceSync", `${base}/sync`);
        const destination = await browser.newPage();
        t.after(() => destination.close());
        destination.setDefaultTimeout(8000);
        await peer.unlock(destination, recovery);
        await destination.locator("#install").waitFor();
        const copy = (await json(destination, peer, "dashboards")).dashboards.find(d => d.id === id);
        assert.equal(copy.name, "Fixture board");
        assert.equal(copy.visible.sample, true);
      });
    } else if (name === "administration") {
      await test("settings", async () => {
        await act("administration", "nodes/local/modules/sample/config/checked");
        assert.equal((await find("sample")).config.caption, "Fixture caption");
        assert.equal((await find("sample", "peer")).config.caption, "Probe");
      });
      await test("permissions", async () => {
        assert.deepEqual((await find("sample")).granted_permissions, []);
        await act("administrationGrant", "nodes/local/modules/sample/permissions/reviewed");
        assert.deepEqual((await find("sample")).granted_permissions, ["app.open"]);
      });
      await test("disable", async () => {
        await act("administrationDisable", "nodes/local/modules/sample/disable");
        assert.equal((await find("sample")).enabled, false);
        assert.equal((await find("sample", "peer")).enabled, true);
      });
    } else if (name === "build") {
      const workshop = "nodes/local/build/workshop";
      let digest, id;
      await test("review", async () => {
        const started = await act("build", workshop);
        assert.equal(started.request().postDataJSON().review, true);
        const [comparison] = await Promise.all([page.waitForResponse(r =>
          r.url().startsWith(hub.origin + "/api/v1/nodes/local/build/") && r.url().endsWith("/changes") && r.ok()),
        steps("buildReview")]);
        const result = await comparison.json();
        digest = result.digest;
        assert.match(digest, /^[0-9a-f]{64}$/);
        assert.equal(result.manifest.id, "fixture");
        const jobs = await read("nodes/local/build");
        assert.equal(jobs.length, 1);
        assert.equal(jobs[0].status, "review");
        id = jobs[0].id;
        assert.equal(await find("fixture"), undefined);
      });
      await test("apply", async () => {
        page.once("dialog", dialog => dialog.accept());
        const applied = await act("buildApply", workshop);
        assert.deepEqual(applied.request().postDataJSON(), { action: "apply", id, digest });
        assert.deepEqual((await find("fixture")).pending_permissions, ["app.open"]);
        assert.equal(await find("fixture", "peer"), undefined);
      });
    } else if (name === "fleet") {
      await test("review", async () => {
        const reviewed = new Map();
        page.on("response", response => {
          const match = new URL(response.url()).pathname.match(/^\/api\/v1\/nodes\/(local|peer)\/modules\/lifecycle$/);
          if (!match || !response.ok() || !response.url().startsWith(hub.origin + "/")) return;
          const data = response.request().postDataJSON();
          if (data.action === "update" && data.id === "widget" && data.preview) {
            reviewed.set(match[1], response.json().then(r => r.plan.confirmation, () => null));
          }
        });
        page.once("dialog", dialog => dialog.accept());
        const replies = await Promise.all(["local", "peer"].map(node => page.waitForResponse(r =>
          r.url() === `${hub.origin}/api/v1/nodes/${node}/modules/lifecycle` && r.ok() &&
          !!r.request().postDataJSON().confirmation)).concat(steps("fleet")));
        for (const [i, node] of ["local", "peer"].entries()) {
          assert.equal(replies[i].request().postDataJSON().confirmation, await reviewed.get(node));
          const installed = await find("widget", node);
          assert.equal(installed.version, "2.0.0");
          assert.deepEqual(installed.granted_permissions, ["storage"]);
        }
      });
    } else assert.fail();
    await test("traffic", async () => {
      assert.equal(await page.evaluate(() => window.OrqellaShell?.generation), generation);
      assert.equal(failed, false);
      for (const audit of audits) audit();
    });
  } finally {
    const errors = [];
    for (const close of cleanups.reverse()) {
      try { await close(); } catch { errors.push("cleanup"); }
    }
    assert.equal(errors.length, 0);
  }
}
