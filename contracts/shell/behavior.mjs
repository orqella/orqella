// Limits narrower than the HTTP body extractor. These are not interchangeable:
// e.g. a 128 KiB profile limit applies to one layout inside the document.
const KiB = 1024, MiB = 1024 * KiB;
const limits = {
  "products.package": { tarBytes: 64 * MiB, files: 1024, entries: 2048, fileBytes: 16 * MiB, treeBytes: 32 * MiB, metadataBytes: 256 * KiB },
  "products.publisher products.update": { manifestBytes: 256 * KiB, archiveBytes: 64 * MiB },
  "modules.import peer.import": { entries: 2000, entryBytes: 64 * MiB, expandedBytes: 128 * MiB },
  "catalog.list nodes.catalog peer.catalog": { indexBytes: 2 * MiB },
  "modules.log nodes.log peer.log": { tailBytes: 64 * KiB, tailChars: 30000 },
  "nodes.capabilities": { peerResponseBytes: 16 * KiB },
  "nodes.modules nodes.rpc nodes.lifecycle nodes.config.checked nodes.permissions.reviewed": { peerResponseBytes: 8 * MiB },
  "page.asset remotePage.asset remotePage.path": { fileBytes: 16 * MiB, injectedHtmlBytes: 256 * KiB },
  "nodes.launchTarget": { identityResponseBytes: 1024 },
  "daemon.applyFleet shell.applyFleet": { targets: 256, parallelPeers: 4, peerResponseBytes: 128 * KiB },
  "dashboards.save dashboards.layout dashboards.sync dashboards.syncRetry peer.syncChecked": {
    documentBytes: 8 * MiB, layoutBytes: 128 * KiB, dashboards: 50, visibilityKeys: 512, entriesPerLayoutField: 4096,
  },
  "pins.save": { pins: 512, changes: 1024, keyChars: 240 },
  "recents.record": { destinations: 20 },
  "config.agentEdit": { argumentBytes: 4096, environmentValueBytes: 8192, arguments: 64, variables: 64 },
  "themes.generate themes.draft": { promptBytes: 8000, jobs: 100 },
  "dashboards.copy": { peerResponseBytes: MiB },
  "builds.start nodes.startBuild builds.recover nodes.recoverBuild nodes.workshop peer.workshop": { jobs: 100 },
  "nodes.changes peer.changes": { previewFiles: 250, previewBytesPerSide: 128 * KiB, previewBytes: 512 * KiB },
  "nodes.download downloads.file downloads.bare": { ticketSeconds: 300 },
  "page.ws remotePage.ws": { protocolHeaderBytes: 4096 },
  "private.saveNetwork": { serializedBytes: 32768 },
  "private.approve": { requestLifetimeSeconds: 600, nameBytes: 80 },
  "private.invitation": { nameBytes: 80 },
};
const preconditions = {
  "pages.access": "dashboard session revision, serving machine, verified destination and enabled page; one-use code expires after 30 seconds",
  "instances.resolve": "checked source installation and grants, verified compatible same-module target revision; never retry actions",
  "instances.access": "dashboard session revision, serving machine and reviewed member receipts; edits require current group revision",
  "dashboards.access": "dashboard session revision and serving machine; review saved cards before submitting approved digests; one-use code expires after 30 seconds",
  "products.package": "preview or archive digest + registry revision; unsigned Connect reports require reviewed tree SHA-256; exact repair adds generation",
  "products.publisher": "preview or publisher review digest",
  "products.change products.update": "registry revision",
  "shell.applyFleet daemon.applyFleet": "distinct node and release review per included target",
  "shell.apply daemon.applyNode peer.apply peer.shellApply": "target release review",
  "nodes.workshop peer.workshop": "apply: exact digest; clear_finished: exact job IDs",
  "nodes.permissions.reviewed peer.permissions.reviewed": "permission_revision and any required sandbox acknowledgment",
  "nodes.config.checked peer.config.checked": "config_revision",
  "config.agentEdit": "agent revision",
  "config.theme themes.generate themes.draft": "theme_revision",
  "dashboards.copy": "source revision, verified destination and current preview for create or replace",
  "pairing.revoke": "machine_id and pairing revision",
  "private.network private.saveNetwork": "local owner session; never echo ICE credentials",
  "private.approve": "local owner session and checked request fingerprint; administrator token required for operator overrides",
  "private.invitation": "local owner session; review staged addresses, use current invitation ID, compare full fingerprints before approval",
  "private.binding": "cookie-free verified Serve request with fresh challenge for the exact paired hub",
  "private.relay private.discovery private.mailboxKeys": "active private device and current pairing revision",
  "private.appTarget": "private gateway session and verified nonlocal application",
  "peer.checkedRoot peer.checkedPath": "current target digest for the exact application",
  "dashboards.save dashboards.sync": "document revision",
  "dashboards.syncRetry": "original document revision and retry receipt",
  "dashboards.layout": "profile revision",
  "pins.save": "expected snapshot per changed key",
  "apps.handoff": "single-use session-bound handoff_id",
  "modules.lifecycle nodes.lifecycle peer.lifecycle": "see Lifecycle: plan confirmation, snapshot or installation revision by action",
};
const indexed = table => new Map(Object.entries(table).flatMap(([names, value]) => names.split(" ").map(name => [name, value])));
const bounds = indexed(limits), guards = indexed(preconditions);
export function describeBehavior(operations) {
  const inventory = new Map(operations.map(op => [op.id, op]));
  for (const name of [...bounds.keys(), ...guards.keys()]) {
    if (!inventory.has(name)) throw new Error(`Stale policy for ${name}`);
  }
  for (const op of operations) {
    const id = op.replacement && op.effect !== "reject" ? op.replacement : op.id;
    op.limits = bounds.get(id) ?? {};
    op.precondition = guards.get(id) ?? null;
    op.maxBufferedRequest ??= op.request ? 64 * MiB : null;
    if (op.id.startsWith("private.") || ["peer.appTarget", "peer.checkedRoot", "peer.checkedPath"].includes(op.id)) {
      op.buildFeature = "private-route";
      if (op.audience === "shell") op.auth = "local-owner-session";
    }
    op.idempotency = ["read", "probe", "reject"].includes(op.effect) ? "no-intended-change" :
      op.effect === "stream" ? "new-transfer" : "not-guaranteed";
    if (op.method === "ANY") op.cancellation = "abort-transport-outcome-unknown";
    if (op.effect === "reject") {
      op.statuses = ["401", "403", "428", "default"];
      op.cancellation = "discard-response";
    }
    if (op.id === "session.localRedeem") op.statuses = ["200", "204", "401", "403", "default"];
    if (op.id === "session.localProbe") op.statuses = ["200", "403", "404", "default"];
    op.statuses ??= ["200", "default"];
    if (op.audience === "peer") op.fleetHeaders = { "X-Orqella": "1" };
    if (op.audience === "bootstrap") op.headers["X-Orqella-Bootstrap"] = "<local proof>";
    if (op.audience === "admin") op.headers["X-Orqella-Admin-Token"] = "<local admin token>";
  }
}
