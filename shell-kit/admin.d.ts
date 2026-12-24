import type { Session, BuildAgent, ConfigField, ConfigValues, Module, Target, HubInfo, ThemeOption } from "./kit.js";
type Hub = Pick<Session, "request">;
type UpdateKind = "daemon" | "shell";
export type UpdateReview<K extends UpdateKind = UpdateKind> = Readonly<{
  kind: K; node: string; machine: string; available: true; review: string;
  current: string; latest: string; manifest: string;
} & (K extends "daemon" ? { repository: string; asset: string; sha256: string; signer: string }
  : { product: string; installation: string; belowPreviousHigh: string | null })>;
export type UpdateCheck<K extends UpdateKind> = UpdateReview<K> | Readonly<{
  kind: K; node: string; available: false; reason: string; error?: string;
}>;
export type UpdateOutcome = { node: string } & (
  { ok: true; action: "installed"; version: string } | { ok: true; action: "accepted" } |
  { ok: true; action: "skipped"; reason: string } | { ok: false; action: "failed" | "unconfirmed"; error: string }
);
export interface ShellStatus {
  default: string; revision: string; generation: string;
  active: { version: string; source: string; bundled_version: string; api_min: string; api_max: string };
  product?: { id: string; name: string } | null;
  config: { repository: string | null; auto_check: boolean; auto_apply: boolean; blocked: string | null };
  update: { checked_at: string | null; latest: string | null; update_available: boolean; error: string | null; below_previous_high?: string };
}
export interface DaemonStatus {
  status: "idle" | "queued" | "running" | "succeeded" | "failed" | "pending_restart";
  review?: string; phase?: string; version?: string; sha256?: string; error?: string;
}
export function updateAdmin<K extends UpdateKind>(hub: Session, kind: K, info: HubInfo): Readonly<{
  status(signal?: AbortSignal): Promise<K extends "daemon" ? DaemonStatus : ShellStatus>;
  peers(signal?: AbortSignal): Promise<({id: string; name: string; ok: boolean; error?: string} &
    (K extends "daemon" ? { status?: DaemonStatus } : { result?: ShellStatus }))[]>;
  check(node: string, signal?: AbortSignal): Promise<UpdateCheck<K>>;
  checkFleet(nodes: readonly string[], signal?: AbortSignal): Promise<UpdateCheck<K>[]>;
  apply(review: UpdateReview<K>, signal?: AbortSignal): Promise<UpdateOutcome>;
  applyFleet(reviews: readonly UpdateReview<K>[], signal?: AbortSignal): Promise<UpdateOutcome[]>;
  wait(review: UpdateReview<"daemon">, options?: { signal?: AbortSignal; timeoutMs?: number; onReconnect?: () => void }):
    Promise<{ status: "succeeded" | "pending_restart"; version: string } | { status: "failed"; error: string }>;
}>;
export interface ThemeCatalog {
  readonly themes: readonly Readonly<ThemeOption>[];
  readonly selected: string;
  readonly revision: string | null;
  readonly stamp?: string;
  readonly overridePath: string;
}
export interface ThemeJob {
  readonly id: string; readonly themeId: string;
  readonly status: "queued" | "running" | "succeeded" | "failed" | "interrupted";
  readonly selection: "applied" | "saved" | "superseded" | "save_failed" | null;
  readonly error: string | null;
}
export function themeCatalog(info: HubInfo): ThemeCatalog;
export function themeAdmin(hub: Hub): {
  catalog(signal?: AbortSignal): Promise<ThemeCatalog>;
  select(catalog: ThemeCatalog, id: string, signal?: AbortSignal): Promise<ThemeCatalog>;
  generate(catalog: ThemeCatalog, prompt: string, signal?: AbortSignal): Promise<ThemeJob>;
  status(id: string, signal?: AbortSignal): Promise<ThemeJob>;
  watch(current: () => ThemeCatalog | null, changed: (signal: AbortSignal) => void | Promise<void>,
    onError?: (error: unknown) => void): () => void;
};
export function reloadTheme(link: HTMLLinkElement, signal?: AbortSignal): Promise<HTMLLinkElement>;
export interface BuildOptions {
  protocol: 1; agent: string; configured: boolean; available: boolean; viewer: boolean; clear_finished?: boolean;
}
export interface BuildCounts {
  added: number; modified: number; deleted: number; truncated: boolean;
}
export interface BuildJob {
  readonly id: string; kind: "edit" | "module"; prompt: string; workspace: string;
  status: "queued" | "running" | "review" | "failed" | "interrupted" | "succeeded";
  module_id: string | null; started_at: string; finished_at: string | null; error: string | null;
  installed?: boolean; installed_path?: string | null; recovered?: boolean; can_recover?: boolean;
  session_id?: string; base_digest?: string; progress?: {
    agent: string; issue: string; phase: string; review: boolean; name: string; changes: BuildCounts | null;
  };
}
export interface BuildComparison {
  digest: string; previous_permissions: string[];
  manifest: Pick<Module, "id" | "name" | "version" | "permissions" | "backend" |
    "backend_command" | "backend_sandbox" | "backend_read_paths"> | null;
  comparison: BuildCounts & { files?: {
    path: string; kind: string; omitted: boolean; before: string | null; after: string | null;
  }[] };
}
export type Conversation = { app: import("./apps.js").App } | { external: true; url: string } |
  { module: string; node: string; path: string; title: string };
