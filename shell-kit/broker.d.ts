import type { Module } from "./kit.js";
import type { Surface } from "./surfaces.js";

export function cleanModuleInnerPath(path: string): string;
export function nestedDocument(module: Pick<Module, "id" | "remote_node">, path: string, signal: AbortSignal): Promise<string>;
export function createModuleBroker(binding: {
  module: Module; origin: string; surface: Surface; nonce: string;
  isCurrent(): boolean;
}): {
  readonly nonce: string;
  receive(message: unknown, port: MessagePort): void;
  updateSocketToken(token: string | undefined): void;
  pause(): void;
  resume(): void;
  close(): void;
};
