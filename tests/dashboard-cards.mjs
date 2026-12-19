// Exercise the released card UIs. Only export reviewed files: never start the
// real voice engine, control services, read a microphone or use live routes.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";
import { pathToFileURL } from "node:url";

const kit = pathToFileURL(join(process.env.ORQELLA_SHELL_KIT, "conformance/fleet.mjs"));
const { daemon, installProducts, machine } = await import(kit);
const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
const pins = JSON.parse(await readFile(new URL("card-products.json", import.meta.url)));
const { files } = JSON.parse(await readFile(new URL("products.json", kit)));

// One second of silent mono PCM. Vary the size by machine so a download
// accidentally served from the hub instead of the chosen peer is detectable.
function wav(node) {
  const samples = node === "peer" ? 16000 : 8000;
  const bytes = Buffer.alloc(44 + samples, 128);
  bytes.write("RIFF");
  bytes.writeUInt32LE(36 + samples, 4);
  bytes.write("WAVEfmt ", 8);
  bytes.writeUInt32LE(16, 16);
  bytes.writeUInt16LE(1, 20);
  bytes.writeUInt16LE(1, 22);
  bytes.writeUInt32LE(samples, 24);
  bytes.writeUInt32LE(samples, 28);
  bytes.writeUInt16LE(1, 32);
  bytes.writeUInt16LE(8, 34);
  bytes.write("data", 36);
  bytes.writeUInt32LE(samples, 40);
  return bytes;
}

const voice = String.raw`
import base64, json, os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def reply(self, data):
        if self.headers.get("X-Orqella-Module-Token") != os.environ["ORQELLA_MODULE_TOKEN"]:
            return self.send_error(403)
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(data).encode())
    def do_GET(self):
        self.reply({"ready": True, "groups": [], "state": "stopped"})
    def do_POST(self):
        if self.path != "/api/voice": return self.send_error(404)
        clip = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if not clip["mime"].startswith("audio/") or len(base64.b64decode(clip["audio"], validate=True)) < 600:
            return self.send_error(400)
        self.reply({"say": "Received by MACHINE"})

ThreadingHTTPServer(("127.0.0.1", int(os.environ["ORQELLA_MODULE_PORT"])), Fixture).serve_forever()
`;

async function prepare(target, node) {
  await target.stop();
  const env = { PATH: process.env.PATH, HOME: join(target.home, "user"), ORQELLA_HOME: target.home };
  await writeFile(join(env.HOME, "silence.wav"), wav(node));
  for (const [id, { commit, sha256 }] of Object.entries({ ...pins, files })) {
    const source = join(target.home, id);
    const products = id === "files" ? process.env.ORQELLA_TEST_MODULES : process.env.ORQELLA_TEST_CARDS;
    const paths = id === "files" ? ["module.toml", "backend", "ui"] : ["module.toml", "ui"];
    const input = execFileSync("git", ["archive", "--format=tar", commit, ...paths],
      { cwd: join(products, id), maxBuffer: 64 * 1024 * 1024 });
    assert.equal(createHash("sha256").update(input).digest("hex"), sha256);
    await mkdir(join(source, "backend"), { recursive: true });
    execFileSync("tar", ["-xf", "-"], { cwd: source, input });
    if (id !== "files") await writeFile(join(source, "backend/server.py"),
      id === "system" ? "raise SystemExit(1)" : voice.replace("MACHINE", node));
    execFileSync(daemon, ["module", "install", source], { env, stdio: "pipe" });
  }
  await target.restart();
}

async function grant(page, hub, node, id, permissions) {
  const url = `${hub.origin}/api/v1/nodes/${node}/modules`;
  const inventory = await (await page.request.get(url)).json();
  const { permission_revision } = inventory.find(m => m.id === id);
  const response = await page.request.post(`${url}/${id}/permissions/reviewed`, {
    headers: { "X-Orqella": "1" }, data: { permissions, permission_revision, sandbox_acknowledged: true },
  });
  assert.equal(response.status(), 200);
  assert.ok(!(await response.json()).sidecar_error);
}

