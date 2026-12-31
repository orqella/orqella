export function clearCheckpoints(owner: string): Promise<void>;
export function createCheckpoints(options: {
  namespace: string;
  verify(key: string): Promise<{ owner: string; binding: string; machine?: string }>;
  notify?(message: string): void;
}): {
  open(key: string, options: {
    schema: string;
    version?: number;
    restore(state: unknown): boolean | Promise<boolean>;
  }): Promise<{ save(state: unknown, options?: { dirty?: boolean }): Promise<void> }>;
  clearOwner(): Promise<void>;
  close(): Promise<void>;
};
