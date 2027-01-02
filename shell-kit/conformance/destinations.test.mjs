import assert from "node:assert/strict";
import { test } from "node:test";
import {
  destination, destinationPath, readDestination, matchesDestination, supportsDestinations,
} from "../destinations.js";

const module = { version: 1, hub: "desk", kind: "module", node: "studio", machine: "studio-id", module: "files" };

test("destination entries round-trip with exact hub, route and target identity", () => {
  for (const value of [
    module,
    { ...module, node: "local", machine: "desk" },
    { version: 1, hub: "desk", kind: "board", board: "dashboard-default" },
    { version: 1, hub: "desk", kind: "app", node: "studio", machine: "studio-id", mount: "editor" },
  ]) {
    const path = destinationPath(value);
    assert.ok(path.startsWith("/__orqella/view/v1?"));
    assert.deepEqual(readDestination(path), value);
    assert.deepEqual(readDestination(new URL(path, "https://hub.example:9443")), value);
    assert.equal(Object.isFrozen(readDestination(path)), true);
    assert.equal(destinationPath(readDestination(path)), path);
  }
});

test("entry descriptors never serialize private routes, credentials or extra state", () => {
  for (const field of ["path", "handoff", "token", "session", "draft", "instance", "title"]) {
    assert.throws(() => destinationPath({ ...module, [field]: "private" }), /Invalid/);
  }
  for (const value of [
    null, [], {}, { ...module, version: 2 }, { ...module, kind: "unknown" },
    { ...module, node: "local" }, { ...module, machine: "local" }, { ...module, hub: "local" },
    { ...module, machine: "desk" }, { ...module, module: "../files" },
    { ...module, node: "" }, { ...module, machine: 42 }, { ...module, hub: "h".repeat(97) },
  ]) assert.throws(() => destination(value), /Invalid/);
  const input = { ...module };
  const checked = destination(input);
  input.module = "terminal";
  assert.equal(checked.module, "files");
});

test("entry parsing rejects ambiguous query data and non-entry URLs", () => {
  const path = destinationPath(module);
  for (const value of [
    path + "&module=terminal", path + "&version=1", path + "&path=%2Fprivate",
    path + "&__proto__=value", path + "#private", path.replace("/v1?", "/v2?"),
    path.replace("/v1?", "/v1/?"), "https://user:password@hub.example" + path,
    "file:///__orqella/view/v1", path.replace("module=files", "module=files%2Fother"),
  ]) assert.throws(() => readDestination(value), /Invalid/);
});

test("entry identity matching cannot substitute a namesake or another route", () => {
  assert.equal(matchesDestination(module, { hub: "desk", node: "studio", machine: "studio-id" }), true);
  for (const identity of [
    { hub: "other", node: "studio", machine: "studio-id" },
    { hub: "desk", node: "studio", machine: "replacement" },
    { hub: "desk", node: "local", machine: "studio-id" },
    { hub: "desk", node: "studio" },
  ]) assert.equal(matchesDestination(module, identity), false);
  assert.equal(matchesDestination({ version: 1, hub: "desk", kind: "board", board: "board" }, { hub: "desk" }), true);
  assert.equal(supportsDestinations({}), false);
  assert.equal(supportsDestinations({ platform: { features: "views.destinations.v1" } }), false);
  assert.equal(supportsDestinations({ platform: { features: {} } }), false);
  assert.equal(supportsDestinations({ platform: { features: ["views.destinations.v1"] } }), true);
});
