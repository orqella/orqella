import type { Module } from "./kit.js";
import type { Surface } from "./surfaces.js";

export function cleanModuleInnerPath(path: string): string;
export interface ModuleSocket {
  readonly protocol: string; readonly readyState: number; readonly bufferedAmount?: number;
  binaryType?: BinaryType;
  send(data: string | ArrayBuffer | ArrayBufferView): void;
  close(code?: number, reason?: string): void;
  addEventListener(type: string, listener: EventListener): void;
}
export interface ModuleTransport {
  fetch(path: string, init: RequestInit): Promise<Response>;
  /** Paths are relative to the selected hub. Events start after resolution. */
  socket(path: string, protocols: string[], options: { signal: AbortSignal }): ModuleSocket | Promise<ModuleSocket>;
}
export function nestedDocument(module: Pick<Module, "id" | "remote_node">, path: string, signal: AbortSignal,
  transport?: ModuleTransport): Promise<string>;
export function createModuleBroker(binding: {
  module: Module; origin: string; surface: Surface; nonce: string;
  transport?: ModuleTransport;
  isCurrent(): boolean;
}): {
  readonly nonce: string;
  receive(message: unknown, port: MessagePort): void;
  updateSocketToken(token: string | undefined): void;
  pause(): void;
  resume(): void;
  close(): void;
};
