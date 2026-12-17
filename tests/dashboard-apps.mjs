// Launch through the module SDK in both installed products. Real app-host
// cookies, two daemon hops and a loopback upstream; no live app credentials.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { once } from "node:events";
import { readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { join } from "node:path";
import { createInterface } from "node:readline";
import test from "node:test";
import { pathToFileURL } from "node:url";

const kit = pathToFileURL(join(process.env.ORQELLA_SHELL_KIT, "conformance/fleet.mjs"));
const { installProducts, machine } = await import(kit);
const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");

async function application(t, name) {
  const requests = [], connections = new Set();
  const server = createServer((req, res) => {
    requests.push([req.url, req.headers.cookie]);
    if (req.url === "/pair") res.setHeader("Set-Cookie",
      `login=${name}; Path=/; Secure; HttpOnly; SameSite=None; Partitioned`);
    res.writeHead(200, { "Content-Type": "text/html" }).end(`<p>${name} app</p>`);
  });
  server.on("upgrade", (req, socket) => {
    connections.add(socket);
    socket.on("error", () => {});
    socket.on("end", () => socket.end());
    socket.on("close", () => connections.delete(socket));
    socket.resume();
    requests.push([req.url, req.headers.cookie, req.headers.origin, req.headers["sec-websocket-protocol"]]);
    if (!["/events", "/finished", "/duplicate"].includes(req.url) || req.headers.cookie !== `login=${name}`) {
      socket.end("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
      return;
    }
    const key = createHash("sha1").update(req.headers["sec-websocket-key"] +
      "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest("base64");
    const selected = "Sec-WebSocket-Protocol: second\r\n";
    socket.write("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n" +
      `Sec-WebSocket-Accept: ${key}\r\n${selected.repeat(req.url === "/duplicate" ? 2 : 1)}\r\n`);
    // Send greeting and server Close together, or let the app close first.
    const close = Buffer.from([0x88, 2, 3, 232]);
    socket.once("data", frame => {
      assert.equal(frame[0], 0x88);
      socket.end(req.url === "/events" ? close : undefined);
    });
    const greeting = Buffer.from([0x81, 2, 111, 107]);
    socket.write(req.url === "/finished" ? Buffer.concat([greeting, close]) : greeting);
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => {
    for (const socket of connections) socket.destroy();
    server.closeAllConnections();
    server.close();
  });
  return { port: server.address().port, requests };
}

async function desktopGateway(t, hub) {
  const child = spawn(process.env.ORQELLA_TEST_DESKTOP, [new URL(hub.origin).port], {
    stdio: ["pipe", "pipe", "inherit"],
  });
  const done = once(child, "exit");
  t.after(async () => {
    child.stdin.end();
    const timer = setTimeout(() => child.kill(), 4000);
    try { assert.equal((await done)[0], 0); } finally { clearTimeout(timer); }
  });
  const lines = createInterface({ input: child.stdout });
  const [base] = await Promise.race([once(lines, "line"), done]);
  lines.close();
  assert.match(base, /^http:\/\/127\.0\.0\.1:\d+\/$/);
  const proof = (await readFile(join(hub.home, "data/bootstrap.token"), "utf8")).trim();
  return async page => {
    const auth = await page.request.post(base + "__orqella/bootstrap", { headers: { "X-Orqella-Bootstrap": proof } });
    assert.equal(auth.status(), 200);
    await page.goto(base + "__orqella/recovery");
    assert.equal(await page.evaluate(() => window.OrqellaClient?.client), "desktop");
  };
}

for (const desktop of [false, true]) test(
  `${desktop ? "Desktop gateway" : "browser"}: both dashboards, app login, rejected socket, selected protocol and target isolation`,
  { timeout: 60000 }, async t => {
    const local = await application(t, "local"), remote = await application(t, "peer");
    const peer = await machine(t, { apps: remote.port });
    const hub = await machine(t, { peer, apps: local.port, permissions: ["app.open"] });
    const unlock = desktop ? await desktopGateway(t, hub) : page => hub.unlock(page, "/__orqella/recovery");
    const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
    t.after(() => browser.close());
    const admin = await browser.newPage();
    await installProducts(hub, admin);
    const modules = hub.origin + "/api/v1/nodes/local/modules";
    const [{ permission_revision }] = await (await admin.request.get(modules)).json();
    const grant = await admin.request.post(`${modules}/sample/permissions/reviewed`, {
      headers: { "X-Orqella": "1" }, data: { permission_revision, permissions: ["app.open"] },
    });
    assert.equal(grant.status(), 200);

    for (const atlas of [false, true]) {
      const context = await browser.newContext();
      for (const [node, app, host] of [["local", local, "demo.orqella.localhost"],
        ["peer", remote, "demo.peer.orqella.localhost"]]) {
        const page = await context.newPage();
        page.setDefaultTimeout(8000);
        await unlock(page);
        await page.locator("article", { hasText: atlas ? "io.orqella.examples.atlas" : "io.orqella.shell" })
          .getByText("Use on this client").click();
        if (!atlas) await page.click("[data-module=sample]");
        const sample = page.frameLocator(atlas ? "article iframe" : "#moduleFrame");
        await sample.getByText(`local:${atlas ? "overview" : "page"}:sample:1.0.0`).evaluate((_, node) => {
          void orqella.call("app.open", { node, mount: "demo", handoff: "/pair", path: "/panel" }).catch(() => {});
        }, node);
        const panel = page.frameLocator('iframe[src*="/panel"]:visible').getByText(`${node} app`);
        const result = await panel.evaluate(async () => {
          const connect = (path, protocols = ["first", "second"]) => new Promise(resolve => {
            const events = [];
            const socket = new WebSocket(`ws://${location.host}/${path}`, protocols);
            socket.onopen = () => events.push(socket.protocol);
            socket.onmessage = event => {
              events.push(event.data);
              if (path === "events") socket.close(1000);
            };
            socket.onclose = event => resolve([...events, event.code, event.wasClean]);
          });
          return [document.cookie, await connect("refused", []), await connect("duplicate"),
            await connect("events"), await connect("finished")];
        });
        assert.deepEqual(result, ["", [1006, false], [1006, false],
          ["second", "ok", 1000, true], ["second", "ok", 1000, true]]);
        const origin = hub.origin.replace("127.0.0.1", host);
        assert.deepEqual(app.requests.splice(0), [
          ["/pair", undefined], ["/panel", `login=${node}`],
          ["/refused", `login=${node}`, origin, undefined],
          ["/duplicate", `login=${node}`, origin, "first, second"],
          ["/events", `login=${node}`, origin, "first, second"],
          ["/finished", `login=${node}`, origin, "first, second"],
        ]);
        await page.close();
      }
      await context.close();
    }
  });
