import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { test } from "node:test";
import { daemon, installProducts, machine } from "./fleet.mjs";

// Optional integration run against public product checkouts. Never install a
// working tree (it might contain user data), or start a real VM or SSH client.
const products = process.env.ORQELLA_TEST_MODULES;
const fixtures = JSON.parse(await readFile(new URL("products.json", import.meta.url)));
const guest = String.raw`
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import base64, hashlib, json, os, struct

class Guest(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *args): pass
    def do_GET(self):
        if self.headers.get("X-Orqella-Module-Token") != os.environ["ORQELLA_MODULE_TOKEN"]:
            return self.send_error(403)
        if self.headers.get("Upgrade", "").lower() != "websocket":
            replies = {"/api/status": {"ready": True}, "/api/vms": {"vms": [
                {"name": "fixture", "running": True, "ssh_command": "simulated"}]}}
            self.send_response(200)
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(json.dumps(replies.get(self.path, {})).encode())
            return
        key = self.headers["Sec-WebSocket-Key"] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
        self.send_response(101)
        self.send_header("Upgrade", "websocket")
        self.send_header("Connection", "Upgrade")
        self.send_header("Sec-WebSocket-Accept", base64.b64encode(hashlib.sha1(key.encode()).digest()).decode())
        self.end_headers()
        def send(data):
            self.wfile.write(bytes([130, len(data)]) + data)
        def receive():
            head = self.rfile.read(2)
            if len(head) != 2 or head[0] & 15 == 8: return b""
            length = head[1] & 127
            if length > 125: return b""
            mask = self.rfile.read(4)
            return bytes(b ^ mask[i % 4] for i, b in enumerate(self.rfile.read(length)))
        if self.path == "/ws/terminal?name=fixture":
            send(b"guest ready")
            while data := receive(): send(data)
        if self.path == "/ws/console?name=fixture":
            # Minimal RFB 3.8 negotiation and a 16x16 framebuffer.
            send(b"RFB 003.008\n")
            if receive() != b"RFB 003.008\n": return
            send(bytes([1, 1]))
            if receive() != b"\x01": return
            send(bytes(4))
            if not receive(): return
            send(struct.pack(">HHBBBBHHHBBB3xI", 16,16,32,24,0,1,255,255,255,16,8,0,5) + b"guest")
            while receive(): pass

ThreadingHTTPServer(("127.0.0.1", int(os.environ["ORQELLA_MODULE_PORT"])), Guest).serve_forever()
`;

async function prepare(target, node) {
  await target.stop();
  const env = { PATH: process.env.PATH, HOME: join(target.home, "user"), ORQELLA_HOME: target.home };
  await writeFile(join(env.HOME, `${node}.txt`), `payload ${node}`);
  for (const [id, { commit, sha256 }] of Object.entries(fixtures)) {
    const source = join(target.home, id);
    await mkdir(source);
    const input = execFileSync("git", ["archive", "--format=tar", commit, "module.toml", "backend", "ui"],
      { cwd: resolve(products, id), maxBuffer: 64 * 1024 * 1024 });
    assert.equal(createHash("sha256").update(input).digest("hex"), sha256, `${id} archive changed`);
    execFileSync("tar", ["-xf", "-"], { cwd: source, input });
    if (id === "vm-lab") {
      await writeFile(join(source, "backend/server.py"), guest);
    }
    execFileSync(daemon, ["module", "install", source], { env, stdio: "pipe" });
  }
  await target.restart();
}

async function approve(page, origin, node) {
  const base = `${origin}/api/v1/nodes/${node}/modules`;
  const inventory = await (await page.request.get(base)).json();
  for (const id of ["terminal", "files", "vm-lab"]) {
    const { permission_revision } = inventory.find(m => m.id === id);
    const permissions = ["backend"];
    if (id !== "vm-lab") permissions.push("storage");
    if (id === "files") permissions.push("downloads", "node.metrics");
    const saved = await page.request.post(`${base}/${id}/permissions/reviewed`, {
      headers: { "X-Orqella": "1" }, data: { permissions, permission_revision, sandbox_acknowledged: true },
    });
    assert.equal(saved.status(), 200, `${node} ${id} grant`);
    const { sidecar_error } = await saved.json();
    assert.ok(!sidecar_error, `${node} ${id} sidecar failed`);
  }
}

