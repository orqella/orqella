import assert from "node:assert/strict";
import test from "node:test";
import {
  GATEWAY_SHIM,
  appHostFor,
  appOriginFor,
  appRouteFor,
  injectAppRelay,
  injectGatewayShim,
  isAppHost,
  isModuleSurfacePath,
  mapToHub,
  proxyRequest,
  proxyStream,
  shouldProxyRequest,
} from "../gateway-core.js";

const origin = "http://127.0.0.1:9096";
const hub = "https://hub.tail2be64f.ts.net:9443";

test("gateway routing excludes controller assets and foreign origins", () => {
  assert.equal(shouldProxyRequest(`${origin}/`, origin), true);
  assert.equal(shouldProxyRequest(`${origin}/api/v1/info`, origin), true);
  assert.equal(shouldProxyRequest(`${origin}/vendor/pkg.js`, origin), false);
  assert.equal(shouldProxyRequest(`${origin}/gateway.html`, origin), false);
  assert.equal(shouldProxyRequest(`${origin}/gateway-app-resolver.js`, origin), false);
  assert.equal(shouldProxyRequest(`${origin}/app-origin-relay.js`, origin), false);
  assert.equal(shouldProxyRequest(`${origin}/app-origin-bootstrap.js`, origin), false);
  assert.equal(shouldProxyRequest(`${origin}/__dial`, origin), false);
  assert.equal(shouldProxyRequest("https://elsewhere.test/", origin), false);
});

test("hub mapping stays on the hub origin", () => {
  assert.equal(mapToHub("/api/v1/info?x=1", hub), `${hub}/api/v1/info?x=1`);
  assert.throws(() => mapToHub("https://evil.test/", hub), /escaped/);
});

test("app origins map mounts and nodes to isolated localhost hosts", () => {
  assert.equal(appHostFor({ mount: "opencode", node: "local" }), "opencode.orqella.localhost");
  assert.equal(appHostFor({ mount: "opencode", node: "machine-1" }), "opencode.machine-1.orqella.localhost");
  assert.equal(appOriginFor({ mount: "opencode", node: "local" }, "9096"), "http://opencode.orqella.localhost:9096");
  assert.equal(appOriginFor({ mount: "opencode", node: "local" }, ""), "http://opencode.orqella.localhost");
  assert.equal(isAppHost("opencode.machine-1.orqella.localhost"), true);
  assert.equal(isAppHost("orqella.localhost"), false);
  assert.throws(() => appHostFor({ host: "evil.test" }), /orqella\.localhost/);
  const route = appRouteFor("http://opencode.machine-1.orqella.localhost:9096", "/session/1", hub);
  assert.equal(route.url, `${hub}/session/1`);
  assert.equal(route.hostHeader, "opencode.machine-1.orqella.localhost");
  assert.throws(
    () => appRouteFor("http://opencode.orqella.localhost:9096", "https://evil.test/", hub),
    /escaped/,
  );
  assert.throws(
    () => appRouteFor("http://opencode.orqella.localhost:9096", "//evil.test/", hub),
    /escaped/,
  );
});

test("HTML responses get the WebSocket shim once", () => {
  const html = "<html><head><title>x</title></head><body></body></html>";
  const injected = injectGatewayShim(html);
  assert.match(injected, new RegExp(`<head><script src="${GATEWAY_SHIM}"></script>`));
  assert.equal(injectGatewayShim(injected), injected);
});

test("module HTML is not given the shell WebSocket shim", async () => {
  assert.equal(isModuleSurfacePath("/m/demo/"), true);
  assert.equal(isModuleSurfacePath("/n/machine-1/m/demo/page"), true);
  assert.equal(isModuleSurfacePath("/api/v1/info"), false);
  const fake = {
    async request() {
      const body = new TextEncoder().encode("<html><head></head><body>module</body></html>");
      return {
        status: 200,
        statusText: "OK",
        headers: new Headers({ "content-type": "text/html" }),
        body,
      };
    },
  };
  const result = await proxyRequest(fake, hub, { path: "/m/demo/", headers: [] });
  const html = new TextDecoder().decode(result.body);
  assert.equal(html.includes(GATEWAY_SHIM), false);
  assert.match(html, /module/);
});

