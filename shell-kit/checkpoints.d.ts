export interface PurgeScope {
  version: 1;
  installation: string;
  approval: string;
  generation: string;
  device: string;
  destination: { kind: "module" | "app" | "board"; id: string };
}
export function clearCheckpoints(owner: string): Promise<void>;
export function clearCheckpointScope(scope: PurgeScope): Promise<{
  state: "cleared";
  scope: PurgeScope;
  unscopedRetained: number;
}>;
export function createCheckpoints(options: {
  namespace: string;
  verify(key: string): Promise<{
    owner: string;
    binding: string;
    machine?: string;
    purgeScope?: PurgeScope;
  }>;
  notify?(message: string): void;
  requirePurgeScope?: boolean;
}): {
  open(key: string, options: {
    schema: string;
    version?: number;
    restore(state: unknown, options: { explicit: boolean }): boolean | Promise<boolean>;
  }): Promise<{
    save(state: unknown, options?: { dirty?: boolean }): Promise<void>;
    saved(): Promise<Array<{ id: string; updated: number }>>;
    restore(id: string): Promise<void>;
  }>;
  clearOwner(): Promise<void>;
  clearScope(scope: PurgeScope): Promise<{
    state: "cleared";
    scope: PurgeScope;
    unscopedRetained: number;
  }>;
  close(): Promise<void>;
};