async function visit(page, hub, atlas, node, mode) {
  if (mode === "inline") await page.addInitScript(() => {
    if (location.hostname.includes(".modules.")) delete Navigator.prototype.serviceWorker;
  });
  const provider = `https://${node}.example`;
  const hits = [];
  await page.route(/^https:\/\/(local|peer)\.example\//, route => {
    hits.push(new URL(route.request().url()).origin);
    return route.fulfill({ contentType: "text/html", body: "<strong>Provider ready</strong>" });
  });
  await hub.unlock(page, `/__orqella/recovery?moduleOrigins=${mode === "direct" ? 0 : 1}`);
  await page.locator("article", { hasText: atlas ? "io.orqella.examples.atlas" : "io.orqella.shell" })
    .getByText("Use on this client").click();
  if (node === "peer") {
    if (atlas) await page.getByLabel("Machine").selectOption(node);
    else {
      await page.click("#nodeButton");
      await page.click("[data-node-id=peer]");
      await page.locator("#railNode", { hasText: "Peer" }).waitFor();
    }
  }
  const open = async id => {
    if (atlas) {
      await page.getByRole("button", { name: "Modules", exact: true }).click();
      await page.locator("article", { hasText: `${id} · ` }).getByRole("button", { name: "page", exact: true }).click();
    } else await page.locator(`[data-module="${id}"]`).first().click();
    const frame = page.frameLocator(atlas ? "article.expanded iframe" : "#moduleFrame");
    await frame.locator("html[data-orqella-theme]").waitFor({ state: "attached" });
    const actual = await frame.locator("html").evaluate(() => [
      orqella.context.module.id, orqella.context.module.remote_node || "local",
      window.__ORQELLA_MODULE_ORIGIN ? (window.__ORQELLA_MODULE_INLINE ? "inline" : "worker") : "direct",
    ]);
    assert.deepEqual(actual, [id, node, mode]);
    return frame;
  };
  const sample = await open("sample");
  await sample.frameLocator("iframe").getByText("child-1.0.0").waitFor();
  await sample.locator("p").evaluate((el, provider) => {
    document.addEventListener("securitypolicyviolation", e => {
      if (e.effectiveDirective === "frame-src") el.dataset.blocked = new URL(e.blockedURI).origin;
    });
    for (const name of ["local", "peer"]) {
      const child = document.createElement("iframe");
      child.src = `https://${name}.example/embed`;
      child.title = child.src.startsWith(provider) ? "declared" : "other";
      el.after(child);
    }
  }, provider);
  await sample.frameLocator('[title="declared"]').getByText("Provider ready").waitFor();
  await sample.locator(`p[data-blocked="https://${node === "peer" ? "local" : "peer"}.example"]`).waitFor();
  assert.deepEqual(hits, [provider]);

  const files = await open("files");
  await files.getByText(`${node}.txt`, { exact: true }).first().dblclick();
  await files.getByText(`payload ${node}`, { exact: true }).waitFor();
  const download = page.waitForEvent("download");
  await files.getByRole("button", { name: "Download file" }).click();
  assert.equal(await readFile(await (await download).path(), "utf8"), `payload ${node}`);

  const terminal = await open("terminal");
  await terminal.locator(".tab.active").waitFor();
  await terminal.locator(".xterm-helper-textarea").focus();
  const probe = `term-${mode}-${atlas ? "atlas" : "official"}`;
  await page.keyboard.type(`echo ${probe}; cat ${node}.txt`);
  await page.keyboard.press("Enter");
  await terminal.locator(".xterm-rows", { hasText: new RegExp(`${probe}\\s*payload ${node}`) }).waitFor();

  const lab = await open("vm-lab");
  await lab.locator("[data-action=terminal]").click();
  const session = lab.frameLocator("#terminalFrame");
  await session.getByText("guest ready").waitFor();
  await session.locator("#entry").fill("hello");
  await session.getByText("guest readyhello").waitFor();
  await lab.locator("#terminalClose").click();
  await lab.locator("[data-action=console]").click();
  const screen = lab.frameLocator("#consoleFrame");
  await screen.locator("#state", { hasText: /^connected$/ }).waitFor();
  await screen.locator("#screen canvas").waitFor();
}

