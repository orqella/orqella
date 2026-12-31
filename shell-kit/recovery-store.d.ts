export interface Checkpoint {
  id: string;
  root: string;
  slot: string;
  destination: string;
  machine: string;
  module: string;
  owner: string;
  binding: string;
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
  epoch(owner: string, binding?: string): Promise<string>;
  put(record: Checkpoint, previous?: string, expectedEpoch?: string): Promise<void>;
  remove(predicate: (record: Checkpoint) => boolean): Promise<void>;
  invalidate(scope: { owner: string; binding?: string }): Promise<void>;
  close(): Promise<void>;
};
