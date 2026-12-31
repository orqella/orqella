import type { Adapter, HubInfo, Session } from "./kit.js";
export type { AppDestination } from "./kit.js";
export interface App {
  mount: string; node: string; host: string; url: string;
  title?: string; handoff?: string; path?: string; path_template?: string;
  expected?: { machine: string; binding: string }; duplicate?: boolean;
}
export interface AppOptions { adapter?: Adapter; signal: AbortSignal }
export function resolveApp(payload: App, options: AppOptions): Promise<Readonly<{
  title: string; origin: string; url: string; handoff: string;
}>>;
export interface LaunchOptions extends AppOptions {
  hub: Pick<Session, "request">;
  info: Pick<HubInfo, "platform"> & { config: Pick<HubInfo["config"], "machine_id"> };
}
export function authorizeApp(payload: App, options: LaunchOptions): Promise<Awaited<ReturnType<typeof resolveApp>> &
  { readonly confirmHandoff?: (signal: AbortSignal) => Promise<boolean> }>;
export function presentApp(payload: App, options: LaunchOptions & {
  show(app: { title: string; origin: string }): HTMLIFrameElement;
  onNative?(app: { title: string; origin: string }): void;
  onReturn?(): void;
}): Promise<void>;
