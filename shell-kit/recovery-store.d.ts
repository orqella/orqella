export interface PurgeScope {
  version: 1;
  installation: string;
  approval: string;
  generation: string;
  device: string;
  destination: { kind: "module" | "app" | "board"; id: string };
}
export interface Checkpoint {
  id: string;
  root: string;
  slot: string;
  destination: string;
  machine: string;
  module: string;
  owner: string;
  binding: string;
  purgeScope?: PurgeScope;
  schema: string;
  version: number;
  state: unknown;
  dirty: boolean;
  updated: number;
  bytes?: number;
}
export const MAX_CHECKPOINT: number;
export function openRecoveryStore(): {
  list(): Promise<Checkpoint[]>;
  /** Rejects while an origin purge is pending; a returned token is usable. */
  epoch(owner: string, binding?: string, purgeScope?: PurgeScope): Promise<string>;
  put(record: Checkpoint, previous?: string, expectedEpoch?: string): Promise<void>;
  remove(predicate: (record: Checkpoint) => boolean): Promise<void>;
  invalidate(scope: { owner: string; binding?: string }): Promise<void>;
  beginPurge(scope: PurgeScope): Promise<{ state: "pending" | "cleared"; scope: PurgeScope }>;
  purgeScope(scope: PurgeScope): Promise<{
    state: "cleared";
    scope: PurgeScope;
    unscopedRetained: number;
  }>;
  purgeStatus(scope: PurgeScope): Promise<"none" | "pending" | "cleared">;
  /** Begin an explicit origin purge; carries the immutable operation token. */
  beginOriginPurge(): Promise<{ state: "pending"; token: string }>;
  /**
   * Complete the exact pending operation for token. Same-token retries after
   * completion return cleared without deleting newer rows; stale tokens reject.
   * Omit token only to start/join a new explicit origin purge operation.
   */
  purgeOrigin(token?: string): Promise<{ state: "cleared"; token: string }>;
  close(): Promise<void>;
};
