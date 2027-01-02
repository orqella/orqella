#!/usr/bin/env bash
# Real production Rust scoped-host bridge under disposable Sway/WebKitGTK.
# Usage: ORQELLA_TEST_SYSROOT=/path/to/webkit/sysroot tests/native-scoped-bridge.sh [OUTPUT_DIR]
set -euo pipefail
here=$(realpath "$(dirname "$0")")
repo=$(realpath "$here/..")
sysroot=${ORQELLA_TEST_SYSROOT:?Set ORQELLA_TEST_SYSROOT to the unpacked WebKitGTK/GTK development sysroot}
daemon=$(realpath "${ORQELLA_DAEMON_BIN:-/tmp/opencode/platform-demulsification-target/debug/orqella}")
test -x "$daemon"
out=${1:-/tmp/opencode/native-scoped-bridge-artifacts}
rm -rf "$out"
mkdir -p "$out"
target=${CARGO_TARGET_DIR:-$repo/client/target}

cd "$repo/client"
PKG_CONFIG_PATH="$sysroot/usr/lib/pkgconfig" \
CARGO_TARGET_DIR="$target" \
cargo test -p orqella-desktop --lib --features scoped-webkit-harness --no-run --message-format=json > "$out/cargo-build.json"
bin=$(python3 - "$out/cargo-build.json" <<'PY'
import json, sys
path = sys.argv[1]
for line in open(path, encoding="utf-8"):
    try:
        record = json.loads(line)
    except Exception:
        continue
    if record.get("reason") == "compiler-artifact" and record.get("executable"):
        target = record.get("target", {})
        if target.get("name") == "orqella_desktop_lib" and "lib" in target.get("kind", []):
            print(record["executable"])
            break
PY
)
test -n "$bin"
test -x "$bin"

timeout 420 bwrap --die-with-parent --unshare-all --clearenv \
  --overlay-src "$sysroot/usr" --overlay-src /usr --ro-overlay /usr \
  --symlink usr/lib /lib --symlink usr/lib64 /lib64 --symlink usr/bin /bin \
  --ro-bind /etc/hosts /etc/hosts --ro-bind /etc/passwd /etc/passwd --ro-bind /etc/group /etc/group \
  --ro-bind /etc/fonts /etc/fonts --ro-bind /etc/machine-id /etc/machine-id --ro-bind /etc/nsswitch.conf /etc/nsswitch.conf \
  --ro-bind /etc/dbus-1 /etc/dbus-1 --ro-bind /var/cache/fontconfig /var/cache/fontconfig \
  --tmpfs /tmp --dir /tmp/user --tmpfs /run --dev /dev --proc /proc \
  --bind "$out" /test-artifacts \
  --ro-bind "$bin" /native-bridge-test \
  --ro-bind "$daemon" /orqella \
  --setenv PATH /usr/bin --setenv HOME /tmp/user --setenv LANG C.UTF-8 --chdir /tmp \
  dbus-run-session -- bash -eu -o pipefail <<'INSIDE'
export XDG_RUNTIME_DIR=/tmp/run
export GDK_BACKEND=wayland
export LIBGL_ALWAYS_SOFTWARE=1
export WEBKIT_DISABLE_DMABUF_RENDERER=1
export WEBKIT_DMABUF_RENDERER_FORCE_SHM=1
export LD_LIBRARY_PATH=/usr/lib:/usr/lib/x86_64-linux-gnu
mkdir -m700 -p "$XDG_RUNTIME_DIR" /tmp/user /tmp/hub/config /tmp/module /tmp/profile /tmp/config
printf 'output * mode 1440x960\nxwayland disable\ndefault_border none\n' >/tmp/sway.conf
WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 sway -c /tmp/sway.conf >/test-artifacts/sway.log 2>&1 &
sway=$!
daemon_pid=
cleanup() {
  status=$?
  if [[ -n ${daemon_pid:-} ]]; then kill "$daemon_pid" 2>/dev/null || true; wait "$daemon_pid" 2>/dev/null || true; fi
  pkill -f '/tmp/module/backend.cjs' 2>/dev/null || true
  pkill -f '/orqella serve' 2>/dev/null || true
  kill "$sway" 2>/dev/null || true
  wait "$sway" 2>/dev/null || true
  exit "$status"
}
trap cleanup EXIT
export WAYLAND_DISPLAY=wayland-1
for _ in {1..100}; do [[ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]] && break; sleep .1; done
[[ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]] || { cat /test-artifacts/sway.log >&2; exit 1; }

