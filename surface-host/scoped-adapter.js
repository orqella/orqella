// Trusted top-level injection only. Modules live on isolated origins and
// cannot define or replace this non-configurable host-window property.
import { destination } from "./destinations.js";

export const SCOPED_ADAPTER_KEY = "__orqellaScopedHostV1";
const keys = ["version", "owner", "origin", "destination", "moduleOriginSuffix", "transport", "moduleTransport", "attach"];
const exact = (value, allowed) => value && typeof value === "object" && !Array.isArray(value)
  && Object.getPrototypeOf(value) === Object.prototype
  && Object.isFrozen(value) && Object.keys(value).length === allowed.length
  && allowed.every(key => Object.hasOwn(value, key));
const suffix = /^(?:\.[a-z0-9][a-z0-9-]*)+$/i;

function invalid(message = "The injected scoped host adapter is not trusted.") {
  throw new Error(message);
}

/** Returns null only when no adapter was injected. Any present malformed or
 * foreign adapter is an error; callers must not fall back to the Home host. */
export function readScopedHost(host = globalThis) {
  const property = Object.getOwnPropertyDescriptor(host, SCOPED_ADAPTER_KEY);
  if (!property) return null;
  if (!Object.hasOwn(property, "value") || property.configurable || property.writable) invalid();
  const adapter = property.value;
  if (host.top !== host || !exact(adapter, keys) || adapter.version !== 1 ||
      adapter.owner !== host || adapter.origin !== host.location.origin) invalid();
  if (typeof adapter.moduleOriginSuffix !== "string" || !suffix.test(adapter.moduleOriginSuffix) ||
      typeof adapter.transport !== "function" || typeof adapter.attach !== "function" ||
      !exact(adapter.moduleTransport, ["fetch", "socket"]) ||
      typeof adapter.moduleTransport.fetch !== "function" ||
      typeof adapter.moduleTransport.socket !== "function") invalid();
  const entry = destination(adapter.destination);
  if (entry.kind !== "module" || entry.node !== "local") {
    throw new Error("This app host currently supports local module views only.");
  }
  return Object.freeze({
    destination: entry,
    moduleOriginSuffix: adapter.moduleOriginSuffix,
    transport: (...args) => adapter.transport(...args),
    moduleTransport: Object.freeze({
      fetch: (...args) => adapter.moduleTransport.fetch(...args),
      socket: (...args) => adapter.moduleTransport.socket(...args),
    }),
    attach: control => adapter.attach(control),
  });
}