export function buildWorkshop(hub: Hub, node: string): Readonly<{
  node: string;
  options(signal?: AbortSignal): Promise<BuildOptions | null>;
  list(signal?: AbortSignal): Promise<BuildJob[]>;
  start(request: { prompt: string; moduleId?: string | null; review: boolean; repair?: BuildJob; automaticOnly?: boolean },
    signal?: AbortSignal): Promise<BuildJob>;
  compare(job: BuildJob, signal?: AbortSignal): Promise<Readonly<{
    node: string; job: BuildJob; data: BuildComparison; apply: null | ((signal?: AbortSignal) => Promise<BuildJob>);
  }>>;
  recover(job: BuildJob, signal?: AbortSignal): Promise<BuildJob>;
  conversation(job: BuildJob, signal?: AbortSignal): Promise<Conversation>;
  discard(job: BuildJob, signal?: AbortSignal): Promise<void>;
  clearFinished(jobs: readonly BuildJob[], signal?: AbortSignal): Promise<number>;
}>;
type Transport = "direct" | "tailnet";
export interface PairedDevice {
  machine_id: string; revision?: string; current?: boolean; name: string; kind: string; transport: Transport;
  created_at: string; last_seen_at: string | null; source_url: string | null; revoked: boolean;
  revocation_pending?: "cleanup" | "unsaved";
}
export function startPairing(hub: Hub, signal?: AbortSignal):
  Promise<{ code: string; expires_in_secs: number; machine_id: string; name: string }>;
export function connectPairing(hub: Hub, options: {
  code: string; target_url: string; source_url?: string; transport?: Transport;
}, signal?: AbortSignal): Promise<{ machine_id: string; name: string; transport: Transport; url: string }>;
export function pairedDevices(hub: Hub, signal?: AbortSignal): Promise<PairedDevice[]>;
export function revokePairing(hub: Hub, info: HubInfo, device: PairedDevice, signal?: AbortSignal): Promise<void>;
export interface DirectStatus {
  enabled: boolean; installed: boolean; running: boolean; serving: boolean; error: string | null;
  serve_configured: boolean; serve_url: string; serve_port: number; https_enabled: boolean; dns_name: string;
}
export function directStatus(hub: Hub, action?: "refresh" | "enable" | "disable", signal?: AbortSignal):
  Promise<DirectStatus>;
export function settingsFields(module: Module): ConfigField[];
export function saveModuleSettings(target: Target, original: Module, changes: ConfigValues,
  signal?: AbortSignal): Promise<{ ok: true; module: Module; sidecar_error?: string }>;
export type AgentChanges = Partial<Pick<BuildAgent, "preset" | "command" | "args" | "env" | "timeout_secs">> &
  { viewer?: Partial<BuildAgent["viewer"]> };
