export interface Microphone {
  start(owner: AbortSignal, verify: (signal?: AbortSignal) => Promise<void>, request?: AbortSignal): Promise<{ ok: true }>;
  stop(owner: AbortSignal): Promise<{ audio: string; mime: string; size: number }>;
  cancelAll(): void;
}
export function createMicrophone(): Microphone;