cat >/tmp/hub/config/config.toml <<'CFG'
config_version = 3
machine_id = "bridge-hub"
proxy = []
[server]
port = 31940
[tailnet]
enabled = false
auto_serve = false
fleet = false
[shell]
auto_check = false
auto_apply = false
[onboarding]
completed = true
CFG
cat >/tmp/module/module.toml <<'MODULE'
schema = 1
id = "sample"
name = "Sample"
version = "1.0.0"
api_version = "1"
entry = "index.html"
permissions = ["backend"]
[backend]
kind = "sidecar"
command = ["node", "backend.cjs"]
sandbox = false
health_path = "/health"
ready_timeout_ms = 5000
MODULE
printf 'fixture-fetch-ok' >/tmp/module/data.txt
cat >/tmp/module/backend.cjs <<'BACKEND'
const http = require("node:http");
const crypto = require("node:crypto");
const token = process.env.ORQELLA_MODULE_TOKEN;
const port = Number(process.env.ORQELLA_MODULE_PORT);
const server = http.createServer((req, res) => {
  if (req.headers["x-orqella-module-token"] !== token) { res.statusCode = 403; return res.end("forbidden"); }
  if (req.url === "/health") { res.statusCode = 200; return res.end("ok"); }
  res.statusCode = 404; res.end("not found");
});
server.on("upgrade", (req, socket) => {
  if (req.headers["x-orqella-module-token"] !== token || !req.url.startsWith("/ws/")) {
    socket.end("HTTP/1.1 403 Forbidden\r\n\r\n"); return;
  }
  const key = req.headers["sec-websocket-key"];
  if (!key) { socket.end("HTTP/1.1 400 Bad Request\r\n\r\n"); return; }
  const accept = crypto.createHash("sha1")
    .update(key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest("base64");
  let response = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n" +
    `Sec-WebSocket-Accept: ${accept}\r\n`;
  const offered = req.headers["sec-websocket-protocol"];
  if (offered) {
    const selected = offered.split(",").map(value => value.trim()).filter(Boolean)[0];
    if (selected) response += `Sec-WebSocket-Protocol: ${selected}\r\n`;
  }
  socket.write(response + "\r\n");
  let buffer = Buffer.alloc(0);
  const send = (opcode, payload) => {
    const length = payload.length;
    let header;
    if (length < 126) header = Buffer.from([0x80 | opcode, length]);
    else if (length < 65536) {
      header = Buffer.alloc(4); header[0] = 0x80 | opcode; header[1] = 126;
      header.writeUInt16BE(length, 2);
    } else {
      header = Buffer.alloc(10); header[0] = 0x80 | opcode; header[1] = 127;
      header.writeBigUInt64BE(BigInt(length), 2);
    }
    socket.write(Buffer.concat([header, payload]));
  };
  socket.on("data", chunk => {
    buffer = Buffer.concat([buffer, chunk]);
    for (;;) {
      if (buffer.length < 2) return;
      const first = buffer[0], second = buffer[1];
      const opcode = first & 0x0f;
      const masked = (second & 0x80) !== 0;
      let length = second & 0x7f, offset = 2;
      if (length === 126) { if (buffer.length < 4) return; length = buffer.readUInt16BE(2); offset = 4; }
      else if (length === 127) { if (buffer.length < 10) return; length = Number(buffer.readBigUInt64BE(2)); offset = 10; }
      const maskLength = masked ? 4 : 0;
      if (buffer.length < offset + maskLength + length) return;
      const payload = Buffer.from(buffer.subarray(offset + maskLength, offset + maskLength + length));
      if (masked) {
        const mask = buffer.subarray(offset, offset + 4);
        for (let i = 0; i < payload.length; i += 1) payload[i] ^= mask[i % 4];
      }
      buffer = buffer.subarray(offset + maskLength + length);
      if (opcode === 0x1 || opcode === 0x2) send(opcode, payload);
      else if (opcode === 0x8) { send(0x8, payload); socket.end(); return; }
      else if (opcode === 0x9) send(0xA, payload);
      else if (opcode !== 0xA) return;
    }
  });
  socket.on("error", () => {});
});
server.listen(port, "127.0.0.1", () => console.log("ready"));
BACKEND
cat >/tmp/module/index.html <<'HTML'
<!doctype html><html><head><meta charset="utf-8"><title>Bridge Sample</title></head>
<body><p id="module-marker">Bridge fixture module</p>
<textarea id="draft" aria-label="Draft">initial</textarea>
<script>
(async () => {
  const report = (data) => parent.postMessage({ type: "orqella:bridge-test", ...data }, "*");
  try {
    await new Promise(resolve => window.orqella.ready(resolve));
    const draftElement = document.querySelector("#draft");
    const bootId = crypto.randomUUID();
    let restored = null;
    const checkpoints = await window.orqella.viewState({
      schema: "bridge-fixture.v1",
      version: 1,
      restore(state) { restored = state; return true; },
    });
    window.addEventListener("message", async (event) => {
      if (event.source !== parent) return;
      const data = event.data;
      if (!data || data.type !== "orqella:bridge-test-command") return;
      const reply = (payload) => parent.postMessage({
        type: "orqella:bridge-test-command-result", id: data.id,
        marker: location.hash, bootId, draft: draftElement.value, ...payload,
      }, "*");
      try {
        if (data.action === "info") return reply({ ok: true });
        if (data.action === "set-draft") {
          draftElement.value = typeof data.value === "string" ? data.value : "";
          await checkpoints.save({ marker: location.hash, draft: draftElement.value, bootId });
          return reply({ ok: true });
        }
        reply({ ok: false, error: "unknown command" });
      } catch (error) {
        reply({ ok: false, error: String(error) });
      }
    });
    let adapterVisible = false, deliverVisible = false;
    try { void parent.__orqellaScopedHostV1; adapterVisible = true; } catch (_) {}
    try { void parent.__orqellaScopedNativeDeliver; deliverVisible = true; } catch (_) {}
    const nativeHandlerVisible = typeof window.webkit?.messageHandlers?.orqellaScopedHost?.postMessage !== "undefined";
    const nativeDeliverVisible = typeof window.__orqellaScopedNativeDeliver !== "undefined";
    const errors = [];
    let fetchStatus = 0, fetchText = "";
    try {
      const response = await fetch("/m/sample/data.txt");
      fetchStatus = response.status;
      fetchText = await response.text();
    } catch (error) { errors.push("fetch:" + String(error)); }
    let wsOpen = false, wsEcho = "", wsClosed = false;
    try {
      await new Promise((resolve, reject) => {
        const socket = new WebSocket(`ws://${location.host}/m/sample/ws/echo`, ["fixture.echo.v1"]);
        const timer = setTimeout(() => reject(new Error("socket timeout")), 15000);
        socket.onopen = () => { wsOpen = true; socket.send("bridge-hello"); };
        socket.onmessage = (event) => { wsEcho = String(event.data); socket.close(); };
        socket.onclose = () => { wsClosed = true; clearTimeout(timer); resolve(); };
        socket.onerror = () => { clearTimeout(timer); reject(new Error("socket error")); };
      });
    } catch (error) { errors.push("socket:" + String(error)); }
    const marker = location.hash;
    await checkpoints.save({
      marker, draft: draftElement.value, bootId, fetchStatus, fetchText, wsOpen, wsEcho,
      restored: restored ? restored.marker || null : null,
    });
    report({
      kind: "report", marker, bootId, draft: draftElement.value,
      fetchStatus, fetchText, wsOpen, wsEcho, wsClosed,
      adapterVisible, deliverVisible, nativeHandlerVisible, nativeDeliverVisible,
      restored: restored ? restored.marker || null : null,
      saved: true, errors,
    });
  } catch (error) {
    report({ kind: "error", error: String(error), marker: location.hash });
  }
})();
</script></body></html>
HTML

env HOME=/tmp/user ORQELLA_HOME=/tmp/hub LANG=C.UTF-8 /orqella module install /tmp/module >/test-artifacts/install.log 2>&1
env HOME=/tmp/user ORQELLA_HOME=/tmp/hub LANG=C.UTF-8 /orqella serve >/test-artifacts/daemon.log 2>&1 &
daemon_pid=$!
for _ in {1..100}; do curl -fsS http://127.0.0.1:31940/healthz >/dev/null 2>&1 && break; sleep .1; done
curl -fsS http://127.0.0.1:31940/healthz >/dev/null
token=$(tr -d '\n' </tmp/hub/data/bootstrap.token)
node --input-type=module - "$token" <<'NODE'
const [token] = process.argv.slice(2);
const base = "http://127.0.0.1:31940";
const boot = await fetch(base + "/__orqella/bootstrap", {
  method: "POST", headers: { "X-Orqella": "1", "X-Orqella-Bootstrap": token },
});
if (!boot.ok) throw new Error("bootstrap failed " + boot.status);
const cookies = boot.headers.getSetCookie?.() || [boot.headers.get("set-cookie") || ""];
const pair = cookies.map(value => value.split(";")[0]).find(value => value.startsWith("orqella_session="));
if (!pair) throw new Error("missing Home session cookie");
const session = await (await fetch(base + "/__orqella/session", { headers: { Cookie: pair } })).json();
const headers = { Cookie: pair, "X-Orqella": "1", "X-Orqella-Session-Revision": session.session_revision };
const inventory = await (await fetch(base + "/api/v1/nodes/local/modules", { headers })).json();
const row = inventory.find(entry => entry.id === "sample");
if (!row) throw new Error("sample module not installed");
const grant = await fetch(base + "/api/v1/nodes/local/modules/sample/permissions/reviewed", {
  method: "POST", headers: { ...headers, "Content-Type": "application/json" },
  body: JSON.stringify({ permissions: ["backend"], permission_revision: row.permission_revision, sandbox_acknowledged: true }),
});
const granted = await grant.json();
if (!grant.ok || granted.sidecar_error) throw new Error("grant failed " + grant.status + " " + JSON.stringify(granted));
NODE

common_env=(
  HOME=/tmp/user LANG=C.UTF-8
  ORQELLA_TEST_DAEMON_URL=http://127.0.0.1:31940
  ORQELLA_TEST_BOOTSTRAP_TOKEN="$token"
  ORQELLA_TEST_MODULE=sample
  ORQELLA_TEST_MACHINE=bridge-hub
  ORQELLA_BRIDGE_TEST_PROFILE_DIR=/tmp/profile
  ORQELLA_BRIDGE_TEST_CONFIG_DIR=/tmp/config
  ORQELLA_BRIDGE_TEST_EXPECT_FILE=/tmp/expected-rows.json
  XDG_RUNTIME_DIR=/tmp/run GDK_BACKEND=wayland
  LIBGL_ALWAYS_SOFTWARE=1 WEBKIT_DISABLE_DMABUF_RENDERER=1 WEBKIT_DMABUF_RENDERER_FORCE_SHM=1
  LD_LIBRARY_PATH=/usr/lib:/usr/lib/x86_64-linux-gnu
)
env "${common_env[@]}" ORQELLA_BRIDGE_TEST_PHASE=main \
  /native-bridge-test scoped_host::webkit_tests::production_scoped_bridge_real_webkit \
  --ignored --nocapture --test-threads=1 2>&1 | tee /test-artifacts/phase-main.log
env "${common_env[@]}" ORQELLA_BRIDGE_TEST_PHASE=restart \
  /native-bridge-test scoped_host::webkit_tests::production_scoped_bridge_real_webkit \
  --ignored --nocapture --test-threads=1 2>&1 | tee /test-artifacts/phase-restart.log
env "${common_env[@]}" ORQELLA_HOME=/tmp/hub \
  ORQELLA_LOCAL_HUB=http://127.0.0.1:31940 \
  ORQELLA_TEST_DAEMON_PID="$daemon_pid" \
  ORQELLA_BRIDGE_TEST_PHASE=daemon-restart \
  /native-bridge-test scoped_host::webkit_tests::production_manager_local_daemon_restart_real_webkit \
  --ignored --nocapture --test-threads=1 2>&1 | tee /test-artifacts/phase-daemon-restart.log
INSIDE
