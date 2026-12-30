// No dependencies. Emit the full audience inventory separately from the
// contract that a privileged dashboard is allowed to call.
import assert from "node:assert/strict";
import { mkdir, readFile, readdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { hostMethods } from "../../shell-kit/surfaces.js";
import { approval, query, schemas, wire } from "./http.mjs";
import { documents, examples, responses as replyExamples } from "./examples.mjs";
import { protocols, verifyProtocols } from "./protocols.mjs";
import { describeBehavior } from "./behavior.mjs";
import { checkClient } from "./adapters.mjs";

const root = fileURLToPath(new URL("../../", import.meta.url));
await checkClient("desktop", root);
const out = process.argv[2] || join(root, "target/shell-contract");
const text = await readFile(new URL("routes.txt", import.meta.url), "utf8");
const routes = new Map();
const ids = new Set();
const types = {
  html: "text/html", js: "application/javascript", css: "text/css", json: "application/json",
  asset: "*/*", stream: "application/octet-stream", ws: "websocket", zip: "application/zip", empty: null,
};
const auth = {
  shell: "session", admin: "local-admin-token", public: "none", bootstrap: "local-proof", native: "native-code",
  entry: "single-use-local-entry",
  serve: "verified-serve", paired: "paired-client", pairing: "pair-code",
  chooser: "session-for-installed", document: "session", transport: "module-transport",
  socket: "scoped-ws-token", media: "media-capability", resource: "session-for-html",
  peer: "paired-or-fleet", management: "session", mcp: "mcp-token", app: "scoped-app-grant-or-privileged-transport",
  privateGateway: "private-pairing-session",
};
const writes = new Set(["POST", "PUT", "DELETE", "PATCH"]);
const checks = new Set(["daemon.check", "daemon.checkNode", "shell.check", "shell.checkNode",
  "peer.check", "peer.shellCheck", "nodes.capabilities", "apps.status", "nodes.probe", "nodes.refresh",
  "shell.fleet", "daemon.fleet", "catalog.list", "nodes.catalog",
  "private.appTarget", "private.binding", "private.mailboxKeys"]);
for (const line of text.trim().split("\n")) {
  if (!line || line.startsWith("#")) continue;
  const [method, path, id, policy, profile, representation, ...extra] = line.split(/\s+/);
  const key = `${method} ${path}`;
  const audience = policy.replace(/\+$/, "");
  assert.ok(!routes.has(key) && !ids.has(id), `Duplicate: ${line}`);
  assert.ok(Object.hasOwn(auth, audience) && Object.hasOwn(types, representation) && !extra.length, line);
  ids.add(id);
  const mutate = writes.has(method);
  const headers = {};
  if (audience === "bootstrap") headers["X-Orqella-Bootstrap"] = "<private>";
  if (audience === "entry") headers["X-Orqella-Local-Entry"] = "<private>";
  if (policy.endsWith("+") || (mutate && path.startsWith("/api/") && audience !== "peer") ||
      ["native", "serve"].includes(audience)) headers["X-Orqella"] = "1";
  const scope = audience === "peer" ? "peer" : path.includes("{node}") || id === "peers.sync" || id === "dashboards.copy" ? "target" :
    ["daemon.check", "daemon.applyFleet", "daemon.fleet", "shell.applyFleet", "shell.fleet", "dashboards.sync", "dashboards.syncFleet", "dashboards.syncRetry"].includes(id) ? "fleet" : "hub";
  const effect = method === "ANY" ? "delegated" : checks.has(id) ? "probe" : mutate ? "mutation" :
    ["stream", "ws"].includes(representation) ? "stream" : id === "dashboards.list" ? "seed-if-missing" : "read";
  routes.set(key, { id, method, path, owner: "daemon", audience, auth: auth[audience], headers,
    profile, scope, effect, response: path.startsWith("/__orqella/") && representation === "js" ? "text/javascript" : types[representation],
    request: id === "private.binding" ? types.json :
      !mutate || method === "DELETE" || ["bootstrap", "serve", "entry"].includes(audience) ? null :
      id === "products.package" ? "application/gzip" : id.endsWith(".import") ? "application/zip" : types.json,
    retry: effect === "read" ? "explicit" : "never-automatically",
    cancellation: mutate ? "outcome-unknown-reconcile" : "discard-response",
    cache: id === "assets.get" ? "immutable-only-for-pinned-assets" : "no-store",
  });
}

// Accept only literal paths and simple method chains. A new router shape is
// a review event, never a reason to skip a route.
const files = ["http.rs", ...(await readdir(join(root, "src/http"))).filter(f => f.endsWith(".rs")).map(f => `http/${f}`)];
const implemented = new Set();
for (const file of files) {
  const source = await readFile(join(root, "src", file), "utf8");
  // Only recognize a literal body limit on the whole method router. Keep
  // other layers subject to the unrecognized-registration check below.
  const calls = source.matchAll(/\.route\(\s*"([^"]+)",\s*((?:\.?(?:get|post|put|delete|patch|any)\([\w:]+\)\s*)+)(?:\.layer\(DefaultBodyLimit::max\((\d+)\)\))?,?\s*\)/g);
  let count = 0;
  for (const [, path, handlers, bodyLimit] of calls) {
    count++;
    for (const [, verb, handler] of handlers.matchAll(/(\w+)\(([\w:]+)\)/g)) {
      const key = `${verb.toUpperCase()} ${path}`;
      assert.ok(!implemented.has(key) && routes.has(key), `Unclassified or duplicate: ${key}`);
      implemented.add(key);
      routes.get(key).handler = handler;
      if (bodyLimit && routes.get(key).request) routes.get(key).maxBufferedRequest = Number(bodyLimit);
    }
  }
  assert.equal(count, [...source.matchAll(/\.route\s*\(/g)].length, `${file}: unrecognized registration`);
  const services = [...source.matchAll(/\.nest_service\(\s*"([^"]+)"/g)];
  assert.equal(services.length, [...source.matchAll(/\.nest_service\s*\(/g)].length, `${file}: nonliteral service`);
  assert.doesNotMatch(source, /\.(?:fallback|fallback_service|route_service|nest)\s*\(/, `${file}: review dynamic router`);
  for (const [, path] of services) {
    assert.ok(!implemented.has(`ANY ${path}`) && routes.has(`ANY ${path}`), `Unclassified or duplicate service: ${path}`);
    implemented.add(`ANY ${path}`);
  }
}
assert.deepEqual([...routes.keys()].filter(key => !implemented.has(key)), [], "Stale route definitions");
const transport = await readFile(join(root, "client/crates/orqella-desktop-transport/src/lib.rs"), "utf8");
const nativeCalls = [...transport.matchAll(/\.(get|post)\(format!\("\{base\}(\/api\/[^"]+)"\)\)/g)];
assert.ok(nativeCalls.length >= 3);
for (const [call, verb, path] of nativeCalls) {
  const op = routes.get(`${verb.toUpperCase()} ${path}`);
  assert.ok(op && ["pairing.claim", "pairing.native", "tailnet.status"].includes(op.id), "Unclassified native call");
  if (op.headers["X-Orqella"]) assert.ok(transport.includes(`${call}\n        .header("X-Orqella", "1")`), "Native marker drift");
}

const operations = [...routes.values()];
for (const op of operations) {
  if (op.response === null) {
    op.statuses = ["204"];
    op.delivery = "no-content";
  } else if (op.response === types.ws) {
    op.statuses = ["101", "default"];
    op.delivery = "websocket";
    op.cancellation = "close-socket";
  } else if (op.response === types.stream && op.method === "GET") {
    op.statuses = ["200", "206", "416", "default"];
    op.delivery = "byte-stream";
    op.cancellation = "abort-and-discard-incomplete-file";
    op.range = "optional-single-byte-range";
  } else if (op.response === types.zip) {
    op.delivery = "complete-archive";
  } else if (op.method === "ANY" && ["app", "peer"].includes(op.audience)) {
    op.delivery = "upstream-http-or-websocket";
    op.conditional = "upstream";
  }
  if (op.method === "GET") op.conditional = "no-304-contract";
  if (op.id === "app.redirect") {
    op.delivery = "permanent-redirect";
    op.statuses = ["308", "default"];
    delete op.conditional;
  }
  if (op.id === "launch") op.alternateResponse = { "node-only": "application/json" };
  if (op.id === "assets.get") op.cacheControl = {
    "_shell/{snapshot}/{*path}": "private, max-age=31536000, immutable",
    "missing snapshot": "no-store", "themes/current.css": "no-store", other: "no-cache",
  };
  if (op.audience === "document" || op.audience === "resource") {
    op.cacheControl = { "text/html": "no-store", other: "no-cache" };
  }
  if (op.audience === "transport" || ["theme.active", "session.status", "recovery.index"].includes(op.id)) {
    op.cacheControl = "no-store";
  }
  if (op.audience === "app" || ["downloads.file", "downloads.bare", "nodes.download"].includes(op.id)) {
    op.cacheControl = "private, no-store";
  }
}
const retired = {
  "pins.unchecked": "pins.save",
  "config.agent": "config.agentEdit",
  "modules.config": "nodes.config.checked", "nodes.config": "nodes.config.checked",
  "modules.permissions": "nodes.permissions.reviewed", "nodes.permissions": "nodes.permissions.reviewed",
  "peer.permissions": "peer.permissions.reviewed", "peer.config": "peer.config.checked",
};
const aliases = {
  "peer.applyAlias": "peer.apply", "peer.shellApplyAlias": "peer.shellApply", "peer.sync": "peer.syncChecked",
  "daemon.applyAliasFleet": "daemon.applyFleet", "daemon.applyAliasNode": "daemon.applyNode",
  "shell.applyAliasFleet": "shell.applyFleet", "shell.applyAlias": "shell.apply",
};
for (const [id, replacement] of Object.entries({ ...retired, ...aliases })) {
  const operation = operations.find(op => op.id === id);
  assert.ok(operation && ids.has(replacement), `Stale replacement: ${id} → ${replacement}`);
  operation.deprecated = true;
  if (aliases[id]) assert.equal(operation.handler, operations.find(op => op.id === replacement).handler, `Alias drift: ${id}`);
  operation.replacement = replacement;
  operation.retirement = "Retain path until next HTTP major; never use for fallback.";
  if (retired[id]) {
    assert.match(operation.handler, /unchecked/);
    operation.effect = "reject";
    operation.status = 428;
    operation.request = null;
  }
}
const dashboard = operations.filter(op => op.audience === "shell");
const client = dashboard.filter(op => !op.deprecated);
for (const op of dashboard) {
  assert.ok(Object.hasOwn(protocols.profiles, op.profile), `Unknown profile: ${op.profile}`);
  if (!wire.get(aliases[op.id] ?? op.id)?.body) op.request = null;
}
describeBehavior(operations);
assert.deepEqual([...wire.keys()].sort(), client.map(op => op.id).sort(), "Dashboard schema coverage");
for (const id of [...Object.keys(query), ...Object.keys(approval), ...Object.keys(examples)]) assert.ok(wire.has(id), id);
const ref = name => ({ $ref: `#/components/schemas/${name}` });
const failure = description => ({ description, headers: {
  "X-Orqella-Error": { schema: ref("ErrorCode"), description: "Optional stable code for text errors. Takes precedence over body code." },
}, content: {
  "text/plain": { schema: { type: "string" } }, "application/json": { schema: ref("Failure") },
} });
const api = { openapi: "3.1.0", info: { title: "Orqella dashboard HTTP", version: "1.1" },
  components: { schemas, securitySchemes: { dashboard: { type: "apiKey", in: "cookie", name: "orqella_session" } } }, paths: {} };
for (const [name, [example, ...invalid]] of Object.entries(documents)) {
  assert.ok(Object.hasOwn(schemas, name) && invalid.length, name);
  Object.assign(schemas[name], { examples: [example], "x-invalid-examples": invalid });
}
api.paths["/__orqella/session"] = { get: {
  operationId: "session.status", security: [], tags: ["core"], responses: {
    200: { description: "Passive session check. Never establishes a session.",
      content: { [types.json]: { schema: ref("SessionStatus") } } },
  },
} };
for (const operation of dashboard) {
  const { path, method, id, headers, profile, response } = operation;
  const contract = wire.get(aliases[id] ?? id);
  const { body, result, feature } = contract ?? {};
  if (feature) operation.feature = feature;
  if (approval[id]) operation.approvalHeaders = approval[id];
  if (query[id]) operation.query = query[id];
  if (aliases[id]) operation.scope = operations.find(op => op.id === aliases[id]).scope;
  const range = response === types.stream;
  const parameters = [...path.matchAll(/\{(\w+)\}/g)].map(([, name]) =>
    ({ in: "path", name, required: true, schema: name === "profile" ? { enum: ["desktop", "mobile"] } :
      { type: "string", minLength: 1, pattern: "^(?!\\.{1,2}$)[^/\\\\%\\u0000-\\u001f\\u007f-\\u009f]+$" } }));
  for (const [name, schema] of Object.entries(query[id]?.properties ?? {})) {
    parameters.push({ in: "query", name, required: query[id].required.includes(name), schema });
  }
  for (const [name, value] of Object.entries(headers)) {
    parameters.push({ in: "header", name, required: true, schema: { type: "string", const: value } });
  }
  parameters.push({ in: "header", name: "X-Orqella-Session-Revision", schema: ref("Digest"),
    description: "Compare with the authorized browser session. Not a credential." });
  for (const [name, schema] of Object.entries(approval[id] ?? {})) {
    parameters.push({ in: "header", name, schema, description: id === "products.publisher"
      ? "Omit to preview. Send the reviewed digest to approve only this publisher channel and release."
      : "Omit all to preview. Send archive digest and registry revision together; add generation only for exact repair." });
  }
  if (range) parameters.push({ in: "header", name: "Range", schema: { type: "string", pattern: "^bytes=[0-9]+-[0-9]*$" } });
  const responses = {
    401: failure("Session missing or expired."), 403: failure("Caller, request marker or operation denied."),
    default: failure("Failure; some handlers return an empty body. Reconcile uncertain mutations."),
  };
  if (operation.status === 428) responses[428] = failure(`Use ${operation.replacement}.`);
  else {
    const content = { [range ? "*/*" : response]: { schema: result } };
    responses[200] = { description: "Inspect per-target and RPC outcomes as well as HTTP status.", content };
    if (range) {
      responses[200].description = "Attachment with upstream media type. A server may ignore Range and return a complete file.";
      responses[206] = { description: "Inclusive byte range.", content, headers: {
        "Content-Range": { required: true, schema: { type: "string" } },
      } };
      responses[416] = failure("Range not satisfiable.");
    }
    if (operation.effect === "mutation") {
      responses[400] = failure("Invalid request or review.");
      responses[409] = failure("Conflict; re-read before deciding how to proceed.");
      responses[428] = failure("Required precondition missing.");
    }
    if (operation.buildFeature === "private-route" && body) {
      responses[413] = failure("Request exceeds the wire byte limit.");
    }
    if (id === "private.network") responses[422] = failure("Stored network settings cannot be loaded.");
    if (id === "private.invitation") responses[410] = failure("No current invitation; stage a new one.");
  }
  operation.statuses = Object.keys(responses);
  operation.contract = `#/paths/${path.replaceAll("/", "~1")}/${method.toLowerCase()}`;
  const methods = api.paths[path] ??= {};
  methods[method.toLowerCase()] = {
    operationId: id, tags: [profile], security: [{ dashboard: [] }], parameters,
    "x-orqella-feature": feature, "x-orqella-scope": operation.scope,
    "x-orqella-limits": operation.limits, "x-orqella-precondition": operation.precondition,
    "x-orqella-idempotency": operation.idempotency, "x-orqella-retry": operation.retry,
    "x-orqella-cancellation": operation.cancellation,
    ...(body ? { requestBody: { required: true, content: { [operation.request]: { schema: body } } } } : {}),
    responses,
  };
  const requestCases = examples[aliases[id] ?? id];
  if (requestCases) {
    const [value, ...invalid] = requestCases;
    assert.ok(invalid.length, `Missing invalid request: ${id}`);
    const media = methods[method.toLowerCase()].requestBody.content[types.json];
    media.examples = { request: { value } };
    media["x-invalid-examples"] = invalid;
  }
  if (operation.deprecated) {
    const target = methods[method.toLowerCase()];
    target.deprecated = true;
    target.description = `Use ${operation.replacement}. ${operation.retirement}`;
  }
}
const byId = new Map(Object.values(api.paths).flatMap(path => Object.values(path)).map(op => [op.operationId, op]));
const binaryInputs = new Set(["modules.import", "products.package"]);
const binaryOutputs = new Set(["modules.export", "nodes.export", "downloads.bare", "downloads.file", "nodes.download"]);
for (const name of Object.keys(replyExamples)) assert.ok(byId.has(name), `Stale response fixture: ${name}`);
for (const [name, operation] of byId) {
  if (retired[name]) continue;
  if (operation.requestBody && !binaryInputs.has(name)) {
    assert.ok(operation.requestBody.content[types.json]?.examples, `Missing request cases: ${name}`);
  }
  if (binaryOutputs.has(name)) {
    assert.ok(Object.values(operation.responses[200].content).some(m => m.schema.format === "binary"), name);
    continue;
  }
  const [value, ...invalid] = replyExamples[aliases[name] ?? name] ?? [];
  const media = operation.responses[200]?.content[types.json];
  assert.ok(media && invalid.length, `Missing response cases: ${name}`);
  media.examples = { success: { value } };
  media["x-invalid-examples"] = invalid;
}
await mkdir(out, { recursive: true });
// The optional generated module contains only callable dashboard operations,
// never peer, transport, MCP, native or proof-exchange routes.
const table = Object.fromEntries(client.map(op => [op.id, [op.method, op.path, op.request, op.response,
  ...(op.query ? [op.query.properties, op.query.required] : [])]]));
const runtime = await readFile(new URL("client.mjs", import.meta.url), "utf8");
await writeFile(join(out, "client.js"), `const registry = ${JSON.stringify(table)};\n${runtime}`);
function ts(schema) {
  if (schema.$ref) {
    const name = schema.$ref.split("/").at(-1);
    assert.ok(Object.hasOwn(schemas, name), schema.$ref);
    return name;
  }
  if (Object.hasOwn(schema, "const")) return JSON.stringify(schema.const);
  if (schema.enum) return schema.enum.map(v => JSON.stringify(v)).join(" | ");
  if (schema.anyOf || schema.oneOf) return (schema.anyOf || schema.oneOf).map(ts).join(" | ");
  if (schema.type === "integer") return "number";
  if (schema.type === "array") return `Array<${ts(schema.items)}>`;
  if (schema.type === "object") {
    if (!schema.properties) return `Record<string, ${ts(schema.additionalProperties)}>`;
    const fields = Object.entries(schema.properties).map(([name, value]) =>
      `${name}${schema.required.includes(name) ? "" : "?"}: ${ts(value)}`);
    if (schema.additionalProperties !== false) fields.push("[key: string]: unknown");
    return `{ ${fields.join("; ")} }`;
  }
  return schema.type || "unknown";
}
const declarations = [
  'import type { Session, RequestOptions, FileOptions, FileResult, PackageReview, PublisherReview } from "../kit.js";',
  ...Object.entries(schemas).map(([name, schema]) => `export type ${name} = ${ts(schema)};`),
  "export interface Operations {",
];
for (const { id, path, request, response } of client) {
  const fields = [...path.matchAll(/\{(\w+)\}/g)].map(([, name]) => `${name}: ${name === "profile" ? '"desktop" | "mobile"' : "string"}`);
  const { body, result } = wire.get(id);
  const options = [];
  if (fields.length) options.push(`params: { ${fields.join("; ")} }`);
  if (query[id]) options.push(`query${query[id].required.length ? "" : "?"}: ${ts(query[id])}`);
  if (request === types.json) options.push(`body: ${ts(body)}`);
  else if (request) options.push("body: Uint8Array");
  if (id === "products.package") options.push("review?: PackageReview");
  if (id === "products.publisher") options.push("review?: PublisherReview");
  const file = response === types.zip || response === types.stream;
  const base = response === types.zip ? 'Omit<FileOptions, "range">' : file ? "FileOptions" : "RequestOptions";
  declarations.push(`  "${id}": { options: ${base} & { ${options.join("; ")} }; result: ${file ? "FileResult" : ts(result)} };`);
}
declarations.push("}", "export type Operation = keyof Operations;",
  'export function call<K extends Operation>(hub: Session, id: K, options: Operations[K]["options"]): Promise<Operations[K]["result"]>;', "");
await writeFile(join(out, "client.d.ts"), declarations.join("\n"));
const bundle = JSON.parse(await readFile(new URL("bundle.schema.json", import.meta.url), "utf8"));
const feed = {
  $schema: bundle.$schema, title: "Static shell channel index.json",
  type: "object", required: ["versions"], additionalProperties: false,
  properties: { versions: { type: "array", uniqueItems: true, maxItems: 100, items: bundle.$defs.semver } },
  examples: [{ versions: ["1.0.0", "1.1.0"] }],
  "x-invalid-examples": [{ versions: ["1.0.0", "1.0.0"] }, { versions: ["latest"] }],
};
const update = {
  $schema: bundle.$schema, title: "Signed daemon release manifest",
  type: "object", required: ["schema", "version", "archives"],
  properties: {
    schema: { const: 2 }, version: bundle.$defs.semver,
    archives: { type: "array", minItems: 1, "x-unique-by": "name", items: {
      type: "object", required: ["name", "sha256"], properties: {
        name: { type: "string", pattern: "^[^/\\\\]+$" }, sha256: bundle.$defs.hash,
      },
    } },
    ...Object.fromEntries(["commit", "channel", "published_at", "notes"].map(key => [key, { type: "string" }])),
  },
  examples: [{ schema: 2, version: "1.0.0", archives: [{ name: "example.tar.gz", sha256: "a".repeat(64) }] }],
  "x-invalid-examples": [{ schema: 1, version: "1.0.0" }, { schema: 2, version: "1.0.0", archives: [
    { name: "a", sha256: "a".repeat(64) }, { name: "a", sha256: "b".repeat(64) },
  ] }],
};
const hostDocs = await readFile(join(root, "docs/HOST_API.md"), "utf8");
const rpc = await readFile(join(root, "src/http/rpc.rs"), "utf8");
const start = rpc.indexOf("match method.as_str() {");
const end = rpc.indexOf('other => bail!("unknown module API method', start);
assert.ok(start >= 0 && end > start, "Could not identify the daemon RPC dispatcher");
const dispatch = rpc.slice(start, end);
const branches = [...dispatch.matchAll(/^        ((?:"[\w.]+?"(?: \| )?)+) =>/gm)]
  .flatMap(([, names]) => names.split(" | ").map(name => JSON.parse(name)));
// The checked destination export is an internal hub-to-daemon operation;
// the frame can only request it through the instances host actions.
assert.deepEqual(branches.sort(), [...Object.keys(hostMethods).filter(name => hostMethods[name].route === "rpc"), "instances.export"].sort(),
  "Daemon and kit RPC methods differ");
for (const method of Object.keys(hostMethods)) {
  assert.ok(hostDocs.includes("`" + method + "`"), `Missing HOST_API.md reference: ${method}`);
}
const registry = await readFile(join(root, "src/hooks.rs"), "utf8");
const hooks = [...registry.matchAll(/^pub const (\w+): &str = "([\w.]+)";/gm)];
assert.deepEqual(hooks.map(([, , name]) => name).sort(), ["agent.prompt", "conversation.open"],
  "Review host policy and dispatch coverage for changed hooks");
for (const [, id, name] of hooks) {
  assert.ok(dispatch.includes(`crate::hooks::${id} =>`) && hostDocs.includes("`" + name + "`"),
    `Missing daemon handler or module reference: ${name}`);
}
const host = { protocol: 1, methods: await verifyProtocols(hostMethods, rpc), hooks: hooks.map(([, , name]) => name) };
for (const [name, value] of Object.entries({ operations, protocols, openapi: api, "bundle.schema": bundle,
  "feed.schema": feed, "update.schema": update, "host-methods": host })) {
  await writeFile(join(out, `${name}.json`), JSON.stringify(value, null, 2) + "\n");
}
console.log(`Checked ${routes.size} operations, ${Object.keys(api.paths).length} dashboard paths.`);