export function saveBuildAgent(hub: Pick<Session, "request">, original: BuildAgent, changes: AgentChanges,
  signal?: AbortSignal): Promise<{ ok: true; agent: BuildAgent; agent_available: boolean }>;
export function installOpenCode(hub: Pick<Session, "request">, signal?: AbortSignal):
  Promise<{ ok: true; opencode: { installed: true; path: string; service_running: boolean; service_url: string; model: string };
    actions: string[]; warnings: string[] }>;
export function setAudit(hub: Pick<Session, "request">, enabled: boolean, signal?: AbortSignal):
  Promise<{ ok: true; enabled: boolean }>;
export function completeOnboarding(hub: Pick<Session, "request">, signal?: AbortSignal): Promise<void>;

export interface CatalogModule {
  id: string; name: string; description: string; category: string; tags: string[];
  publisher: { name: string; url: string }; official: boolean; homepage: string; license: string;
  node_scope: string; permissions: string[]; latest_version: string | null; latest_released_at: string | null;
  notes_url: string | null; platforms: string[]; compiled_backend: boolean; backend_platforms: string[];
  compatible: boolean; incompatible_reason: string | null; installed: boolean; installed_version: string | null;
  installed_source: string | null; update_available: boolean; change_action: string; customized: boolean;
  source_type: string | null;
}
export interface ModuleSnapshot {
  git_signer: string | null;
  id: string; snapshot: string; at: string; source: string; version: string; digest: string;
}
export type ModuleChange =
  | { action: "install"; index_id: string; index_version?: string }
  | { action: "install"; url: string; branch?: string }
  | { action: "install"; path: string }
  | { action: "update"; id: string; index_version?: string }
  | { action: "restore"; id: string; snapshot: string };
export interface ChangePlan {
  previous_signer: string | null; git_signer: string | null; signer_changed: boolean;
  id: string; action: "install" | "update" | "switch_source" | "customized"; version: string; source: string;
  previous_source: string | null; previous_version: string | null; customized: boolean; source_changed: boolean;
  config_changes: NonNullable<Module["config_changes"]>; added_permissions: string[]; removed_permissions: string[];
  changed_files: string[]; pending_permissions: string[]; rollback: string | null; digest: string; confirmation: string;
  git_revision: string | null;
  publisher: { signed: boolean; trusted: boolean; fingerprint: string | null; public_key: string | null } | null;
}
export interface Installed { ok: true; module: Module; sidecar_error: string | null }
export interface ModuleReview {
  readonly node: string; readonly plan: Readonly<ChangePlan>; readonly approval: string | null; readonly bulkEligible: boolean;
  apply(options?: { approveOnce?: string | null; signal?: AbortSignal }): Promise<Installed>;
}
export interface ModuleAdmin {
  readonly node: string;
  inventory(signal?: AbortSignal): Promise<Module[]>;
  catalog(signal?: AbortSignal): Promise<{ schema: number; platform: string; api_version: string; index_url: string; modules: CatalogModule[] }>;
  preview(input: ModuleChange, signal?: AbortSignal): Promise<ModuleReview>;
  history(signal?: AbortSignal): Promise<{ code: ModuleSnapshot[]; retained: ModuleSnapshot[] }>;
  remove(module: Module, signal?: AbortSignal): Promise<{ ok: true; kept_data: true }>;
  restoreData(record: ModuleSnapshot, module: Module, signal?: AbortSignal): Promise<Installed>;
  deleteData(record: ModuleSnapshot, signal?: AbortSignal): Promise<{ ok: true }>;
  setEnabled(id: string, enabled: boolean, signal?: AbortSignal): Promise<{ ok: true; sidecar_error?: string | null }>;
  log(id: string, signal?: AbortSignal): Promise<string>;
  restart(id: string, signal?: AbortSignal): Promise<{ ok: true; sidecar: NonNullable<Module["sidecar"]> }>;
  checkpoint(id: string, message: string, signal?: AbortSignal): Promise<{ ok: true; module: Module }>;
  exportPath(id: string): string;
  importZip(bytes: Uint8Array, signal?: AbortSignal): Promise<Installed>;
}
export function moduleAdmin(hub: Pick<Session, "request" | "target">, node: string): ModuleAdmin;