async function visit(page, hub, node, atlas, isolated) {
  page.setDefaultTimeout(8000);
  await page.addInitScript(() => {
    if (window !== top || !navigator.mediaDevices) return;
    const capture = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices);
    window.tracks = [];
    const start = MediaRecorder.prototype.start;
    MediaRecorder.prototype.start = function (...args) {
      window.recordedBytes = 0;
      this.addEventListener("dataavailable", event => { window.recordedBytes += event.data.size; });
      return start.apply(this, args);
    };
    navigator.mediaDevices.getUserMedia = async options => {
      const stream = await capture(options);
      window.tracks.push(...stream.getTracks());
      return stream;
    };
  });
  await hub.unlock(page, `/__orqella/recovery?moduleOrigins=${Number(isolated)}`);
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
  if (atlas) await page.getByRole("button", { name: "Cards", exact: true }).click();
  else await page.click("#moduleNav [data-dashboard]");
  let prefix = "";
  if (!atlas && node === "peer") {
    await page.click("#overviewEditToggle");
    // Earlier official products follow the selected machine; workspace
    // products need explicit selection and can keep both copies running.
    if (await page.locator("#overviewFilter").count()) {
      prefix = "peer:";
      for (const id of ["system", "voice-assistant"]) {
        const toggle = page.locator(`[data-overview-toggle="peer:${id}"]`);
        await toggle.waitFor();
        if (await toggle.isChecked()) continue;
        const saved = page.waitForResponse(r => r.url().endsWith("/dashboards") && r.request().method() === "PUT");
        await toggle.check();
        assert.equal((await saved).status(), 200);
      }
    }
    await page.click("#overviewEditDone");
  }
  const card = (id, name) => page.frameLocator(atlas ? `iframe[title^="${name} ·"]` : `[data-overview-frame="${prefix}${id}"]`);
  const system = card("system", "System");
  await system.locator("#state.ok", { hasText: "live" }).waitFor();
  for (const id of ["cpu", "mem"]) assert.match(await system.locator(`#${id}`).textContent(), /^\d+%$/);
  assert.equal(await system.locator("#host").evaluate(() => orqella.context.module.remote_node || "local"), node);
  const voiceCard = card("voice-assistant", "Voice Assistant");
  await voiceCard.locator("#voiceStatus", { hasText: "Ready." }).waitFor();
  const talk = voiceCard.getByRole("button", { name: "Hold to talk" });
  async function hold() {
    await talk.focus();
    await page.keyboard.down("Space");
    await voiceCard.locator('#voiceButton[aria-pressed="true"]').waitFor();
    await page.waitForFunction(() => window.tracks.at(-1)?.readyState === "live");
  }
  await hold();
  // Let the synthetic microphone produce a full recorder chunk.
  await page.waitForFunction(() => window.recordedBytes >= 600);
  await page.keyboard.up("Space");
  await voiceCard.locator("#voiceReply", { hasText: `Received by ${node}` }).waitFor();
  await hold();
  await grant(page, hub, node, "voice-assistant", ["backend"]);
  await page.waitForFunction(() => window.tracks.length === 2 && window.tracks.every(t => t.readyState === "ended"));
  await page.keyboard.up("Space");
  await voiceCard.locator("#voiceStatus.bad").waitFor();
  await grant(page, hub, node, "voice-assistant", ["backend", "media.record"]);
  if (atlas) {
    // Leave the focused recording frame by keyboard. A pointer click during
    // scroll-to-view can land in the old card before Chromium repaints.
    await page.getByRole("button", { name: "Modules", exact: true }).press("Enter");
    const row = page.locator("article", { hasText: "voice-assistant · " });
    await row.waitFor();
    assert.equal(await row.getByRole("button", { name: "page", exact: true }).count(), 0);
    await row.getByRole("button", { name: "settings", exact: true }).click();
  } else {
    assert.equal(await page.locator("#moduleNav [data-module=voice-assistant]").count(), 0);
    await page.click("[data-view=settings]");
    await page.click("[data-settings-tab=modules]");
    await page.locator("#settingsModuleSelect").selectOption("voice-assistant");
  }
  const settings = page.frameLocator(atlas ? "article.expanded iframe" : "[data-settings-frame=voice-assistant]");
  await settings.getByText("Voice engine ready", { exact: true }).waitFor();

  if (atlas) {
    await page.getByRole("button", { name: "Modules", exact: true }).click();
    await page.locator("article", { hasText: "files · " }).getByRole("button", { name: "page", exact: true }).click();
  } else await page.locator("[data-module=files]").first().click();
  const preview = page.frameLocator(atlas ? "article.expanded iframe" : "#moduleFrame");
  await preview.getByText("silence.wav", { exact: true }).first().dblclick();
  // Files intentionally offers a download on isolated module origins.
  if (isolated) {
    await preview.getByText(/Streaming is not available in this view/).waitFor();
    assert.equal(await preview.locator("audio").count(), 0);
  } else {
    const audio = preview.locator("audio");
    await audio.waitFor();
    assert.equal(await audio.evaluate(el => new Promise(resolve => {
      if (el.readyState || el.error) return resolve(el.duration);
      el.onloadedmetadata = () => resolve(el.duration);
      el.onerror = () => resolve(null);
      setTimeout(() => resolve(null), 5000);
    })), 1);
  }
  const [download] = await Promise.all([page.waitForEvent("download"),
    preview.getByRole("button", { name: "Download file" }).click()]);
  assert.deepEqual(await readFile(await download.path()), wav(node));
}

