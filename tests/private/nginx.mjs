// Optional Linux integration: keep the same instrumented mailbox and put the
// example TLS listener in front of it. All endpoints and state are disposable.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { readFileSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { request } from "node:https";
import { createServer as socket } from "node:net";
import { join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

export async function nginxMailbox({ nginx, dir, env, cert, processes, mailboxRequest, t }) {
  assert(process.getuid() !== 0, "Run the nginx test as an unprivileged user");
  const host = "127.0.0.1", name = "mail.ci.test";
  let forwarded = 0;
  const upstream = createServer((req, res) => {
    forwarded++;
    return mailboxRequest(req, res);
  });
  t.after(() => {
    upstream.close();
    upstream.closeAllConnections();
  });
  upstream.listen(0, host);
  await once(upstream, "listening");
  const probe = socket().listen(0, host);
  await once(probe, "listening");
  const port = probe.address().port;
  await new Promise(resolve => probe.close(resolve));
  const config = readFileSync("rendezvous/mailbox/nginx.conf.example", "utf8")
    .replaceAll("mail.example", name)
    .replaceAll(":9445", `:${port}`)
    .replace("127.0.0.1:9450", `${host}:${upstream.address().port}`)
    .replace("/etc/nginx/oq-mail/fullchain.pem", "cert")
    .replace("/etc/nginx/oq-mail/key.pem", "key");
  writeFileSync(join(dir, "nginx.conf"), `pid nginx.pid;
events { worker_connections 128; }
http {
  access_log off;
  client_body_temp_path body;
  proxy_temp_path proxy;
  fastcgi_temp_path fastcgi;
  scgi_temp_path scgi;
  uwsgi_temp_path uwsgi;
  ${config}
}`);
  const args = ["-e", "stderr", "-p", dir + "/", "-c", "nginx.conf", "-g", "daemon off; master_process off;"];
  execFileSync(resolve(nginx), [...args, "-t"], { cwd: dir, env, timeout: 5000 });
  const child = spawn(resolve(nginx), args, { cwd: dir, env, stdio: "ignore" });
  processes.push(child);
  const check = (path, options = {}) => new Promise((resolve, reject) => {
    const req = request({
      host, port, path, servername: name, method: "POST", headers: { host: `${name}:${port}` },
      agent: false, ca: cert, minVersion: "TLSv1.3", ecdhCurve: "X25519MLKEM768", timeout: 2500, ...options,
    }, res => {
      res.resume();
      res.on("end", () => resolve(res.statusCode));
    });
    req.on("error", reject).on("timeout", () => req.destroy(Error("nginx timeout")));
    req.end();
  });
  for (let i = 0; ; i++) {
    assert(i < 60 && child.exitCode === null, "nginx unavailable");
    try {
      assert.equal(await check("/"), 404);
      break;
    } catch (e) {
      if (e.code !== "ECONNREFUSED") throw e;
      await delay(50);
    }
  }
  for (const path of ["/v1/pair/read", "/v1/hub/challenge", "/v1/%61nswer", "/v1/offer?x", "/api/v1/nodes"]) {
    assert.equal(await check(path), 404);
  }
  assert.equal(await check("/v1/answer", { method: "GET" }), 404);
  await assert.rejects(check("/v1/answer", { ecdhCurve: "X25519" }), { code: "EPROTO" });
  await assert.rejects(check("/v1/answer", { servername: "other.ci.test" }), { code: "EPROTO" });
  assert.equal(forwarded, 0);
  t.diagnostic("nginx: verified TLS group, SNI and client-only paths before browser login");
  return `https://${name}:${port}`;
}
