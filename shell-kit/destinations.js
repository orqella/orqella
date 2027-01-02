// Stable entry destinations are navigation data, never access grants. The
// host must resolve current identity, installation and permissions separately.
export const destinationVersion = 1;
export const destinationFeature = "views.destinations.v1";
const entry = "/__orqella/view/v1";
const identifier = /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,95}$/;
const fields = {
  module: ["version", "hub", "kind", "node", "machine", "module"],
  board: ["version", "hub", "kind", "board"],
  app: ["version", "hub", "kind", "node", "machine", "mount"],
};

function invalid() {
  throw new TypeError("Invalid Orqella destination.");
}

/** Return a frozen, strictly validated copy, without retaining caller data. */
export function destination(value) {
  if (!value || typeof value !== "object" || Array.isArray(value)) invalid();
  const keys = Object.hasOwn(fields, value.kind) && fields[value.kind];
  if (!keys || value.version !== destinationVersion ||
      Object.keys(value).length !== keys.length ||
      keys.some(key => !Object.hasOwn(value, key))) invalid();
  for (const key of keys) {
    if (key !== "version" && (typeof value[key] !== "string" || !identifier.test(value[key]))) invalid();
  }
  // "local" is a routing alias, not a durable machine identity.
  if (value.hub === "local" || value.machine === "local" ||
      (value.kind !== "board" && ((value.node === "local") !== (value.machine === value.hub)))) invalid();
  return Object.freeze(Object.fromEntries(keys.map(key => [key, value[key]])));
}

/** Canonical same-hub path. Feature discovery is required before offering it. */
export function destinationPath(value) {
  const checked = destination(value);
  const query = new URLSearchParams();
  for (const [key, value] of Object.entries(checked)) {
    if (key !== "version") query.set(key, value);
  }
  return `${entry}?${query}`;
}

/** Parse an entry path or absolute browser URL; refuse extra/duplicate data. */
export function readDestination(value) {
  const url = new URL(value, "https://orqella.invalid");
  if (!["http:", "https:"].includes(url.protocol) || url.username || url.password ||
      url.pathname !== entry || url.hash) invalid();
  const values = { version: destinationVersion };
  for (const [key, value] of url.searchParams) {
    if (Object.hasOwn(values, key)) invalid();
    Object.defineProperty(values, key, { value, enumerable: true });
  }
  return destination(values);
}

/** Checks verified identity only. It neither authorizes nor loads a surface. */
export function matchesDestination(value, identity) {
  const checked = destination(value);
  if (!identity || identity.hub !== checked.hub) return false;
  if (checked.kind === "board") return true;
  return identity.node === checked.node && identity.machine === checked.machine;
}

export function supportsDestinations(info) {
  const features = info?.platform?.features;
  return Array.isArray(features) && features.includes(destinationFeature);
}
