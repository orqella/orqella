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
  mapToHub,
  proxyRequest,
  shouldProxyRequest,
} from "../gateway-core.js";

const origin = "http://127.0.0.1:9096";
const hub = "https://hub.tail2be64f.ts.net:9443";

test("gateway routing excludes controller assets and foreign origins", () => {
  assert.equal(shouldProxyRequest(`${origin}/`, origin), true);
  assert.equal(shouldProxyRequest(`${origin}/api/v1/info`, origin), true);
  assert.equal(shouldProxyRequest(`${origin}/vendor/pkg.js`, origin), false);
  assert.equal(shouldProxyRequest(`${origin}/gateway.html`, origin), false);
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
  assert.equal(isAppHost("opencode.machine-1.orqella.localhost"), true);
  assert.equal(isAppHost("orqella.localhost"), false);
  const route = appRouteFor("http://opencode.machine-1.orqella.localhost:9096", "/session/1", hub);
  assert.equal(route.url, `${hub}/session/1`);
  assert.equal(route.hostHeader, "opencode.machine-1.orqella.localhost");
});

test("HTML responses get the WebSocket shim once", () => {
  const html = "<html><head><title>x</title></head><body></body></html>";
  const injected = injectGatewayShim(html);
  assert.match(injected, new RegExp(`<head><script src="${GATEWAY_SHIM}"></script>`));
  assert.equal(injectGatewayShim(injected), injected);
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
  const result = await proxyRequest(fake, hub, { path: "/session/1", headers: [] }, {
    appOrigin: "http://opencode.machine-1.orqella.localhost:9096",
  });
  assert.equal(seen.url, `${hub}/session/1`);
  assert.equal(seen.init.headers.host, "opencode.machine-1.orqella.localhost");
  assert.match(new TextDecoder().decode(result.body), /app-origin-relay\.js/);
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
