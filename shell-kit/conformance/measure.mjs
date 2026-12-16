// Run separately on an idle host. Output aggregate timings and counts only.
import { machine } from "./fleet.mjs";

const { chromium } = await import(process.env.PLAYWRIGHT_MODULE || "playwright");
const cleanup = [];
try {
  const fixture = { after: fn => cleanup.push(fn) };
  const peer = process.env.MEASURE_PEER ? await machine(fixture, { version: "2.0.0" }) : null;
  const hub = await machine(fixture, { machineId: "benchmark", peer });
  const latency = Number(process.env.MEASURE_LATENCY_MS || 0);
  if (!Number.isSafeInteger(latency) || latency < 0 || latency > 500) throw new Error("Invalid benchmark latency");
  if (process.env.MEASURE_CHOOSER) {
    const { revision } = JSON.parse(hub.shell("list"));
    hub.shell("change", revision, JSON.stringify({ action: "overrides", enabled: true }));
  }
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH,
    args: ["--enable-precise-memory-info"] });
  cleanup.push(() => browser.close());
  const samples = { cold: [], warm: [] };
  const recovery = [];
  const path = peer ? "/" : "/?module=sample";
  for (let i = 0; i < 7; i++) {
    const page = await browser.newPage();
    page.setDefaultTimeout(7000);
    // Locator retries can add half a second when a second navigation moves
    // readiness just past a polling boundary. Timestamp the fixture's first
    // visible result in the renderer; still assert visibility independently.
    let rendered, requests, transfer, signalRendered;
    await page.exposeFunction("fixtureRendered", () => {
      rendered ??= { at: performance.now(), requests, transfer };
      signalRendered();
    });
    const expected = `local:page:sample:${peer ? "2.0.0" : "1.0.0"}`;
    await page.addInitScript(expected => {
      if (window === top || !location.pathname.includes("/m/sample/")) return;
      const observer = new MutationObserver(() => {
        const text = document.querySelector("p");
        if (text?.textContent !== expected) return;
        observer.disconnect();
        requestAnimationFrame(function visible() {
          if (text.getClientRects().length) window.fixtureRendered();
          else requestAnimationFrame(visible);
        });
      });
      observer.observe(document, { childList: true, subtree: true, characterData: true });
    }, expected);
    const cdp = await page.context().newCDPSession(page);
    await cdp.send("Network.enable");
    if (latency) await cdp.send("Network.emulateNetworkConditions", {
      offline: false, latency, downloadThroughput: -1, uploadThroughput: -1,
    });
    // The public deep link always opens the local copy. Recreate the official
    // shell's saved peer entry instead, using each build's own storage key.
    if (peer) await page.addInitScript(() => {
      if (window !== top || sessionStorage.bench) return;
      sessionStorage.bench = "1";
      for (const prefix of ["", "orqella.preferences.v1:io.orqella.shell:official:benchmark::"]) {
        localStorage.setItem(prefix + "orqella.node", "peer");
        localStorage.setItem(prefix + "orqella.view.v1", JSON.stringify({ view: "module:sample", node: "peer" }));
      }
    });
    page.on("request", () => requests++);
    cdp.on("Network.loadingFinished", ({ encodedDataLength }) => transfer += encodedDataLength);
    for (const mode of ["cold", "warm"]) {
      requests = transfer = 0;
      rendered = undefined;
      const firstFrame = new Promise(resolve => { signalRendered = resolve; });
      const start = performance.now();
      if (mode === "cold") await hub.unlock(page, path);
      else await page.goto(hub.origin + path);
      const module = page.frameLocator('iframe[src*="/m/sample/"]').locator("p", { hasText: expected });
      await module.waitFor();
      const locatorMs = Math.round(performance.now() - start);
      let deadline;
      try {
        await Promise.race([firstFrame, new Promise((_, reject) => {
          deadline = setTimeout(() => reject(new Error("Missing fixture render signal")), 2000);
        })]);
      } finally { clearTimeout(deadline); }
      await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
      const sample = { elapsed: Math.round(rendered.at - start), locatorMs,
        requests: rendered.requests, transfer: rendered.transfer };
      await cdp.send("HeapProfiler.collectGarbage");
      sample.heap = await page.evaluate(() => performance.memory.usedJSHeapSize);
      samples[mode].push(sample);
    }
    if (process.env.MEASURE_RECOVERY) {
      const start = performance.now();
      await page.goto(hub.origin + "/__orqella/recovery");
      await page.locator("#install").waitFor();
      await page.getByText("Open official UI once").click({ trial: true });
      recovery.push(Math.round(performance.now() - start));
    }
    await page.close();
  }
  const health = await (await fetch(hub.origin + "/healthz")).json();
  console.log(JSON.stringify({ daemon: health.version, build: health.commit, shell: health.shell_version,
    chromium: browser.version(), chooser: Boolean(process.env.MEASURE_CHOOSER), target: peer ? "peer" : "local",
    simulatedClientLatencyMs: latency }));
  for (const [mode, values] of Object.entries(samples)) {
    for (const field of Object.keys(values[0])) {
      const sorted = values.map(v => v[field]).sort((a, b) => a - b);
      console.log(mode, field, { median: sorted[3], worst: sorted.at(-1) });
    }
  }
  if (recovery.length) {
    console.log("recovery", { median: recovery.sort((a, b) => a - b)[3], worst: recovery.at(-1) });
    if (!latency && recovery.at(-1) > 2000) process.exitCode = 1;
  }
} finally {
  for (const close of cleanup.reverse()) await close();
}