test("app proxy requests override Host and inject the app relay", async () => {
  let seen;
  const fake = {
    async request(url, init) {
      seen = { url, init };
      const body = new TextEncoder().encode("<html><head></head><body>app</body></html>");
      return {
        status: 200,
        statusText: "OK",
        headers: new Headers({ "content-type": "text/html" }),
        body,
      };
    },
  };
  const result = await proxyRequest(fake, hub, {
    path: "/session/1",
    headers: [
      ["cookie", "app-only=1"],
      ["tailscale-user-login", "victim@example.test"],
      ["x-forwarded-for", "100.64.0.9"],
    ],
  }, {
    appOrigin: "http://opencode.machine-1.orqella.localhost:9096",
  });
  assert.equal(seen.init.headers.cookie, undefined);
  assert.equal(seen.init.headers["tailscale-user-login"], undefined);
  assert.equal(seen.init.headers["x-forwarded-for"], undefined);
  assert.equal(seen.url, `${hub}/session/1`);
  assert.equal(seen.init.headers.host, "opencode.machine-1.orqella.localhost");
  assert.equal(seen.init.hostHeader, "opencode.machine-1.orqella.localhost");
  assert.match(new TextDecoder().decode(result.body), /app-origin-relay\.js/);
});

test("SSE streams forward open, chunks, and done", async () => {
  const seen = [];
  const fake = {
    async stream(url, init) {
      assert.equal(url, `${hub}/events`);
      assert.equal(init.headers.accept, "text/event-stream");
      assert.ok(init.signal instanceof AbortSignal);
      return {
        status: 200,
        statusText: "OK",
        headers: new Headers({ "content-type": "text/event-stream" }),
        body: (async function* () {
          yield new TextEncoder().encode("data: one\n\n");
          yield new TextEncoder().encode("event: tick\ndata: two\n\n");
        })(),
        close() {},
      };
    },
  };
  await proxyStream(
    fake,
    hub,
    { path: "/events", headers: [["accept", "text/event-stream"]] },
    (event) => seen.push(event),
    { signal: new AbortController().signal },
  );
  assert.equal(seen[0].type, "open");
  assert.equal(seen[0].status, 200);
  assert.equal(seen.filter((event) => event.type === "chunk").map((event) => event.data).join(""), "data: one\n\nevent: tick\ndata: two\n\n");
  assert.equal(seen.at(-1).type, "done");
});

test("aborted SSE streams stop without reporting an error", async () => {
  const seen = [];
  let closed = false;
  let started;
  const began = new Promise((resolve) => {
    started = resolve;
  });
  const controller = new AbortController();
  const fake = {
    async stream(url, init) {
      return {
        status: 200,
        statusText: "OK",
        headers: new Headers({ "content-type": "text/event-stream" }),
        body: (async function* () {
          started();
          await new Promise((resolve) => {
            if (init.signal.aborted) resolve();
            else init.signal.addEventListener("abort", resolve, { once: true });
          });
          throw new DOMException("aborted", "AbortError");
        })(),
        close() {
          closed = true;
        },
      };
    },
  };
  const running = proxyStream(
    fake,
    hub,
    { path: "/events", headers: [["accept", "text/event-stream"]] },
    (event) => seen.push(event),
    { signal: controller.signal },
  );
  await began;
  controller.abort();
  await running;
  assert.equal(seen.filter((event) => event.type === "error").length, 0);
  assert.equal(seen.at(-1).type, "open");
  assert.equal(closed, true);
});

