// First-party source checks only. Never run a dashboard candidate in this
// process. Boot the shipped adapter with the minimum native environment.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import vm from "node:vm";
import { checkSource } from "../../shell-kit/conformance/boundaries.mjs";
import { protocols } from "./protocols.mjs";

const { adapter } = protocols;
const base = ["client", "version"];
const mobile = ["appUnavailable", "switchHub", "openConnectionSettings", "disconnect",
  "keepScreenOn", "backgroundKeepAlive", "setKeepScreenOn", "setBackgroundKeepAlive",
  "setPullToRefresh", "download", "openExternal", "dashboardChoice", "pagePreference"];
const cases = {
  desktop: ["resolveApp", "registerFrame", "fullscreen", "notify", "settings", "openExternal"],
  shortcut: ["createFocusShortcut", "appLauncher"],
  bookmark: ["setFocusTarget"],
  windowed: ["focusApp", "openApp", "verifiedHandoff", "appWindows"],
  remembered: ["rememberedModuleViews", "rememberedModuleAvailability", "listRememberedModules",
    "statusRememberedModule", "reviewRememberedModule", "confirmRememberedModule", "reconcileRememberedModule",
    "cancelRememberedModule", "openRememberedModule", "forgetRememberedModule", "retryRememberedModuleForget"],
  connect: ["sharedOrigin", "transportId", "basePath", "resolveApp", "documentUrl"],
  mobile: [...mobile, "resolveApp", "focusApp", "openApp", "verifiedHandoff", "appWindows"],
  simulated: ["requireIsolation", "moduleOriginSuffix"],
};
assert.deepEqual(new Set(Object.values(cases).flat()), new Set([...adapter.operations, ...adapter.flags]),
  "New or removed adapter members require an explicit client case");

export function verifyBridge(source, client, enabled = true, nativeView = false, shortcuts = false, remembered = false) {
  const kind = ["android", "ios"].includes(client) ? "mobile" : client;
  checkSource(client, source, "bridge", adapter);
  const window = new EventTarget();
  window.top = window;
  const location = new URL("http://127.0.0.1:41000/");
  const parent = { __orqellaConnectFrame: () => ({ sharedOrigin: enabled, transportId: "fixture", basePath: "/fixture/",
    ...(shortcuts && { setFocusTarget() {} }) }) };
  if (kind === "desktop") source = source.replaceAll("__SHORTCUT__", shortcuts ? "linux" : "");
  const config = { client, origin: location.origin, apps: enabled, keepScreenOn: false, backgroundKeepAlive: false };
  vm.runInNewContext(kind === "mobile" ? `${source}(${JSON.stringify(config)});` : source,
    { window, location, parent, URL, navigator: { serviceWorker: new EventTarget() } }, { timeout: 1000 });
  const bridge = window.OrqellaClient;
  assert.equal(bridge?.version, adapter.version);
  assert.equal(bridge.client, client);
  assert.ok(Object.isFrozen(bridge));
  const property = Object.getOwnPropertyDescriptor(window, "OrqellaClient");
  assert.ok(property.value === bridge && !property.writable && !property.configurable, `${client}: replaceable adapter`);
  const expected = [...(kind === "mobile" && !enabled ? mobile : cases[kind])];
  if (kind === "desktop" && nativeView) expected.push(...cases.windowed);
  if (kind === "desktop" && remembered) expected.push(...cases.remembered);
  if (shortcuts) expected.push(...(kind === "desktop" ? cases.shortcut : cases.bookmark));
  assert.deepEqual(Reflect.ownKeys(bridge).sort(), [...base, ...expected].sort(), `${client}: adapter drift`);
  for (const key of expected) assert.equal(typeof bridge[key] === "function", adapter.operations.includes(key), key);
  assert.deepEqual(Object.getOwnPropertyNames(window).sort(),
    ["top", "OrqellaClient", ...kind === "mobile" ? ["__orqellaMobileReply"] : []].sort(), `${client}: hidden window property`);
}

export async function checkClient(kind, root) {
  const source = path => readFile(join(root, path), "utf8");
  const paths = {
    desktop: ["client/crates/orqella-desktop-gateway/src/adapter.js", "client/crates/orqella-desktop-gateway/src/lib.rs",
      "client/desktop/src-tauri/src/lib.rs", "client/crates/orqella-desktop-gateway/src/app_view.rs",
      "client/desktop/src-tauri/src/app_view.rs", "client/crates/orqella-desktop-gateway/src/remembered_modules.rs",
      "client/desktop/src-tauri/src/remembered_modules.rs"],
    connect: ["connect/gateway-app-resolver.js", "connect-sw.js", "connect/gateway-core.js"],
    mobile: ["adapter/mobile.js", "android/app/src/main/java/dev/orqella/mobile/MainActivity.kt",
      "ios/OrqellaMobile/ContentView.swift"],
  };
  const [script, ...wrappers] = paths[kind];
  const bridge = await source(script);
  if (kind === "desktop") {
    verifyBridge(bridge, kind);
    verifyBridge(bridge.replace("__APP_VIEW__", "yes"), kind, true, true, true);
    verifyBridge(bridge.replace("__REMEMBERED_MODULE_VIEWS__", "yes"), kind, true, false, false, true);
    verifyBridge(bridge.replace("__APP_VIEW__", "yes").replace("__REMEMBERED_MODULE_VIEWS__", "yes"),
      kind, true, true, true, true);
    for (const file of ["control", "open-app", "shortcut", "reconnect"]) {
      const name = `src/assets/${file}.js`;
      checkSource(name, await source(name), "controller", adapter);
    }
  } else {
    if (kind === "connect") verifyBridge(bridge, kind, true, false, true);
    for (const client of kind === "mobile" ? ["android", "ios"] : ["connect"]) {
      for (const enabled of [true, false]) verifyBridge(bridge, client, enabled);
    }
  }
  for (const path of wrappers) checkSource(path, await source(path), "bridge", adapter);
  console.log(`Checked ${kind} adapter exports, wrappers and dashboard independence.`);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  await checkClient(process.argv[2], resolve(process.argv[3]));
}
