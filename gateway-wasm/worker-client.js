// DOM-free loader for the same patched client as the document gateway.
// Kept beside the exact Go runtime and WASM by scripts/build-wasm.mjs.
import "./wasm_exec.js";

let runtime;
export async function createIPN(config) {
  runtime ??= (async () => {
    const go = new globalThis.Go();
    const response = await fetch(new URL("./main.wasm", import.meta.url));
    if (!response.ok) throw new Error("Browser connection could not load.");
    const wasm = await WebAssembly.instantiateStreaming(response, go.importObject);
    void go.run(wasm.instance).then(
      () => config.panicHandler?.("Browser connection stopped."),
      () => config.panicHandler?.("Browser connection stopped."),
    );
    if (typeof globalThis.newIPN !== "function") throw new Error("Browser connection did not initialize.");
  })();
  await runtime;
  return globalThis.newIPN(config);
}
