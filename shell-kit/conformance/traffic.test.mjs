import assert from "node:assert/strict";
import { test } from "node:test";
import { trafficRecorder } from "./traffic.mjs";

test("route audit rejects privileged, retired and misrouted calls without recording values", async () => {
  for (const [client, path, method, headers, expected] of [
    ["browser", "/api/v1/trusted-keys", "POST", {}, "Unexpected keys.add"],
    ["browser", "/api/v1/peer/modules", "GET", {}, "Unexpected peer."],
    ["browser", "/api/v1/config/agent", "POST", {}, "Unexpected config.agent"],
    ["browser", "/__orqella/native/shim/fixture-secret", "GET", {}, "Unexpected desktop.shim"],
    ["desktop", "/__orqella/native/app-origin", "POST", {}, "desktop.app-origin: missing X-Orqella-Native"],
    ["desktop", "/__orqella/native/app-view", "POST", {}, "desktop.app-view: missing X-Orqella-Native"],
    ["browser", "/__orqella/native/app-view", "POST", {}, "Unexpected desktop.app-view"],
    ["desktop", "/__orqella/native/test-download", "GET", {}, "Unexpected desktop.test-download"],
    ["connect", "/api/v1/info?__orqella_app=fixture-secret", "GET", {}, "Connect marker reached daemon"],
    ["browser", "/api/v1/nodes/peer/capabilities", "GET", {}, "nodes.capabilities: missing X-Orqella"],
    ["browser", "/api/v1/info?extra=fixture-secret", "GET", {}, "hub.info: unknown query parameter"],
    ["browser", "/api/v1/info", "POST", {}, "Unexpected operation"],
  ]) {
    let finish;
    const record = await trafficRecorder({ after: fn => { finish = fn; } }, client, []);
    record(new URL(path, "http://localhost"), method, headers);
    assert.throws(finish, error => error.actual?.some(message => message.startsWith(expected)) &&
      !JSON.stringify(error.actual).includes("fixture-secret"));
  }
});
