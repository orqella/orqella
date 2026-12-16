const MAX_BYTES = 20 * 1024 * 1024;
const MAX_MS = 5 * 60 * 1000;

function recorderFor(stream, Recorder) {
  // Prefer MP4 on WebKit. Let the device choose if no advertised MIME works.
  for (const mimeType of ["audio/mp4", "audio/mp4;codecs=mp4a.40.2", "audio/webm;codecs=opus",
    "audio/webm", "audio/ogg;codecs=opus", "audio/ogg"]) {
    try {
      if (Recorder.isTypeSupported?.(mimeType)) return new Recorder(stream, { mimeType });
    } catch {}
  }
  return new Recorder(stream);
}

function encode(blob) {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result).split(",", 2)[1]);
    reader.onerror = () => reject(new Error("Could not read audio."));
    reader.readAsDataURL(blob);
  });
}

// The owner is the private channel's AbortSignal, never an ID supplied by
// the iframe. A reloaded document cannot collect its predecessor's clip.
export function createMicrophone(env = globalThis) {
  const active = new Map();
  const failures = new WeakMap();
  function release(owner, entry, error) {
    if (active.get(owner) !== entry) return;
    active.delete(owner);
    owner.removeEventListener("abort", entry.abort);
    clearTimeout(entry.limit);
    clearTimeout(entry.check);
    entry.checking?.abort();
    clearTimeout(entry.flush);
    clearTimeout(entry.finish);
    if (entry.recorder) {
      entry.recorder.ondataavailable = entry.recorder.onstop = entry.recorder.onerror = null;
      if (entry.recorder.state !== "inactive") {
        try { entry.recorder.stop(); } catch {}
      }
    }
    entry.stream?.getTracks().forEach(track => track.stop());
    entry.chunks.length = 0;
    if (error) {
      if (entry.reject) entry.reject(error);
      else failures.set(owner, error);
    }
  }
  async function start(owner, verify, request = owner) {
    owner.throwIfAborted();
    request.throwIfAborted();
    if (!env.isSecureContext) throw new Error("Microphone access requires HTTPS or localhost.");
    if (!env.navigator.mediaDevices?.getUserMedia || !env.MediaRecorder) {
      throw new Error("Microphone recording is not available in this browser.");
    }
    if (active.has(owner)) throw new Error("Microphone is already recording.");
    failures.delete(owner);
    const entry = { chunks: [], bytes: 0, verify };
    active.set(owner, entry);
    entry.abort = () => release(owner, entry, new Error("Microphone request cancelled."));
    owner.addEventListener("abort", entry.abort, { once: true });
    if (request !== owner) request.addEventListener("abort", entry.abort, { once: true });
    try {
      await new Promise((resolve, reject) => {
        entry.reject = reject;
        entry.limit = setTimeout(() => release(owner, entry, new Error("Microphone permission did not respond.")), 30000);
        (async () => {
          await verify();
          if (active.get(owner) !== entry) return;
          const stream = await env.navigator.mediaDevices.getUserMedia({
            audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true },
          });
          // A dismissed WebView prompt can settle after timeout or navigation.
          if (active.get(owner) !== entry) {
            stream.getTracks().forEach(track => track.stop());
            return;
          }
          entry.stream = stream;
          if (!stream.getAudioTracks().length) throw new Error("No microphone was available.");
          await verify();
          if (active.get(owner) !== entry) return;
          const recorder = entry.recorder = recorderFor(stream, env.MediaRecorder);
          recorder.ondataavailable = event => {
            if (!event.data?.size || active.get(owner) !== entry) return;
            entry.bytes += event.data.size;
            if (entry.bytes >= MAX_BYTES) return release(owner, entry, new Error("Recording reached the 20 MiB limit."));
            entry.chunks.push(event.data);
          };
          recorder.onerror = () => release(owner, entry, new Error("Microphone recording failed."));
          recorder.onstop = () => release(owner, entry, new Error("Microphone stopped unexpectedly."));
          clearTimeout(entry.limit);
          entry.limit = setTimeout(() => release(owner, entry, new Error("Recording reached the five-minute limit.")), MAX_MS);
          recorder.start(500);
          // The browser owns the tracks, so the daemon cannot stop them.
          // Check periodically during capture and again before disclosure.
          const check = async () => {
            if (active.get(owner) !== entry || entry.reject) return;
            const checking = entry.checking = new AbortController();
            const timeout = setTimeout(() => checking.abort(), 5000);
            try {
              await verify(checking.signal);
              if (active.get(owner) === entry && !entry.reject) entry.check = setTimeout(check, 1000);
            } catch (error) {
              release(owner, entry, error);
            } finally { clearTimeout(timeout); }
          };
          entry.check = setTimeout(check, 1000);
          entry.reject = null;
          resolve();
        })().catch(reject);
      });
      return { ok: true };
    } catch (error) {
      release(owner, entry);
      throw error;
    } finally {
      if (request !== owner) request.removeEventListener("abort", entry.abort);
    }
  }
  async function stop(owner) {
    const entry = active.get(owner);
    if (!entry) throw failures.get(owner) || new Error("This document is not recording.");
    if (!entry.recorder) {
      entry.abort();
      throw new Error("Microphone request cancelled.");
    }
    if (entry.reject) throw new Error("Recording is already stopping.");
    // Stop before checking the current grant: even a denied or stalled
    // request must release the microphone. Only disclose after verification.
    const clip = await new Promise((resolve, reject) => {
      entry.reject = reject;
      const recorder = entry.recorder;
      const finish = () => {
        if (active.get(owner) !== entry) return;
        const blob = new Blob(entry.chunks, { type: recorder.mimeType || "audio/webm" });
        release(owner, entry);
        resolve(blob);
      };
      recorder.onstop = finish;
      // Some WebKit versions omit the final stop event on short clips.
      entry.flush = setTimeout(() => {
        try { recorder.requestData?.(); } catch {}
        entry.finish = setTimeout(finish, 1000);
      }, 3000);
      try { recorder.stop(); } catch (error) { release(owner, entry, error); }
    });
    const audio = await encode(clip);
    await entry.verify();
    owner.throwIfAborted();
    return { audio, mime: clip.type, size: clip.size };
  }
  function cancelAll() {
    for (const entry of active.values()) entry.abort();
  }
  return Object.freeze({ start, stop, cancelAll });
}