test("System metrics, Voice Assistant capture and revocation, Files media and download", { timeout: 90000 }, async t => {
  const peer = await machine(t);
  await prepare(peer, "peer");
  const hub = await machine(t, { peer });
  await prepare(hub, "local");
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH,
    args: ["--use-fake-device-for-media-stream", "--use-fake-ui-for-media-stream"] });
  t.after(() => browser.close());
  const setup = await browser.newPage();
  await installProducts(hub, setup);
  for (const node of ["local", "peer"]) {
    await grant(setup, hub, node, "system", ["node.metrics"]);
    await grant(setup, hub, node, "files", ["backend", "storage", "downloads", "node.metrics"]);
    await grant(setup, hub, node, "voice-assistant", ["backend", "media.record"]);
    for (const isolated of [false, true]) {
      for (const atlas of [false, true]) {
        const page = await browser.newPage();
        const failures = [];
        page.on("pageerror", error => failures.push(error.message));
        page.on("requestfailed", request => failures.push(
          `${new URL(request.url()).pathname}: ${request.failure()?.errorText}`));
        page.on("response", response => {
          if (response.status() >= 400) failures.push(`${new URL(response.url()).pathname}: ${response.status()}`);
        });
        try { await visit(page, hub, node, atlas, isolated); }
        catch (error) {
          t.diagnostic(`${atlas ? "Atlas" : "Official"} · ${node} · ${isolated ? "isolated" : "direct"}`);
          for (const frame of page.frames()) {
            const status = await frame.evaluate(() => ({
              path: location.pathname, ready: document.readyState,
              status: document.querySelector("#state")?.textContent,
              error: document.querySelector("#state:not(.ok)") && document.querySelector("#updated")?.textContent,
              frames: [...document.querySelectorAll("iframe")].map(el => el.title),
              module: window.orqella?.context?.module?.id,
            })).catch(() => "detached");
            t.diagnostic(JSON.stringify(status));
          }
          t.diagnostic(JSON.stringify(failures.slice(-10)));
          throw error;
        } finally { await page.close(); }
      }
    }
  }
});

test("module validation rejects settings without a page or card and absent declared surfaces", async t => {
  const hub = await machine(t);
  await hub.stop();
  const dir = join(hub.home, "invalid");
  await mkdir(dir);
  await writeFile(join(dir, "settings.html"), "<!doctype html>");
  for (const extra of ["", 'entry = "missing.html"', 'overview = "missing.html"']) {
    await writeFile(join(dir, "module.toml"), `schema = 1
id = "invalid"
name = "Invalid"
version = "1.0.0"
settings = "settings.html"
${extra}
`);
    assert.throws(() => execFileSync(daemon, ["module", "check", dir], {
      env: { PATH: process.env.PATH, HOME: join(hub.home, "user"), ORQELLA_HOME: hub.home }, stdio: "pipe",
    }), error => error.status === 1 && (extra ? /missing\.html/ : /entry .*overview/).test(error.stderr));
  }
});
