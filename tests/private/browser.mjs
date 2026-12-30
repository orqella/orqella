// Real Core, pinned owner Shell, mailbox, Mobile WASM and standalone browser.
// Only the public overlay is replaced, by a local OQR2 file register.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHash, X509Certificate } from "node:crypto";
import { once } from "node:events";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:https";
import { createServer as socket } from "node:net";
import { tmpdir } from "node:os";
import { extname, join, resolve } from "node:path";
import test from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { nginxMailbox } from "./nginx.mjs";

const { chromium } = await import(process.env.PLAYWRIGHT_MODULE);
const [bin, mobile, site] = process.argv.slice(2).map(p => resolve(p));
const loopback = "127.0.0.1";

test("browser pairing, mailbox rotation, reconnect, backup restore, dashboard recovery and revocation", { timeout: 180000 }, async t => {
  const dir = mkdtempSync(join(tmpdir(), "oq-private-"));
  const env = { HOME: dir, ORQELLA_HOME: dir, ORQELLA_WEB_DIR: resolve("web"), PATH: "/usr/bin:/bin" };
  const processes = [];
  let browser, server;
  t.after(async () => {
    try {
      await browser?.close();
    } finally {
      server?.close();
      server?.closeAllConnections();
      for (const child of processes.reverse()) {
        if (child.exitCode === null && child.signalCode === null && child.kill()) await once(child, "exit");
      }
      rmSync(dir, { recursive: true, force: true });
    }
  });
  const run = (name, ...args) => {
    const child = spawn(join(dir, name), args, { cwd: dir, env, stdio: ["ignore", "pipe", "ignore"] });
    processes.push(child);
    return child;
  };
  const cli = (...args) => execFileSync(join(dir, "orqella"), ["private", ...args],
    { cwd: dir, env, encoding: "utf8", timeout: 10000, stdio: ["ignore", "pipe", "ignore"] });
  const read = path => readFileSync(join(dir, path));
  for (const name of ["orqella", "oq-mailbox"]) copyFileSync(join(bin, name), join(dir, name));
  mkdirSync(join(dir, "register"));
  writeFileSync(join(dir, "orqella-freenet"), `#!${process.execPath}\n` +
    readFileSync(new URL("register.cjs", import.meta.url), "utf8"), { mode: 0o700 });
  execFileSync("openssl", ["req", "-x509", "-newkey", "rsa:2048", "-noenc", "-days", "1",
    "-keyout", "key", "-out", "cert", "-subj", "/CN=*.ci.test", "-addext", "subjectAltName=DNS:*.ci.test"],
  { cwd: dir, stdio: "ignore" });
  const cert = read("cert");
  const nginx = process.env.OQ_TEST_NGINX;
  const pin = createHash("sha256").update(new X509Certificate(cert).publicKey.export({
    type: "spki", format: "der",
  })).digest("base64");
  let adapter, origin, zone, answers = 0, failedPolls = 0;
  const attempts = [], offers = [];
  const types = { ".js": "text/javascript", ".html": "text/html", ".wasm": "application/wasm",
    ".css": "text/css", ".png": "image/png" };
  server = createServer({ key: read("key"), cert }, async (req, res) => {
    const { host, authorization, cookie } = req.headers;
    if (host?.endsWith(`.${zone}`) && /^s-[0-9a-f]{48}$/.test(host.split(".")[0]) &&
        req.method === "GET" && !cookie && !authorization &&
        /^\/(?:start\.html|(?:start|shell-adapter|socket-shim|app-worker)\.js)$/.test(req.url)) {
      return res.writeHead(200, { "content-type": types[extname(req.url)], "cache-control": "no-store" })
        .end(read("frames/shell" + req.url));
    }
    if (host === `pair.${zone}` && req.method === "GET" && !cookie && !authorization) {
      const path = req.url === "/private/" ? "/private/index.html" : req.url;
      if (/^\/(assets\/logo\.png|private\/(index\.html|private\.css|(?:private|workspace|downloads|storage|wasm_exec)\.js|route\.wasm))$/.test(path)) {
        return res.writeHead(200, { "content-type": types[extname(path)] }).end(read("root" + path));
      }
    }
    if (nginx || host !== `mail.${zone}`) return res.writeHead(403).end();
    await mailboxRequest(req, res);
  });
  async function mailboxRequest(req, res) {
    const { authorization, cookie } = req.headers;
    if (!adapter || cookie || req.headers.origin !== origin ||
        !["/v1/offer", "/v1/answer"].includes(req.url)) return res.writeHead(403).end();
    const headers = { origin };
    let body;
    if (req.method === "OPTIONS" && !authorization) {
      headers["access-control-request-method"] = req.headers["access-control-request-method"];
      headers["access-control-request-headers"] = req.headers["access-control-request-headers"];
    } else if (req.method === "POST" && authorization) {
      headers.authorization = authorization;
      headers["content-type"] = req.headers["content-type"];
      const chunks = [];
      for await (const chunk of req) chunks.push(chunk);
      body = Buffer.concat(chunks);
      if (req.url === "/v1/offer") {
        attempts.push(Number(body.readBigUInt64BE(19)));
        // An ambiguous publication must consume a sequence and stop.
        if (attempts.length === 1) return res.writeHead(502, { "access-control-allow-origin": origin }).end();
      } else if (attempts.length === 6) {
        // This offer reached the real mailbox. A helper error on the read
        // must end this attempt without polling or publishing again.
        failedPolls++;
        return res.writeHead(502, { "access-control-allow-origin": origin }).end("untrusted operator error");
      }
    } else return res.writeHead(403).end();
    try {
      const out = await fetch(adapter + req.url, { method: req.method, headers, body, redirect: "error" });
      if (req.method === "POST" && req.url === "/v1/offer") offers.push(out.status);
      if (req.url === "/v1/answer" && out.status === 200) answers++;
      res.writeHead(out.status, Object.fromEntries(out.headers)).end(Buffer.from(await out.arrayBuffer()));
    } catch { res.writeHead(502).end(); }
  }
  server.listen(0, loopback);
  await once(server, "listening");
  zone = `ci.test:${server.address().port}`;
  origin = `https://pair.${zone}`;
  execFileSync("bash", [join(site, "private/build"), join(mobile, "tsnetbridge"), join(dir, "root"), join(dir, "frames")],
    { stdio: "inherit", env: { ...process.env, ORQELLA_PRIVATE_ZONE: zone, ORQELLA_PRIVATE_CORE: process.cwd() } });
  assert(read("root/private/PRIVATE-NOTICES.txt").length > 1000);
  const worker = readFileSync("web-client/module-sw.js", "utf8");
  assert(worker.includes("form-action 'self'; frame-ancestors "));
  assert.equal(read("frames/module/module-sw.js").toString(),
    worker.replaceAll("form-action 'self'; frame-ancestors ", "form-action 'none'; frame-ancestors "));

  const probe = socket().listen(0, loopback);
  await once(probe, "listening");
  const port = probe.address().port;
  await new Promise(resolve => probe.close(resolve));
  mkdirSync(join(dir, "config"));
  writeFileSync(join(dir, "config/config.toml"), `config_version=3
[server]
bind="127.0.0.1"
port=${port}
[shell]
auto_check=false
[onboarding]
completed=true
[tailnet]
enabled=false
fleet=false
`);
  const hub = `http://${loopback}:${port}`;
  async function start() {
    const daemon = run("orqella", "serve");
    daemon.stdout.resume();
    for (let i = 0; ; i++) {
      assert(i < 200 && daemon.exitCode === null, "isolated daemon unavailable");
      if (await fetch(hub + "/healthz").then(r => r.ok, () => false)) return daemon;
      await delay(50);
    }
  }
  const daemon = await start();
  const backup = (...args) => execFileSync(join(dir, "orqella"), ["backup", ...args],
    { cwd: dir, env, encoding: "utf8", timeout: 15000, stdio: ["ignore", "pipe", "pipe"] });
  backup("create", "before.zip");
  browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH, args: [
    "--no-proxy-server", "--host-resolver-rules=MAP *.ci.test 127.0.0.1", `--ignore-certificate-errors-spki-list=${pin}`,
  ] });
  const page = await browser.newPage();
  const owner = await browser.newPage();
  await owner.route("**/*", route => new URL(route.request().url()).origin === hub ? route.continue() : route.abort());
  await page.goto(origin + "/private/");
  await page.click("#start");
  await page.waitForSelector("#digest:visible");
  const raw = await page.inputValue("#raw");
  const digest = await page.innerText("#digest");
  assert.equal(digest.replaceAll(" ", ""), createHash("sha256").update(raw).digest("hex"));
  await owner.goto(hub);
  assert(await owner.evaluate(async proof => (await fetch("/__orqella/bootstrap", {
    method: "POST", headers: { "X-Orqella": "1", "X-Orqella-Bootstrap": proof },
  })).ok, read("data/bootstrap.token").toString().trim()));
  await owner.reload();
  await owner.click('[data-view="settings"]');
  await owner.click("#privateSettings [data-add]");
  await owner.fill("[name=device]", "CI browser");
  await owner.selectOption("[name=kind]", "browser");
  await owner.fill("[name=raw]", raw);
  await owner.click("[data-check]");
  await owner.waitForSelector("[data-hash]:visible");
  assert.equal(await owner.innerText("[data-hash]"), digest);
  await owner.check("[name=matched]");
  await owner.click("[data-pair] [type=submit]");
  await owner.waitForSelector("[data-finish]:visible");
  const approval = await owner.inputValue("[data-finish] textarea");
  const fingerprint = await owner.innerText("[data-result]");
  await owner.click("[data-done]");
  assert(!(await owner.inputValue("[data-finish] textarea")));
  await page.fill("#approval", approval);
  await page.fill("#verify", "0".repeat(64));
  await page.click("#check");
  await page.waitForSelector("#check:enabled");
  assert(!(await page.inputValue("#approval")));
  await page.fill("#approval", approval);
  await page.fill("#verify", fingerprint);
  await page.click("#check");
  await page.waitForSelector("#mailbox:visible");
  assert(!(await page.inputValue("#approval")));
  const [device] = JSON.parse(cli("status"));
  assert.equal(device.kind, "browser");
  async function provision(name) {
    cli("mailbox", device.machine_id, device.revision, name);
    const box = run("oq-mailbox", "0", "7509", name, origin);
    const stopped = once(box, "exit");
    const [line] = await once(box.stdout, "data", { signal: AbortSignal.timeout(5000) });
    assert.match(String(line), /^listening 127\.0\.0\.1:\d+\s*$/);
    adapter = "http://" + String(line).trim().split(" ")[1];
    return async () => {
      adapter = null;
      execFileSync(join(dir, "oq-mailbox"), ["retire", name], { cwd: dir, env, timeout: 5000 });
      assert.equal((await stopped)[0], 0);
    };
  }
  const retire = await provision("pair");
  const mailbox = nginx
    ? await nginxMailbox({ nginx, dir, env, cert, processes, mailboxRequest, t })
    : `https://mail.${zone}`;
  await page.fill("#origin", "https://old.example");
  await page.fill("#token", "b".repeat(64));
  await page.fill("#origin", mailbox);
  assert.equal(await page.inputValue("#token"), "");
  await page.click("#network summary");
  await page.check("#relayOnly");
  await page.fill("#ice", "turns:relay.example:5349?transport=tcp");
  await page.fill("#turnUser", "old");
  await page.fill("#turnPassword", "fixture");
  await page.fill("#turnUser", "client");
  assert.equal(await page.inputValue("#turnPassword"), "");
  await page.fill("#turnPassword", "fixture");
  await page.fill("#ice", "");
  assert.equal(await page.inputValue("#turnUser"), "");
  assert.equal(await page.inputValue("#turnPassword"), "");
  assert(await page.isChecked("#relayOnly"));
  await page.uncheck("#relayOnly");
  await page.click("#network summary");
  assert(!await page.isChecked("#remember"));
  await page.check("#remember");
  const login = async (name = "pair") => {
    await page.fill("#token", read(`${name}/token`).toString());
    await page.click("#connect");
  };
  await login();
  await page.waitForSelector("#connect:enabled");
  assert.match(await page.innerText("#status"), /offer may have arrived/);
  assert.match(await page.innerText("#status"), /Pairing saved/);
  assert(await page.isEnabled("#token"));
  assert.deepEqual(attempts, [1]);
  await page.reload();
  await page.click("#restore");
  await page.waitForSelector("#mailbox:visible");
  assert(!(await page.inputValue("#token")));
  assert.equal(await page.inputValue("#origin"), mailbox);
  assert.deepEqual(attempts, [1]);
  await page.evaluate(() => {
    const native = window.RTCPeerConnection;
    window.RTCPeerConnection = class extends native {
      createDataChannel(...args) {
        return window.channel = super.createDataChannel(...args);
      }
    };
  });
  await login();
  await page.waitForSelector("#machines p", { timeout: 60000 });
  assert.match(await page.innerText("#machines"), /Online/);
  assert.equal(answers, 1);
  await retire();
  const retireReplacement = await provision("replacement");
  assert(!read("pair/token").equals(read("replacement/token")));
  await page.click("#refresh");
  await page.waitForSelector("#machines p");
  await page.evaluate(() => window.channel.close());
  await page.click("#resume");
  assert.equal(await page.innerText("#address"), mailbox);
  assert(!(await page.inputValue("#credential")));
  await page.fill("#credential", "bad");
  await page.click("#retry");
  assert(!(await page.inputValue("#credential")));
  await page.click("#cancel");
  assert.deepEqual(attempts, [1, 2]);
  const resume = async (name = "replacement") => {
    await page.click("#resume");
    await page.fill("#credential", read(`${name}/token`).toString());
    await page.click("#retry");
    assert(!(await page.inputValue("#credential")));
  };
  await resume("pair");
  await page.waitForSelector("#retry:enabled");
  assert.match(await page.innerText("#progress"), /Mailbox rejected the credential/);
  assert.deepEqual(offers, [204, 401]);
  assert.deepEqual(attempts, [1, 2, 3]);
  assert.equal(answers, 1);
  await page.click("#cancel");
  await resume();
  await page.waitForSelector("#offline", { state: "hidden", timeout: 60000 });
  assert.match(await page.innerText("#machines"), /Online/);
  assert.deepEqual(attempts, [1, 2, 3, 4]);
  assert.equal(answers, 2);
  // A restarted hub issues a new generation. The old cookie must never
  // be sent there, and resumption must never mint another activation.
  const exited = once(daemon, "exit");
  daemon.kill();
  await exited;
  // Restoring a snapshot taken before enrollment must keep the latest
  // counter and local approval together. A subsequent login checks the keys.
  const sequence = () => Number(read(`data/private-route/${device.machine_id}.seq`));
  assert.equal(sequence(), 4);
  backup("create", "approved.zip");
  assert.match(backup("restore", "before.zip", "--yes"), /1 local approval kept/);
  assert.equal(sequence(), 4);
  // Use a separate, locally generated dashboard in the disposable hub.
  // A nonempty registry makes Core serve its controller on initial launch.
  delete env.ORQELLA_WEB_DIR;
  const shell = (...args) => execFileSync(join(dir, "orqella"), ["shell", ...args],
    { cwd: dir, env, encoding: "utf8", timeout: 15000, stdio: ["ignore", "pipe", "pipe"] });
  shell("init", "sample-ui", "--id", "org.example.private", "--name", "Browser check");
  const install = version => {
    const descriptor = "sample-ui/shell.json";
    writeFileSync(join(dir, descriptor), JSON.stringify({ ...JSON.parse(read(descriptor)), version }));
    shell("pack", "sample-ui");
    const archive = `sample-ui/dist/orqella-shell-${version}.tar.gz`;
    const review = JSON.parse(shell("install", archive, "--activate"));
    shell("install", archive, "--activate", "--approve", review.digest);
    return JSON.parse(shell("list"));
  };
  const previous = install("0.1.0");
  const good = previous.products[0].releases[0].generation;
  shell("change", previous.revision, JSON.stringify({ action: "confirm", key: previous.default, generation: good }));
  const initial = install("0.2.0");
  assert.match(initial.default, /^[0-9a-f]{64}$/);
  const restarted = await start();
  await resume();
  await page.waitForFunction(() => document.querySelector("#progress").textContent.includes("session ended"),
    null, { timeout: 60000 });
  assert(await page.isDisabled("#retry"));
  assert.deepEqual(attempts, [1, 2, 3, 4, 5]);
  await page.click("#end");
  await page.click("#restore");
  await login("replacement");
  await page.waitForSelector("#connect:enabled", { timeout: 15000 });
  assert.match(await page.innerText("#status"), /Mailbox answer unavailable/);
  assert.doesNotMatch(await page.innerText("#status"), /untrusted operator error/);
  assert.equal(failedPolls, 1);
  assert.deepEqual(attempts, [1, 2, 3, 4, 5, 6]);
  await login("replacement");
  await page.waitForSelector("#machines p", { timeout: 60000 });
  await retireReplacement();
  await page.click("#shell");
  const view = page.frameLocator("#surface iframe");
  const connected = view.getByRole("status").filter({ hasText: "Connected to" });
  await connected.waitFor({ timeout: 12000 });
  assert.equal(await connected.evaluate(() => OrqellaShell.version), "0.2.0");
  const first = await connected.evaluate(() => location.origin);
  const recover = view.getByRole("link", { name: "Shells and recovery" });
  const requestRecovery = async accept => {
    const prompt = page.waitForEvent("dialog", { timeout: 8000 });
    const [message] = await Promise.all([prompt.then(async d => {
      await (accept ? d.accept() : d.dismiss());
      return d.message();
    }), recover.click()]);
    assert.match(message, /Unsaved work/);
  };
  await requestRecovery(false);
  await connected.waitFor();
  assert.equal(await connected.evaluate(() => location.origin), first);
  await requestRecovery(true);
  const choose = view.getByRole("button", { name: "Use once", exact: true });
  await choose.waitFor({ timeout: 12000 });
  assert.notEqual(await choose.evaluate(() => location.origin), first);
  assert(await view.locator("#install").isHidden());
  assert(await view.locator("#publisher").isHidden());
  assert.deepEqual(await choose.evaluate(async () => [
    document.cookie, typeof privateCommand, typeof OrqellaClient,
    (await fetch("/api/v1/info")).status,
    (await fetch("/api/v1/shell/products", { method: "POST" })).status,
    (await fetch("/__orqella/ui/embedded")).status,
  ]), ["", "undefined", "undefined", 502, 502, 502]);
  await choose.click();
  await connected.waitFor();
  assert.equal(await connected.evaluate(() => OrqellaShell.version), "0.2.0");
  await page.click("#back");
  await page.click("#chooseShell");
  await view.getByRole("button", { name: "Open known-good once" }).click();
  await connected.waitFor();
  assert.equal(await connected.evaluate(() => OrqellaShell.generation), good);
  await page.click("#back");
  await page.click("#chooseShell");
  await choose.waitFor();
  await view.getByRole("link", { name: "Open official UI once" }).click();
  await view.locator('[data-view="settings"]').first().waitFor({ state: "attached", timeout: 12000 });
  await page.click("#back");
  const unchanged = JSON.parse(shell("list"));
  assert.equal(unchanged.default, initial.default);
  assert.equal(unchanged.revision, initial.revision);
  await page.click("#refresh");
  await page.waitForSelector("#machines p");
  const [current] = JSON.parse(cli("status"));
  assert.equal(current.machine_id, device.machine_id);
  assert.notEqual(current.revision, device.revision);
  // Revocation must wake an idle client without a new request or ICE failure.
  assert(await page.isHidden("#offline"));
  cli("revoke", current.machine_id, current.revision);
  await page.waitForSelector("#offline", { state: "visible", timeout: 4000 });
  assert.match(await page.innerText("#status"), /unavailable/);
  await page.click("#refresh");
  await page.waitForFunction(() => document.querySelector("#status").textContent.includes("unavailable"));
  assert.deepEqual(attempts, [1, 2, 3, 4, 5, 6, 7]);
  assert.deepEqual(offers, [204, 401, 204, 204, 204, 204]);
  await page.click("#reset");
  page.once("dialog", d => d.accept());
  await page.click("#forget");
  await page.waitForFunction(() => document.querySelector("#saved").hidden && !document.querySelector("#start").disabled);
  const stopped = once(restarted, "exit");
  restarted.kill();
  await stopped;
  assert.equal(sequence(), 7);
  backup("restore", "approved.zip", "--yes");
  assert.equal(sequence(), 7);
  await start();
  assert.deepEqual(JSON.parse(cli("status")), []);
  assert.deepEqual(attempts, [1, 2, 3, 4, 5, 6, 7]);
});
