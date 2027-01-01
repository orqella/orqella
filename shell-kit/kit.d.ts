export const version: string;
export const recovery: "/__orqella/recovery";
export function shellReady(): void;
export interface ShellChoiceRegistry {
  hub: string; default: string; overrides: boolean; official_key: string | null;
  products: Array<{ key: string; approval: string; revoked: boolean;
    releases: Array<{ approved: boolean; compatible: boolean; connect_attested?: boolean;
      product: { clients: string[]; profiles: string[] } }> }>;
}
export function shellChoice(registry: ShellChoiceRegistry, adapter: Adapter, host?: typeof globalThis, signal?: AbortSignal): Promise<{
  preference: string; raw: string | null | undefined; preferred?: string; official?: string;
  supports(product: { clients: string[]; profiles: string[] }, connectAttested?: boolean): boolean; key: string; allowed: boolean;
}>;
export interface ShellNotice {
  readonly label: string;
  later(): void;
  /** Call only after explicit confirmation. False if the destination could not be verified. */
  reload(): Promise<boolean>;
}
export function watchShell(hub: Session, info: HubInfo, render: (notice: ShellNotice | null) => void): () => void;
export class HubError extends Error {
  constructor(code: string, message?: string, status?: number, details?: unknown);
  readonly code: string;
  readonly status: number;
  readonly details: unknown;
}
export interface AppDestination {
  hub: string; node: string; machine: string; mount: string; host: string; binding: string;
}
export interface RememberedModuleAvailability {
  available: boolean;
  reason: "ready" | "remote" | "unsupported" | "unavailable";
}
export interface RememberedModuleSummary {
  action: string; module: string; label: string;
  phase: "preparing" | "unconfirmed" | "uncertain" | "remembered" | "pending-forget" |
    "pending-forget-commit" | "pending-forget-revoke" | "local-only" | "forgotten";
  localPurgeComplete: boolean; hubRevokeComplete: boolean;
}
export interface RememberedReview {
  action: string; module: string; resourceName: string; permissions: string[]; expiresInSecs: number;
}
export interface RememberedConfirm {
  action: string; phase: "remembered" | "pending-forget" | "uncertain";
}
export interface RememberedReconcile {
  action: string; phase: "remembered" | "not_remembered" | "revoked" | "pending";
}
export interface RememberedForgetState {
  action: string; phase: "pending" | "forgotten" | "local-only";
  localPurgeComplete: boolean; hubRevokeComplete: boolean;
}
export interface RememberedModuleOpen {
  state: "focused" | "opened" | "not_remembered" | "ambiguous";
  action: string | null;
}
export interface Adapter {
  readonly version: 1;
  readonly client: "browser" | "desktop" | "android" | "ios" | "connect";
  readonly requireIsolation?: boolean;
  readonly moduleOriginSuffix?: string;
  readonly sharedOrigin?: boolean;
  readonly transportId?: string;
  readonly basePath?: string;
  documentUrl?(path: string, appHost?: string): string;
  /** Publish a bookmark for the current Connect document, or clear it. */
  setFocusTarget?(target: { hub: string; node: string; module: string } | null): string | null;
  /** Optional Linux application-menu destination in addition to the desktop. */
  readonly appLauncher?: boolean;
  createFocusShortcut?(target: { hub: string; node: string; module: string; label: string; launcher: boolean },
    signal?: AbortSignal): Promise<boolean>;
  readonly appUnavailable?: "webview_update" | "transport";
  resolveApp?(app: { mount: string; node: string; host: string }, signal: AbortSignal): string | Promise<string>;
  /** Focus an existing exact app view. Literal true means focused; false means fresh launch. */
  focusApp?(destination: AppDestination, signal: AbortSignal): Promise<boolean>;
  readonly verifiedHandoff?: boolean;
  /** Accepted apps live in independent windows owned by this dashboard document. */
  readonly appWindows?: boolean;
  openApp?(app: { title: string; url: string; handoff: string; destination?: AppDestination },
    signal: AbortSignal, onClose: () => void,
    confirmHandoff?: () => Promise<boolean>): boolean | Promise<boolean>;
  /** Distinct local native remembered-module management; never forwarded-app openApp/focusApp. */
  readonly rememberedModuleViews?: boolean;
  rememberedModuleAvailability?(signal: AbortSignal): Promise<RememberedModuleAvailability>;
  listRememberedModules?(signal?: AbortSignal): Promise<RememberedModuleSummary[]>;
  statusRememberedModule?(action: string, signal: AbortSignal): Promise<RememberedModuleSummary>;
  reviewRememberedModule?(input: { module: string; label?: string }, signal: AbortSignal): Promise<RememberedReview>;
  confirmRememberedModule?(action: string, signal: AbortSignal): Promise<RememberedConfirm>;
  reconcileRememberedModule?(action: string, signal: AbortSignal): Promise<RememberedReconcile>;
  cancelRememberedModule?(action: string, signal: AbortSignal): Promise<{ action: string; canceled: true }>;
  openRememberedModule?(input: { action?: string; module: string; duplicate?: boolean }, signal: AbortSignal):
    Promise<RememberedModuleOpen>;
  forgetRememberedModule?(action: string, signal: AbortSignal): Promise<RememberedForgetState>;
  retryRememberedModuleForget?(action: string, signal: AbortSignal): Promise<RememberedForgetState>;
  registerFrame?(view: { frame: HTMLIFrameElement; origin: string; kind: "app" | "module" }): () => void;
  fullscreen?(enabled: boolean, signal?: AbortSignal): Promise<boolean>;
  notify?(title: string, body?: string, signal?: AbortSignal): Promise<boolean>;
  settings?(signal?: AbortSignal): Promise<boolean>;
  openExternal?(url: string): boolean;
  download?(url: string, filename: string): boolean;
  disconnect?(): void;
  switchHub?(): void;
  openConnectionSettings?(): void;
  /** Read, or compare and replace the current hub's dashboard selection. */
  dashboardChoice?(hub: string, change?: { expected: string | null; value: string | null }, signal?: AbortSignal): Promise<string | null>;
  /** Read or compare and replace a page locator for this hub and dashboard installation. */
  pagePreference?(hub: string, installation: string, change?: { expected: string | null; value: string | null },
    signal?: AbortSignal): Promise<string | null>;
  setPullToRefresh?(state: { refreshable: boolean; atTop: boolean }): void;
  readonly keepScreenOn?: boolean;
  readonly backgroundKeepAlive?: boolean;
  setKeepScreenOn?(enabled: boolean): void;
  setBackgroundKeepAlive?(enabled: boolean): void;
}
export function sharedConnect(adapter: Adapter, host?: typeof globalThis): boolean;
export interface SessionState {
  readonly phase: "starting" | "locked" | "exchanging" | "authorized" | "incompatible" | "reconnecting" | "closed";
  readonly kind: "local" | "native" | "tailnet";
  readonly code?: string;
}
export interface Machine {
  id: string; name: string; online: boolean; local?: boolean; wake?: boolean; access_denied?: boolean;
  error?: string | null; checked_at?: string; latency_ms?: number; transports?: string[];
  active_transport?: string | null;
}
export interface ConfigField {
  key: string; label: string; help?: string | null;
  type: string; default: unknown; min?: number | null; max?: number | null; step?: number | null;
  options?: { value: string; label: string }[];
}
export type ConfigValues = Record<string, boolean | number | string>;
export interface Module {
  source: string; installed_at: string; git_signer: string | null; instance_signer?: string;
  git: { is_repo: boolean; repository: string | null; repository_name: string | null; branch: string | null;
    commit: string | null; commit_short: string | null; dirty: boolean; upstream: string | null; ahead: number; behind: number };
  browser_origin_id?: string; remote_node?: string;
  icon?: string | null;
  id: string; name: string; version: string; enabled: boolean;
  api_version: string; description: string; node_scope: "hub" | "aggregate" | "node";
  instances?: { navigation: 1; exports: Array<{ name: string; kind: "query" | "action";
    input: Record<string, string>; output: Record<string, string> }> };
  has_page: boolean; has_overview: boolean; has_settings: boolean;
  frame_origins: string[]; permissions: string[]; granted_permissions: string[];
  pending_permissions: string[]; config: Record<string, unknown>; ws_token?: string;
  permission_revision?: string;
  instance_id?: string | null;
  resume_id?: string;
  recovery_id?: string;
  access_revision?: string;
  grant_ids?: Readonly<Record<string, string>>;
  config_schema?: { fields: ConfigField[] };
  config_revision?: string;
  config_changes?: { removed: string[]; reset: string[]; restored: string[] };
  permission_changes?: { added: string[]; removed: string[]; backend_policy_changed: boolean };
  backend: "none" | "sidecar";
  backend_supported?: boolean; backend_platform?: string; backend_platforms?: string[];
  sidecar?: { state: string; attempts: number; last_error: string; next_retry_in_secs: number };
  backend_sandbox?: boolean | null; backend_sandbox_effective?: boolean;
  backend_command?: string[]; backend_network?: boolean; backend_read_paths?: string[];
  mcp?: { enabled: boolean; tools?: { name: string; description: string; mutating: boolean }[] };
}
export interface Theme { id: string; color_scheme: "dark" | "light"; stamp?: string }
export interface ThemeOption extends Theme { name: string; description: string; custom: boolean }
export interface Support {
  api: string; sdk: number; broker: number; dashboard_document: number; features: string[];
}
export interface ShellProduct {
  readonly id: string; readonly name: string;
  readonly profiles: readonly string[]; readonly clients: readonly string[];
  readonly adapter: number; readonly sdk: number; readonly broker: number;
}
export interface Requirements {
  profile?: string; feature?: string; node?: string; targetFeature?: string;
  action?: "fullscreen" | "notify" | "settings" | "openExternal" | "download" | "openApp" | "disconnect" | "switchHub" | "openConnectionSettings";
  module?: string; grants?: readonly string[];
}
export interface Availability {
  readonly state: "available" | "unknown" | "unavailable" | "unsupported" | "unauthorized";
  readonly reason: string;
}
export interface AgentViewer {
  kind: "" | "none" | "module" | "app" | "url";
  module: string; mount: string; path: string; url: string; title: string;
}
export interface BuildAgent {
  revision?: string;
  preset: string; command: string; args: string[]; env: Record<string, string>;
  timeout_secs: number; viewer: AgentViewer; resolved_viewer: AgentViewer | null;
}
export interface HubInfo {
  node: Machine;
  api: { current: string; min: string };
  sdk_protocol: number;
  broker_protocol: number;
  capabilities: string[];
  platform?: { bundle_schema: number; adapter: number; local: Support; features: string[]; profiles?: string[] };
  shell?: { source: string; product?: ShellProduct | null; version: string; api_min: string; api_max: string; compatible: boolean };
  themes: ThemeOption[];
  theme_path: string;
  theme_revision?: string;
  theme_stamp?: string;
  config: { theme: string; machine_id: string; agent: BuildAgent; audit: { enabled: boolean };
    agent_presets: { id: string; name: string; command: string; args: string[]; hint: string; detected?: boolean }[] };
  agent_available: boolean;
  onboarding: { completed: boolean };
  dashboard_document: { current: number; min: number };
}
declare global {
  interface Window {
    readonly OrqellaClient?: Adapter;
    readonly OrqellaShell?: Readonly<{ installation: string; version: string; generation: string | null; development: boolean;
      descriptor?: Readonly<{ product: ShellProduct | null; api_min: string; api_max: string }> | null;
      offerRecovery?(frame: HTMLIFrameElement, signal: AbortSignal, cancelled?: () => void): boolean }>;
  }
}
export interface Target {
  readonly id: string;
  modules(signal?: AbortSignal): Promise<Module[]>;
  watchPermissions(module: Module, changed: (current: Module | null, unverified: boolean, withdrawal?: TargetWithdrawal) => void, paused?: () => void): () => void;
  savePermissions(module: string, body: {
    permission_revision: string; permissions: string[]; sandbox_acknowledged: boolean;
  }, signal?: AbortSignal): Promise<{ ok: true; module: Module; sidecar_error?: string }>;
  saveConfig(module: string, body: { config_revision: string; changes: ConfigValues },
    signal?: AbortSignal): Promise<{ ok: true; module: Module; sidecar_error?: string }>;
  capabilities(signal?: AbortSignal): Promise<{ node: string } & (
    { state: "known"; support: Support } | { state: "unknown"; support: null }
  )>;
  probe(signal?: AbortSignal): Promise<Machine[]>;
  launchTarget(body: { action: "resolve" | "prepare_wake"; node: string }, signal?: AbortSignal):
    Promise<{ node: string; live: boolean }>;
  launchTarget(body: { action: "wake"; node: string; expected: string }, signal?: AbortSignal):
    Promise<{ ok: true; node: string; online: boolean }>;
  detail(module: string, signal?: AbortSignal): Promise<unknown>;
  rpc(module: string, method: string, params?: object, signal?: AbortSignal,
    grant_ids?: Module["grant_ids"], instance_id?: Module["instance_id"]): Promise<{ result?: unknown; error?: string }>;
  wake(signal?: AbortSignal): Promise<{ ok: true; node: string; name: string; online: boolean;
    sent: number; tcp_targets: number; tcp_connected: number }>;
}
export interface RequestOptions {
  signal?: AbortSignal;
  limit?: number;
  timeoutMs?: number;
}
export interface PackageReview { digest: string; revision: string; repair?: string; reviewedConnect?: string }
export interface PublisherReview { digest: string; revision?: never; repair?: never; reviewedConnect?: never }
export interface FileOptions extends RequestOptions {
  limit: number;
  range?: { start: number; end?: number };
  onChunk(value: Uint8Array, signal: AbortSignal): void | Promise<void>;
}
export interface FileResult { readonly size: number; readonly type: string; readonly range: string | null; readonly status: number }
export function machineLabels(nodes: Machine[]): Readonly<Machine & { label: string }>[];
export function createInventory(hub: Session): {
  select(id: string, signal?: AbortSignal): Promise<Readonly<{
    target: Target; modules: Module[]; generation: number; signal: AbortSignal;
  }>>;
  close(): void;
};
export interface ScopedRecoveryScope {
  readonly version: 1;
  readonly installation: string;
  readonly approval: string;
  readonly generation: string;
  readonly device: string;
  readonly destination: { readonly kind: "module" | "app" | "board"; readonly id: string };
}
export interface ScopedApprovalOption {
  readonly scope: ScopedRecoveryScope;
}
export interface ScopedAdoptionContext {
  readonly signal: AbortSignal;
  readonly expectedRevision: string;
  readonly revision: string;
  readonly pauseGeneration: number;
  readonly approvalScope: ScopedRecoveryScope;
  request(path: string, options?: RequestOptions & { method?: string; body?: unknown }): Promise<unknown>;
}
export interface ScopedAdoption {
  expectedRevision: string;
  revision: string;
  pauseGeneration: number;
  approvalScope: ScopedRecoveryScope;
  validate(context: ScopedAdoptionContext): boolean | Promise<boolean>;
}
export interface Session {
  readonly adapter: Adapter;
  readonly state: SessionState;
  readonly revision: string | null;
  readonly pauseGeneration: number;
  /** Establish the exact initial remembered approval scope once before any pause. */
  establishScopedApproval(input: ScopedApprovalOption): void;
  connect(): Promise<SessionState>;
  check(): Promise<SessionState>;
  suspend(): SessionState;
  resume(): Promise<SessionState>;
  adoptScopedRevision(input: ScopedAdoption): Promise<SessionState>;
  subscribe(listener: (state: SessionState) => void): () => void;
  describe(): Promise<HubInfo>;
  availability(requirements?: Requirements, signal?: AbortSignal): Promise<Availability>;
  request(path: string, options?: RequestOptions & { method?: string; body?: unknown; review?: PackageReview | PublisherReview }): Promise<unknown>;
  stream(path: string, options: FileOptions): Promise<FileResult>;
  flushLayout(id: string, profile: "desktop" | "mobile", revision: number, layout: object): void;
  target(id: string): Target;
  nodes(signal?: AbortSignal): Promise<Machine[]>;
  close(): void;
}
export function discoverAdapter(host?: typeof globalThis): Adapter;
export type TargetWithdrawal = "removed" | "denied";
export function targetWithdrawal(nodes: Machine[], id: string): TargetWithdrawal | undefined;
export interface Preferences {
  getItem(key: string): string | null;
  /** False means the change is not durable. */
  setItem(key: string, value: string): boolean;
  removeItem(key: string): boolean;
  /** Other-document invalidations; null means the area was cleared. */
  subscribe(listener: (key: string | null) => void): () => void;
  close(): void;
}
export function createPreferences(options: {
  product: string; hub?: string; installation?: string; target?: string; area?: "local" | "session";
}, host?: typeof globalThis): Preferences;
export function createSession(options?: {
  host?: typeof globalThis;
  adapter?: Adapter;
  onState?: (state: SessionState) => void;
  timeout?: number;
  transport?: typeof fetch;
  /** Explicit opt-in for fixed-scope approval adoption; default remains disabled. */
  scopedApproval?: true;
}): Session;
