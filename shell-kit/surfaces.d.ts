import type { Adapter, Machine, Module, Session, Theme } from "./kit.js";
import type { Target } from "./kit.js";
import type { Microphone } from "./recording.js";
import type { App } from "./apps.js";
import type { ModuleTransport } from "./broker.js";
export { createMicrophone } from "./recording.js";

export type Surface = "page" | "overview" | "settings";
export interface ExternalOffer {
  readonly host: string;
  open(): boolean;
  dismiss(): void;
}
export function openExternal(value: string, options: {
  signal: AbortSignal; frame?: HTMLIFrameElement; adapter?: Adapter;
  offer(prompt: ExternalOffer): () => void;
}): Promise<{ ok: true } | { ok: false; pending: boolean }>;
export function createFullscreen(options?: { changed?(enabled: boolean): void }): {
  request(params: { enabled: boolean }, caller: { signal: AbortSignal }): Promise<{ ok: boolean }>;
  dispose(): void;
};
export interface PermissionReview {
  readonly id: string; readonly target: string; readonly readOnly: string; readonly backendNotice: string;
  readonly rows: readonly Readonly<{
    name: string; description: string; granted: boolean; pending: boolean; unavailable: boolean;
    added: boolean; mount: string | null; managesProxy: boolean;
  }>[];
  readonly tools: readonly Readonly<{ name: string; description: string; mutating: boolean }>[];
  readonly removed: readonly string[]; readonly policyChanged: boolean;
  readonly sandboxRequested: boolean | null; readonly sandboxEffective: boolean | null;
  readonly unsandboxed: boolean; readonly command: readonly string[]; readonly readPaths: readonly string[];
  readonly networkRequested: boolean;
  save(permissions: string[], options?: { acknowledgeUnsandboxed?: boolean; signal?: AbortSignal }):
    Promise<{ ok: true; module: Module; sidecar_error?: string }>;
}
export function permissionReview(target: Pick<Target, "id" | "savePermissions">, module: Module): PermissionReview;
export { createOriginPolicy } from "./origins.js";
export { createModuleBroker, cleanModuleInnerPath } from "./broker.js";
export function documentPath(target: string, id: string, surface: Surface, path?: string): string;
export function moduleIconUrl(module: Pick<Module, "id" | "icon" | "remote_node">, adapter?: Adapter): string;
export function moduleFrameUrl(policy: ReturnType<typeof import("./origins.js").createOriginPolicy>,
  module: Module, surface: Surface, path: string, nonce: string, adapter?: Adapter): string;
export interface View {
  module: Module;
  node: Machine;
  theme?: Theme;
}
export function moduleContext(view: View & {
  surface: Surface; client: Adapter["client"]; isolated?: boolean; instances?: boolean; instanceTabs?: boolean; standalone?: boolean; viewState?: boolean;
}): ModuleContext;
export interface ModuleContext {
  view_state?: 1;
  instances?: { navigation: 1; tabs?: 1 };
  standalone?: true;
  node: Machine & { id: "local"; remote?: true };
  nodes: [ModuleContext["node"]];
  module: Pick<Module, "id" | "name" | "version" | "api_version" | "description" | "node_scope" |
    "permissions" | "granted_permissions" | "pending_permissions"> & { remote_node?: string };
  config: Module["config"];
  surface: Surface;
  theme: "dark" | "light";
  theme_id: string;
  theme_stamp?: string;
  client: "desktop" | "mobile" | "browser";
  origin: string;
  ws_token: string;
}
export function openModuleChannel(options: {
  frame: HTMLIFrameElement; nonce: string; origin: string;
  transport?: ModuleTransport;
  isCurrent(): boolean;
  request(data: { id: string; method: string; params?: unknown; nonce: string }, signal: AbortSignal): unknown;
  onReady?(): void;
  onFocus?(focused: boolean): void;
  onShortcut?(action: "recovery"): void;
}): {
  readonly nonce: string; readonly signal: AbortSignal;
  close(): void; pause(): void; resume(): void;
  update(context: ModuleContext, grantIds: Module["grant_ids"]): void;
};
export function settingsHeight(message: unknown, nonce: string): number | null;
export interface Handle {
  readonly frame: HTMLIFrameElement;
  navigate(path?: string): void;
  update(changes: Partial<View>): void;
  dispose(): void;
}
export interface ModuleWake {
  node: string;
  start(signal?: AbortSignal): Promise<{ ok: true; node: string; online: boolean }>;
}
export interface HostCaller {
  readonly module: string; readonly target: string;
  readonly signal: AbortSignal; readonly documentSignal: AbortSignal;
}
export type HostAction<P, R> = (params: P, caller: HostCaller) => R | Promise<R>;
export type ViewerLink = { module: string; path: string; node: string; title: string } |
  { app: App } | { external: true; url: string };