test("app-origin SSE streams override Host and drop browser cookies", async () => {
  let seen;
  const fake = {
    async stream(url, init) {
      seen = { url, init };
      return {
        status: 200,
        statusText: "OK",
        headers: new Headers({ "content-type": "text/event-stream" }),
        body: (async function* () {})(),
        close() {},
      };
    },
  };
  await proxyStream(
    fake,
    hub,
    {
      path: "/events?since=4",
      method: "GET",
      headers: [
        ["accept", "text/event-stream"],
        ["cookie", "sid=abc"],
        ["origin", "http://opencode.machine-1.orqella.localhost:9096"],
      ],
    },
    () => {},
    { appOrigin: "http://opencode.machine-1.orqella.localhost:9096" },
  );
  assert.equal(seen.url, `${hub}/events?since=4`);
  assert.equal(seen.init.hostHeader, "opencode.machine-1.orqella.localhost");
  assert.equal(seen.init.headers.host, "opencode.machine-1.orqella.localhost");
  assert.equal(seen.init.headers.cookie, undefined);
  assert.equal(seen.init.headers["tailscale-user-login"], undefined);
  assert.equal(seen.init.headers["x-forwarded-for"], undefined);
  assert.equal(seen.init.headers.origin, undefined);
});

test("HTML proxy preserves the hub's framing policy", async () => {
  const fake = {
    async request() {
      return {
        status: 200,
        statusText: "OK",
        headers: new Headers({
          "content-type": "text/html",
          "x-frame-options": "DENY",
          "content-security-policy": "frame-ancestors 'none'",
        }),
        body: new TextEncoder().encode("<html><head></head><body>app</body></html>"),
      };
    },
  };
  const result = await proxyRequest(
    fake,
    hub,
    { path: "/app", headers: [] },
    { appOrigin: "http://opencode.orqella.localhost:9096" },
  );
  const headers = new Map(result.headers.map(([name, value]) => [name.toLowerCase(), value]));
  assert.equal(headers.get("x-frame-options"), "DENY");
  assert.equal(headers.get("content-security-policy"), "frame-ancestors 'none'");
});

test("proxy strips hop-by-hop headers from service-worker responses", async () => {
  const fake = {
    async request() {
      return {
        status: 200,
        statusText: "OK",
        headers: new Headers({
          "content-type": "text/plain",
          connection: "keep-alive",
          "keep-alive": "timeout=5",
          "transfer-encoding": "chunked",
          "content-length": "2",
        }),
        body: new TextEncoder().encode("ok"),
      };
    },
  };
  const result = await proxyRequest(fake, hub, { path: "/", headers: [] });
  const names = result.headers.map(([name]) => name.toLowerCase());
  assert.deepEqual(names, ["content-type"]);
});

test("app HTML gets the app relay shim", () => {
  const html = "<html><head></head><body>app</body></html>";
  const injected = injectAppRelay(html);
  assert.match(injected, /app-origin-relay\.js/);
  assert.equal(injectAppRelay(injected), injected);
});

test("proxy requests forward method, headers, body, and HTML injection", async () => {
  let seen;
  const fake = {
    async request(url, init) {
      seen = { url, init };
      const body = new TextEncoder().encode("<html><head></head><body>shell</body></html>");
      return {
        status: 200,
        statusText: "OK",
        headers: new Headers({ "content-type": "text/html", "content-length": String(body.length) }),
        body,
      };
    },
  };
  const result = await proxyRequest(fake, hub, {
    path: "/",
    method: "POST",
    headers: [["x-test", "yes"], ["origin", "http://127.0.0.1:9096"]],
    body: new TextEncoder().encode("hello").buffer,
  });
  assert.equal(seen.url, `${hub}/`);
  assert.equal(seen.init.method, "POST");
  assert.equal(seen.init.headers["x-test"], "yes");
  assert.equal(seen.init.headers.origin, new URL(hub).origin);
  assert.equal(new TextDecoder().decode(seen.init.body), "hello");
  assert.equal(result.status, 200);
  assert.match(new TextDecoder().decode(result.body), /gateway-ws-shim\.js/);
  assert.ok(!result.headers.some(([name]) => name.toLowerCase() === "content-length"));
});
