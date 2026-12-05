import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { cp, mkdir, mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import { createServer, connect as netConnect } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { TailnetTransport } from "../transport.js";

const root = fileURLToPath(new URL("..", import.meta.url)).replace(/\/+$/, "");
const daemonBinary = process.env.ORQELLA_BIN || join(root, "..", "target/debug/orqella");

function fakeDial(port) {
  return (host, targetPort, callbacks) => {
    const socket = netConnect(port, "127.0.0.1");
    socket.on("data", (data) => callbacks.onData(new Uint8Array(data)));
    socket.on("close", () => callbacks.onClose(""));
    socket.on("error", (error) => callbacks.onClose(String(error)));
    return Promise.resolve({
      write(bytes) {
        socket.write(Buffer.from(bytes));
        return true;
      },
      close() {
        socket.end();
      },
    });
  };
}

async function freePort() {
  const server = createServer();
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = server.address().port;
  await new Promise((resolve) => server.close(resolve));
  return port;
}

test("real daemon shell and module page work through the transport", async (t) => {
  try {
    await stat(daemonBinary);
  } catch {
    t.skip(`build the daemon first: ${daemonBinary}`);
    return;
  }
  const home = await mkdtemp(join(tmpdir(), "orqella-transport-daemon-"));
  const port = await freePort();
  await mkdir(join(home, "config"), { recursive: true });
  await mkdir(join(home, "data/modules"), { recursive: true });
  await cp(join(root, "tests/fixtures/review-demo"), join(home, "data/modules/review-demo"), {
    recursive: true,
  });
  await writeFile(
    join(home, "config/config.toml"),
    `config_version = 3
[server]
port = ${port}
bind = "127.0.0.1"
canonical_host = "hub.test"
[tailnet]
enabled = false
`,
    "utf8",
  );
  const daemon = spawn(daemonBinary, ["serve"], {
    env: { ...process.env, ORQELLA_HOME: home },
    stdio: ["ignore", "pipe", "pipe"],
  });
  let log = "";
  daemon.stdout.on("data", (data) => { log += data; });
  daemon.stderr.on("data", (data) => { log += data; });
  const transport = new TailnetTransport({ dialTLS: fakeDial(port) });
  t.after(async () => {
    transport.close();
    daemon.kill("SIGTERM");
    await rm(home, { recursive: true, force: true });
  });

  for (let attempt = 0; attempt < 100; attempt += 1) {
    try {
      const response = await fetch(`http://127.0.0.1:${port}/healthz`);
      if (response.ok) break;
    } catch {}
    if (attempt === 99) throw new Error(`daemon did not start:\n${log}`);
    await new Promise((resolve) => setTimeout(resolve, 100));
  }

  const shell = await transport.request(`https://hub.test:${port}/`);
  assert.equal(shell.status, 200);
  const shellBody = await shell.text();
  assert.match(shellBody, /<title>Orqella<\/title>/);
  assert.ok(shell.setCookie.length > 0, "shell must issue a session cookie");

  const modules = await transport.request(`https://hub.test:${port}/api/v1/modules`);
  assert.equal(modules.status, 200);
  const list = await modules.json();
  assert.ok(list.some((module) => module.id === "review-demo"), JSON.stringify(list));

  const modulePage = await transport.request(`https://hub.test:${port}/m/review-demo`);
  assert.equal(modulePage.status, 200);
  assert.match(await modulePage.text(), /Real module/);
});
