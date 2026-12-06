import assert from "node:assert/strict";
import test from "node:test";
import {
  hubCandidates,
  hubCheckLabel,
  normalizeHubUrl,
  stateLabel,
  summarizeNetMap,
} from "../core.js";

test("hub URLs are normalized and remote HTTP is rejected by default", () => {
  assert.equal(normalizeHubUrl("https://hub.tail2be64f.ts.net:9443/"), "https://hub.tail2be64f.ts.net:9443");
  assert.equal(normalizeHubUrl("https://hub.tail2be64f.ts.net:9443/?x=1"), "https://hub.tail2be64f.ts.net:9443");
  assert.equal(normalizeHubUrl("http://127.0.0.1:9477/"), "http://127.0.0.1:9477");
  assert.equal(normalizeHubUrl("http://[::1]:9477/"), "http://[::1]:9477");
  assert.equal(normalizeHubUrl("http://hub-test:8081/", { allowHttp: true }), "http://hub-test:8081");
  assert.throws(() => normalizeHubUrl("http://hub.example.com"), /use https/i);
  assert.throws(() => normalizeHubUrl("https://user:pass@hub.example.com"), /credentials/i);
  assert.throws(() => normalizeHubUrl("file:///tmp/x"), /http or https/i);
  assert.throws(() => normalizeHubUrl("https://hub.example.com/base"), /must not include a path/i);
});

test("state labels explain login and approval states", () => {
  assert.equal(stateLabel("Running"), "running");
  assert.equal(stateLabel("NeedsLogin"), "needs Tailscale login");
  assert.equal(stateLabel("NeedsMachineAuth"), "waiting for tailnet approval");
  assert.equal(stateLabel(""), "not started");
  assert.equal(stateLabel("SomethingNew"), "SomethingNew");
});

test("netmap summaries tolerate strings and partial data", () => {
  const summary = summarizeNetMap(JSON.stringify({
    self: { name: "orchid-scale", addresses: ["100.64.0.4"] },
    peers: [
      { name: "hub", online: true },
      { name: "offline", online: false },
    ],
  }));
  assert.deepEqual(summary, {
    self: "orchid-scale",
    selfAddress: "100.64.0.4",
    peerCount: 2,
    onlineCount: 1,
    peers: [
      { name: "hub", online: true, addresses: [] },
      { name: "offline", online: false, addresses: [] },
    ],
  });
  assert.deepEqual(summarizeNetMap("not json"), {
    self: "",
    peerCount: 0,
    onlineCount: 0,
  });
});

test("hub candidates skip offline peers and deduplicate", () => {
  const candidates = hubCandidates({
    peers: [
      { name: "hub.tail.ts.net.", online: true, addresses: [] },
      { name: "hub.tail.ts.net", online: true, addresses: [] },
      { name: "offline.tail.ts.net.", online: false, addresses: [] },
    ],
  });
  assert.deepEqual(candidates, [
    { name: "hub.tail.ts.net", url: "https://hub.tail.ts.net:9443" },
  ]);
});

test("hub check labels include HTTP status", () => {
  assert.equal(hubCheckLabel({ status: 200, statusText: "OK" }), "HTTP 200 OK");
  assert.equal(hubCheckLabel({ status: 503 }), "HTTP 503");
  assert.equal(hubCheckLabel(null), "not checked");
});