export interface ModuleLink {
  module: string; node: string; path: string; wake: boolean; woke?: boolean;
}
export interface InstanceRow {
  node: string; name: string; state: string; revision?: string; receipt?: string; signer?: string | null;
}
export interface InstanceLink {
  module: string; node: string; path: "/"; revision: string;
  expected: { instance: string; grants: Record<string,string> };
}
export function matchesInstance(module: Module, expected?: InstanceLink["expected"]): boolean;
export function pickInstance(rows: InstanceRow[], current: string | null, signal: AbortSignal): Promise<InstanceRow | null>;
export function createInstanceHost(request: Session["request"], open: HostAction<InstanceLink, unknown>,
  options?: { choose?: typeof pickInstance; approved?: boolean }): NonNullable<HostHandlers["instances"]>;
export function reviewInstances(request: Session["request"], target: {machine:string; node:string; module:string}, signal: AbortSignal):
  Promise<null | "single" | { grant: {title:string; group:string; revision:string; origin:string; code:string}; mount:string }>;
export interface HostHandlers {
  instances?: HostAction<{ op:string; params:Record<string,unknown>; module:Module; nonce:string }, unknown>;
  "system.pick_directory"?: HostAction<{
    node: string; title: string; start: string; verify(signal?: AbortSignal): Promise<void>;
  }, { path: string } | { cancelled: true }>;
  "module.open"?: HostAction<{ path: string }, { ok: true; module?: string; path?: string }>;
  "modules.open"?: HostAction<ModuleLink, { ok: true; module: string; node: string; path: string; woke: boolean }>;
  "modules.wake"?: HostAction<ModuleWake, boolean>;
  "external.open"?: HostAction<{ url: string }, { ok: true } | { ok: false; pending: boolean }>;
  "shell.fullscreen"?: HostAction<{ enabled: boolean }, { ok: boolean }>;
  "app.open"?: HostAction<App, void>;
  "hook.open"?: HostAction<ViewerLink, boolean | { ok: true } | { ok: false; pending: boolean }>;
  download?: HostAction<{
    url: string; filename: string; size: number | null; content_type: string | null;
  }, boolean>;
}
export function createDownload(host?: typeof globalThis): HostHandlers["download"];
export const hostMethods: Readonly<Record<string, Readonly<{
  route: "rpc" | "ui"; grants: readonly string[]; action: keyof HostHandlers | null;
}>>>;
export function dispatchModuleRequest(options: {
  target: Pick<Target, "id" | "detail" | "rpc" | "launchTarget">; module: Module;
  request: { method: string; params?: unknown }; handlers?: HostHandlers;
  signal: AbortSignal; microphone?: Microphone; timeoutMs?: number;
}): Promise<unknown>;
export interface Replacement {
  version: string;
  review(signal?: AbortSignal): Promise<Module>;
}
export function sameModuleDocument(previous: Module, next: Module): boolean;
export function observeModule(target: Target, module: Module, surface: Surface, handlers: {
  paused?(): void;
  grants(current: Module): void; replaced(offer: Replacement): void;
  unavailable(withdrawal?: import("./kit.js").TargetWithdrawal): void;
}): () => void;
export type StartupStage = "loaded" | "announced" | "context";
export type StartupEvent = { type: "loading" | "ready" | "timeout" } |
  { type: "progress"; stage: StartupStage } | { type: "error"; code: "bootstrap" };
export function surfaceStartup(notify: (event: StartupEvent) => void, timeout?: number): {
  start(): void; progress(stage: StartupStage): void; ready(): void; failed(): void; stop(): void;
};
export type SurfaceEvent = StartupEvent | { type: "closed" | "paused" | "resumed" } |
  { type: "access"; module: Module } |
  { type: "unavailable"; withdrawal?: import("./kit.js").TargetWithdrawal } |
  { type: "focus"; focused: boolean } | { type: "shortcut"; action: "recovery" } |
  ({ type: "replaced" } & Replacement) |
  { type: "scroll"; atTop: boolean } | { type: "height"; height: number };
export function mount(container: Element, options: View & {
  hub: Session; surface?: Surface; path?: string; timeout?: number; standalone?: boolean; instanceTabs?: boolean; viewState?: boolean;
  microphone?: Microphone; transport?: ModuleTransport;
  handlers?: HostHandlers; onEvent?: (event: SurfaceEvent) => void;
}): Handle;