test("public products: Terminal PTY, Files, provider policy and VM Lab nested guest in both shells",
  { skip: !products || !process.env.ORQELLA_OFFICIAL_PACKAGE, timeout: 180000 }, async t => {
    const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
    const peer = await machine(t, { providers: ["https://peer.example"] });
    await prepare(peer, "peer");
    const hub = await machine(t, { peer, providers: ["https://local.example"] });
    await prepare(hub, "local");
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    t.after(() => browser.close());
    const setup = await browser.newPage();
    await installProducts(hub, setup);
    await Promise.all(["local", "peer"].map(node => approve(setup, hub.origin, node)));
    // Use the same sessions and real grant identities throughout, including
    // during a change to the other client's version and selection.
    const state = async () => {
      const get = async path => (await setup.request.get(`${hub.origin}/api/v1/${path}`)).json();
      const grants = async node => (await get(`nodes/${node}/modules`))
        .filter(m => Object.hasOwn(fixtures, m.id))
        .map(({ id, granted_permissions, grant_ids }) => [id, granted_permissions, grant_ids])
        .sort(([a], [b]) => a.localeCompare(b));
      return [await get("dashboards"), await grants("local"), await grants("peer")];
    };
    const baseline = await state();
    for (const grants of baseline.slice(1)) {
      assert.equal(grants.length, 3);
      for (const [, permissions, ids] of grants) assert.ok(permissions.includes("backend") && ids.backend);
    }
    const choose = (page, id) => page.locator("article", { hasText: id }).getByText("Use on this client").click();
    await choose(setup, "io.orqella.shell");
    await setup.click("[data-view=settings]");
    await setup.click("[data-settings-tab=dashboards]");
    await setup.fill("#newDashboardName", "Keep my edits");
    const original = await setup.evaluate(() => OrqellaShell.generation);
    const second = await browser.newPage();
    second.setDefaultTimeout(8000);
    await hub.unlock(second, "/__orqella/recovery");
    await choose(second, "io.orqella.examples.atlas");
    const spec = join(hub.home, "atlas/shell.json");
    const atlas = JSON.parse(await readFile(spec));
    await second.waitForFunction(version => window.OrqellaShell?.version === version, atlas.version);
    await writeFile(spec, JSON.stringify({ ...atlas, version: "0.2.0" }));
    hub.shell("pack", "atlas");
    const update = "atlas/dist/orqella-shell-0.2.0.tar.gz";
    hub.shell("install", update, "--approve", JSON.parse(hub.shell("install", update)).digest);
    await second.goto(hub.origin);
    await second.waitForFunction(() => window.OrqellaShell?.version === "0.2.0");
    await second.goto(hub.origin + "/__orqella/recovery");
    second.once("dialog", dialog => dialog.accept());
    await second.getByRole("button", { name: `Restore ${atlas.version}`, exact: true }).click();
    await second.getByRole("button", { name: "Restore 0.2.0", exact: true }).waitFor();
    await second.goto(hub.origin);
    await second.waitForFunction(version => window.OrqellaShell?.version === version, atlas.version);
    await second.goto(hub.origin + "/__orqella/recovery");
    await choose(second, "io.orqella.shell");
    await second.waitForFunction(id => window.OrqellaShell?.generation === id, original);
    assert.equal(await setup.inputValue("#newDashboardName"), "Keep my edits");
    assert.equal(await setup.evaluate(() => OrqellaShell.generation), original);
    await second.close();
    assert.deepEqual(await state(), baseline);
    for (const mode of ["direct", "worker", "inline"]) {
      for (const node of ["local", "peer"]) {
        for (const atlas of [false, true]) {
          const page = await browser.newPage();
          page.setDefaultTimeout(8500);
          const diagnostics = [];
          page.on("response", res => {
            const { pathname } = new URL(res.url());
            if (pathname.includes("/m/") && !res.ok()) diagnostics.push(["module", res.status()]);
          });
          page.on("websocket", socket => {
            diagnostics.push("socket");
            socket.on("socketerror", () => diagnostics.push("socket error"));
          });
          try {
            await visit(page, hub, atlas, node, mode);
          } catch (error) {
            t.diagnostic(`${atlas ? "Atlas" : "Official"} ${node} ${mode}: ${JSON.stringify(diagnostics)}`);
            throw error;
          } finally { await page.close(); }
        }
      }
    }
    assert.deepEqual(await state(), baseline);
    await setup.close();
  });
