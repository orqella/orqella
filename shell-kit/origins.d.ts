import type { Adapter, Module } from "./kit.js";
import type { Surface } from "./surfaces.js";

export function cleanPath(path: string): string;
export function brokerTargetPath(module: Module, path: string): string;
export function brokerWsTargetPath(module: Module, path: string): string;
export function createOriginPolicy(adapter?: Adapter): {
  required(): boolean;
  usable(module: Module): boolean;
  originFor(module: Module): string;
  frameSrc(module: Module, surface: Surface, path: string, nonce: string): string;
  sandbox(isolated: boolean): string;
  brokerPathAllowed(module: Module, path: string): boolean;
  brokerTargetPath: typeof brokerTargetPath;
  brokerWsTargetPath: typeof brokerWsTargetPath;
  messageOriginAllowed(module: Module, origin: string): boolean;
  messageOrigin(module: Module): string;
};
