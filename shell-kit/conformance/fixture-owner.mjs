// Own a single disposable home and its daemon. A runner killed during a
// browser scenario cannot execute finally/after hooks, but its IPC pipe
// still closes. Never accept a directory to delete from the parent.
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { join } from "node:path";
import { tmpdir } from "node:os";

if (!process.send) throw new Error("Run via the fixture harness");
let home, service;
const disconnected = once(process, "disconnect");
const send = value => {
  if (process.connected) process.send(value, () => {});
};
async function stop() {
  if (!service?.pid || service.exitCode !== null || service.signalCode !== null) return;
  const exited = once(service, "exit");
  service.kill();
  const force = setTimeout(() => service.kill("SIGKILL"), 3000);
  try { await exited; } finally { clearTimeout(force); }
}

try {
  home = await mkdtemp(join(tmpdir(), "orqella-kit-"));
  send(home);
  while (process.connected) {
    const [message] = await Promise.race([once(process, "message"), disconnected]);
    if (!message) break;
    await stop();
    if (message.start && process.connected) {
      service = spawn(process.argv[2], ["serve"], {
        env: { ...message.start, ORQELLA_HOME: home }, stdio: "ignore",
      });
      await once(service, "spawn");
    }
    send(true);
  }
} catch {
  process.exitCode = 1;
} finally {
  try { await stop(); } finally {
    if (home) await rm(home, { recursive: true, force: true, maxRetries: 3 });
    if (process.connected) process.disconnect();
  }
}
