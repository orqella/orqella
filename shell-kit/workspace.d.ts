import type { Session } from "./kit.js";

export type Profile = "desktop" | "mobile";
export interface Dashboard {
  id: string; name: string; visible: Record<string, boolean>; [field: string]: unknown;
}
export interface Layout {
  columns?: number; order?: string[]; fullWidth?: string[];
  sizes?: Record<string, { width?: number | "full"; height?: number }>;
  positions?: Record<string, { x: number; y: number }>;
  [field: string]: unknown;
}
export interface Workspace {
  version: 3; revision: number; dashboards: Dashboard[];
  layouts: Record<string, Partial<Record<Profile, Layout>>>;
  layoutRevisions: Record<string, Partial<Record<Profile, number>>>;
  initialized: boolean; layoutsInitialized: boolean;
}
export interface Edit {
  base: Workspace; dashboard: Dashboard; profile?: Profile;
  layout?: Layout; remove: boolean; copyId: string;
}
export type Change = { create?: boolean; name?: string; visible?: Record<string, boolean | null> }
  | { deleteConfirmed: true }
  | { profile: Profile; layout: {
    order?: string[]; columns?: number;
    sizes?: Record<string, { width?: number | "full"; height?: number } | null>;
    positions?: Record<string, { x: number; y: number } | null>;
  } };
export interface SyncResult {
  id: string; name: string; ok: boolean; omitted?: string[]; error?: string | null;
}
export function readWorkspace(hub: Session, signal?: AbortSignal): Promise<Workspace>;
export function cardKey(node: string, module: string): string;
export function visibleCard(dashboard: Dashboard, node: string, module: { id: string; overview_default?: boolean }): boolean;
export function dashboardCards<T extends { id: string; remote_node?: string; enabled: boolean; has_overview: boolean; overview_default?: boolean }>(
  dashboard: Dashboard, inventories: Iterable<[string, T[]]>, layout?: Layout
): Array<{ key: string; node: string; id: string; module: T | null }>;
export function reorderCards(order: string[], moved: string[]): string[];
export function copyName(name: string, list: Dashboard[]): string;
export function orderDashboards(dashboards: Dashboard[], order: string[]): Dashboard[];
export function mergeDashboards(base: Dashboard[], local: Dashboard[], remote: Dashboard[],
  changedLayouts?: string[], pendingLayouts?: string[], newId?: () => string): {
  dashboards: Dashboard[]; conflicts: Array<{ id: string; deleted: true; name: string } | { id: string; copy: Dashboard; name?: string }>;
  orderConflict?: string[];
};
export function prepareEdit(base: Workspace, id: string, change: Change): Edit;
export function saveEdit(hub: Session, edit: Edit, signal?: AbortSignal): Promise<{
  document: Workspace; copy?: Dashboard; deletionPaused?: boolean;
}>;
export interface SyncReport {
  local: SyncResult; peers: SyncResult[]; revision?: number; retry?: string | null;
}
export function syncDashboard(hub: Session, doc: Workspace, id: string, signal?: AbortSignal): Promise<SyncReport>;
export function syncFleetDashboard(hub: Session, doc: Workspace, id: string, signal?: AbortSignal): Promise<SyncReport>;
export function retryDashboardSync(hub: Session, id: string, previous: SyncReport, signal?: AbortSignal): Promise<SyncReport>;
export interface Draft<T> { id: string; at: number; token: string; data: T }
export function draftShelf<T = Edit>(scope: {
  hub: string; product: string; target: string; installation?: string; storage?: Storage;
}): {
  get(id: string): Draft<T> | null;
  list(): Draft<T>[];
  save(id: string, data: T): { record: Draft<T>; durable: boolean };
  clear(record: Draft<T>): boolean;
};
export function downloadDraft(record: Draft<unknown>): void;
export function pinKey(node: string, module: string): string;
export interface Destination { kind: "dashboard" | "module" | "build"; node: string; id: string }
export interface Recent extends Destination { at: number }
export interface HistoryFeed {
  audit_enabled: boolean; partial: boolean; truncated: boolean;
  events: Array<{ action: string; at: string; module: string | null; source: string;
    initiator: string | null; detail: string }>;
}
export interface PinSnapshot { pins: Record<string, number>; patch: boolean; revision: string | null }
export interface PinEdit { key: string; value: number | null; revision: string | null }
export function createPinQueue(activity: Pick<ReturnType<typeof createActivity>, "readPins" | "updatePins">,
  shelf: ReturnType<typeof draftShelf<PinEdit>>, options: {
    cached?: PinSnapshot;
    changed(state: { visible: Record<string, number>; pending: number; conflicts: PinEdit[];
      snapshot: PinSnapshot | null }): void;
    failed(error: unknown): void;
  }): {
    refresh(): Promise<void>;
    change(key: string, value: number | null, revision?: string | null): boolean;
    dismiss(key: string): void;
  };
export function createActivity(hub: Pick<Session, "request">): {
  readPins(signal?: AbortSignal): Promise<PinSnapshot>;
  updatePins(changes: Record<string, number | null>, expected: Record<string, string | null>,
    signal?: AbortSignal): Promise<PinSnapshot & { conflicts: string[] }>;
  recent(signal?: AbortSignal): Promise<Recent[]>;
  record(item: Destination, signal?: AbortSignal): Promise<Recent[]>;
  clearRecent(signal?: AbortSignal): Promise<void>;
  history(signal?: AbortSignal): Promise<HistoryFeed>;
};
