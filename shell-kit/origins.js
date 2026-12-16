import { sharedConnect } from "./kit.js";

const SHARED_ASSETS = new Set([
  "/assets/theme.css",
  "/assets/module.css",
  "/assets/logo.png",
]);
const SHARED_PREFIXES = ["/assets/themes/"];

export function cleanPath(value) {
  if (typeof value !== "string" || !value.startsWith("/")) return "";
  if (value.startsWith("//")) return "";
  if (value.includes("\\") || value.includes("\0")) return "";
  if ([...value].some((character) => character.charCodeAt(0) < 0x20)) return "";
  const raw = value.split("?", 1)[0];
  if (raw.split("/").some((part) => part === ".." || part === ".")) return "";
  // URL parsers normalize encoded dot segments, and the daemon may decode
  // the path again. Reject encoded traversal before it reaches fetch().
  let decoded = raw;
  for (let pass = 0; pass < 2 && decoded.includes("%"); pass += 1) {
    if (/%(?:2f|5c)/i.test(decoded)) return "";
    let next;
    try { next = decodeURIComponent(decoded); } catch (_) { return ""; }
    if (next === decoded) break;
    decoded = next;
  }
  if (/[%\\\x00-\x1f]/.test(decoded)) return "";
  if (decoded.split("/").some((part) => part === ".." || part === ".")) return "";
  return value;
}

function brokerPathAllowed(module, requestPath) {
  if (!module) return false;
  const clean = cleanPath(requestPath);
  if (!clean) return false;
  let url;
  try { url = new URL(clean, "https://module.invalid"); } catch (_) { return false; }
  const path = url.pathname;
  if (SHARED_ASSETS.has(path)) return true;
  if (SHARED_PREFIXES.some((prefix) => path.startsWith(prefix))) return true;
  const id = encodeURIComponent(module.id);
  const local = `/m/${id}`;
  if (path === local || path.startsWith(`${local}/`)) return true;
  if (module.remote_node) {
    const remote = `/n/${encodeURIComponent(module.remote_node)}/m/${id}`;
    if (path === remote || path.startsWith(`${remote}/`)) return true;
  }
  return false;
}

export function brokerTargetPath(module, requestPath) {
  if (!module || !brokerPathAllowed(module, requestPath)) return "";
  let url;
  try { url = new URL(requestPath, "https://module.invalid"); } catch (_) { return ""; }
  const id = encodeURIComponent(module.id);
  const local = `/m/${id}`;
  const path = url.pathname;
  // Shared styles always come from the hub. The broker's own privileged
  // session must not include the user's private override in a module.
  if (path === "/assets/theme.css") return `/assets/themes/current.css${url.search}`;
  if (path.startsWith("/assets/")) return `${path}${url.search}`;
  if (module.remote_node) {
    const remote = `/n/${encodeURIComponent(module.remote_node)}/m/${id}`;
    if (path === remote || path.startsWith(`${remote}/`)) {
      return `${path}${url.search}`;
    }
    if (path === local || path.startsWith(`${local}/`)) {
      return `/n/${encodeURIComponent(module.remote_node)}${path}${url.search}`;
    }
    return "";
  }
  return `${path}${url.search}`;
}

export function brokerWsTargetPath(module, requestPath) {
  const target = brokerTargetPath(module, requestPath);
  if (!target) return "";
  let url;
  try { url = new URL(target, "https://module.invalid"); } catch (_) { return ""; }
  const id = encodeURIComponent(module.id);
  const local = `/m/${id}`;
  const remote = module.remote_node
    ? `/n/${encodeURIComponent(module.remote_node)}/m/${id}`
    : "";
  const prefix = remote && url.pathname.startsWith(remote)
    ? remote
    : url.pathname.startsWith(local) ? local : "";
  if (!prefix) return "";
  const rest = url.pathname.slice(prefix.length);
  if (rest !== "/ws" && !rest.startsWith("/ws/")) return "";
  return target;
}

/** Each host owns its partition; no sessionStorage or parent-window state. */
export function createOriginPolicy(adapter = {}, env = globalThis) {
  const shared = sharedConnect(adapter, env);
  const params = new URLSearchParams(env.location.search);
  const required = () => adapter.requireIsolation === true;
  const usable = module => !!originFor(module) || !required();
  const partitions = new Map();
  function originFor(module) {
    if (!module || params.get("moduleOrigins") === "0") return "";
    const { hostname, protocol, port, origin } = env.location;
    const node = module.remote_node || "local";
    const label = module.browser_origin_id;
    if (!/^m-[a-f0-9]{16}$/.test(label)) return "";
    const local = ["127.0.0.1", "localhost", "orqella.localhost"].includes(hostname);
    const ua = env.navigator?.userAgent || "";
    const safari = /Safari\//.test(ua) && !/Chrome|Chromium|CriOS|Edg|OPR|Firefox|FxiOS/i.test(ua);
    let suffix = adapter.moduleOriginSuffix;
    if (!suffix && (!adapter.client || adapter.client === "browser") && local && (params.get("moduleOrigins") === "1" ||
        (!safari && module.frame_origins?.length))) suffix = ".modules.orqella.localhost";
    if (!suffix || !/^(?:\.[a-z0-9][a-z0-9-]*)+$/i.test(suffix)) return "";
    if (!partitions.has(node)) {
      const bytes = env.crypto.getRandomValues(new Uint8Array(12));
      partitions.set(node, Array.from(bytes, b => b.toString(16).padStart(2, "0")).join(""));
    }
    const url = new URL(`${protocol}//${label}-${partitions.get(node)}${suffix}${port ? `:${port}` : ""}`);
    return url.origin !== origin && ["http:", "https:"].includes(url.protocol) ? url.origin : "";
  }

  function frameSrc(module, surface, path, nonce) {
    const origin = originFor(module);
    if (!origin) return "";
    const url = new URL("/module-bootstrap.html", origin);
    url.searchParams.set("module", module.id);
    url.searchParams.set("surface", surface || "page");
    url.searchParams.set("nonce", nonce || "");
    if (module.remote_node) url.searchParams.set("node", module.remote_node);
    if ((surface || "page") === "page" && path) {
      url.searchParams.set("path", path.startsWith("/") ? path : `/${path}`);
    }
    // The hash is a fallback for browsers that reject history.replaceState on
    // the module document. The SDK reads the same nonce from location.hash.
    url.hash = `#__orqella_frame=${encodeURIComponent(nonce || "")}`;
    return url.toString();
  }

  function sandbox(isolated) {
    return isolated || shared
      ? "allow-scripts allow-same-origin allow-forms allow-popups"
      : "allow-scripts allow-forms allow-popups";
  }

  function messageOrigin(module) {
    return originFor(module) || (required() ? "" : shared ? env.location.origin : "null");
  }

  function messageOriginAllowed(module, origin) {
    return !!origin && origin === messageOrigin(module);
  }

  return Object.freeze({
    required,
    usable,
    originFor,
    frameSrc,
    sandbox,
    brokerPathAllowed,
    brokerTargetPath,
    brokerWsTargetPath,
    messageOriginAllowed,
    messageOrigin,
  });
}
