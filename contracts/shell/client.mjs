// Appended to the generated private route table in contracts/client.js.
import { HubError } from "../kit.js";

export async function call(hub, id, options = {}) {
  if (typeof id !== "string" || !Object.hasOwn(registry, id)) {
    throw new HubError("unsupported", "Unknown dashboard operation");
  }
  const [method, template, request, response, fields = {}, required = []] = registry[id];
  const { params = {}, query = {}, body, review, signal, limit, timeoutMs, range, onChunk } = options;
  const names = new Set();
  let path = template.replace(/\{(\w+)\}/g, (_, name) => {
    names.add(name);
    const value = params[name];
    if (!Object.hasOwn(params, name) || typeof value !== "string" || !value ||
        value === "." || value === ".." || /[/\\%\p{Cc}\p{Cs}]/u.test(value) ||
        (name === "profile" && !["desktop", "mobile"].includes(value))) {
      throw new HubError("identifier", `Invalid ${name}`);
    }
    return encodeURIComponent(value);
  });
  if (Object.keys(params).length !== names.size) throw new HubError("scope", "Unexpected path parameter");
  const binary = request === "application/gzip" || request === "application/zip";
  const file = response === "application/octet-stream" || response === "application/zip";
  if ((!request && body !== undefined) || (request && (!body || typeof body !== "object" || Array.isArray(body))) ||
      binary !== (body instanceof Uint8Array) ||
      (review !== undefined && id !== "products.package" && id !== "products.publisher") ||
      (binary && body.byteLength > 64 * 1024 * 1024) ||
      (range !== undefined && response !== "application/octet-stream") ||
      (!file && onChunk !== undefined)) throw new HubError("options", "Invalid operation options");
  const search = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) {
    if (!Object.hasOwn(fields, key) || typeof value !== "string" ||
        (fields[key].enum && !fields[key].enum.includes(value))) {
      throw new HubError("options", "Invalid operation query");
    }
    search.set(key, value);
  }
  if (required.some(key => !search.get(key))) throw new HubError("options", "Missing operation query");
  if (search.size) path += `?${search}`;
  if (file) return hub.stream(path, { signal, limit, timeoutMs, range, onChunk });
  return hub.request(path, { method, body, review, signal, limit, timeoutMs });
}
