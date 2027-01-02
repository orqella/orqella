#!/usr/bin/env bash
# Run the real Linux Desktop remembered-module UI journey in a private
# compositor with a disposable daemon, profile, isolated keyring and an
# internal request-logging proxy. No host display, session bus, writable home,
# real daemon, real keychain or network is visible.
#
# Usage: ORQELLA_TEST_SYSROOT=/path/to/webkit/sysroot \
#        tests/desktop-remembered-modules.sh RELEASE_DAEMON DESKTOP_EXECUTABLE OFFICIAL_ARCHIVE
# Optional ORQELLA_TEST_ARTIFACTS keeps screenshots/logs at that path.
set -euo pipefail
if [[ $# != 3 ]]; then
  echo "Usage: $0 RELEASE_DAEMON DESKTOP_EXECUTABLE OFFICIAL_ARCHIVE" >&2
  exit 2
fi
daemon=$(realpath "$1")
desktop=$(realpath "$2")
official=$(realpath "$3")
test -x "$daemon"
test -x "$desktop"
test -f "$official"
system=(--ro-bind /usr /usr)
if [[ -n ${ORQELLA_TEST_SYSROOT:-} ]]; then
  root=$(realpath "$ORQELLA_TEST_SYSROOT")
  test -d "$root/usr"
  system=(--overlay-src "$root/usr" --overlay-src /usr --ro-overlay /usr)
fi
if [[ -n ${ORQELLA_TEST_ARTIFACTS:-} ]]; then
  out=$(realpath -m "$ORQELLA_TEST_ARTIFACTS")
  mkdir -p "$out"
else
  out=$(mktemp -d)
fi
trap 'status=$?; if [[ -z ${ORQELLA_TEST_ARTIFACTS:-} ]]; then if [[ $status == 0 ]]; then rm -rf "$out"; else echo "Native test artifacts: $out" >&2; fi; fi' EXIT
if ! timeout 300 bwrap --die-with-parent --unshare-all --clearenv \
  "${system[@]}" --symlink usr/lib /lib --symlink usr/lib64 /lib64 --symlink usr/bin /bin \
  --ro-bind /etc/hosts /etc/hosts --ro-bind /etc/passwd /etc/passwd --ro-bind /etc/group /etc/group \
  --ro-bind /etc/fonts /etc/fonts --ro-bind /etc/machine-id /etc/machine-id --ro-bind /etc/nsswitch.conf /etc/nsswitch.conf \
  --ro-bind /etc/dbus-1 /etc/dbus-1 --ro-bind /var/cache/fontconfig /var/cache/fontconfig \
  --tmpfs /tmp --dir /tmp/user --tmpfs /run --dir /run/user/1000 --dev /dev --proc /proc \
  --bind "$out" /artifacts \
  --ro-bind "$daemon" /orqella --ro-bind "$desktop" /orqella-desktop --ro-bind "$official" /official.tar.gz \
  --setenv PATH /usr/bin --setenv HOME /tmp/user --setenv LANG C.UTF-8 --setenv ORQELLA_HOME /tmp/hub \
  --setenv XDG_RUNTIME_DIR /run/user/1000 --setenv XDG_DATA_HOME /tmp/user/.local/share --setenv XDG_CONFIG_HOME /tmp/user/.config \
  --chdir /tmp dbus-run-session -- bash -eu -o pipefail 2>"$out/session.log" <<'INSIDE'
export XDG_RUNTIME_DIR=/run/user/1000
chmod 700 "$XDG_RUNTIME_DIR"
export GDK_BACKEND=wayland LIBGL_ALWAYS_SOFTWARE=1 WEBKIT_DISABLE_DMABUF_RENDERER=1 WEBKIT_DMABUF_RENDERER_FORCE_SHM=1
export LD_LIBRARY_PATH=/usr/lib:/usr/lib/x86_64-linux-gnu
cat >/tmp/ui-ocr.py <<'OCR_PY'
#!/usr/bin/env python3
import csv, io, os, re, subprocess, sys, tempfile
from collections import defaultdict

def identify_size(image):
    try:
        proc = subprocess.run(["identify", "-format", "%w %h", image], stdout=subprocess.PIPE,
                              stderr=subprocess.DEVNULL, text=True, check=True)
        width, height = map(int, proc.stdout.split())
        return width, height
    except Exception:
        return None

def tsv_lines(image, psm, offset=(0, 0), scale=1):
    proc = subprocess.run(
        ["tesseract", image, "stdout", "--psm", str(psm), "tsv"],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, check=False,
    )
    rows = list(csv.DictReader(io.StringIO(proc.stdout), delimiter="\t"))
    lines = defaultdict(list)
    ox, oy = offset
    for row in rows:
        if row.get("level") == "5" and row.get("text", "").strip():
            try:
                x = int(round(int(row["left"]) / scale)) + ox
                y = int(round(int(row["top"]) / scale)) + oy
                w = max(1, int(round(int(row["width"]) / scale)))
                h = max(1, int(round(int(row["height"]) / scale)))
            except Exception:
                continue
            lines[(int(row["block_num"]), int(row["par_num"]), int(row["line_num"]))].append(
                (x, y, w, h, row["text"])
            )
    return lines

def line_text(words):
    text = ""
    positions = []
    cursor = 0
    for x, y, w, h, token in words:
        if text:
            text += " "
            cursor += 1
        start = cursor
        text += token
        cursor += len(token)
        positions.append((start, cursor, x, y, w, h, token))
    return text, positions

def make_center_crop(image):
    size = identify_size(image)
    if not size:
        return None
    width, height = size
    cw, ch = max(1, int(width * 0.35)), max(1, int(height * 0.60))
    cx, cy = (width - cw) // 2, int(height * 0.15)
    scale = 2
    out = tempfile.mktemp(suffix=".png")
    subprocess.run(["convert", image, "-crop", f"{cw}x{ch}+{cx}+{cy}", "+repage",
                    "-resize", f"{scale * 100}%", out], stdout=subprocess.DEVNULL,
                   stderr=subprocess.DEVNULL, check=False)
    if not os.path.exists(out):
        return None
    return out, (cx, cy), scale

def make_regions(image):
    regions = [(image, (0, 0), 1, None)]
    crop = make_center_crop(image)
    if crop:
        regions.append((crop[0], crop[1], crop[2], crop[0]))
    return regions

def cleanup(regions):
    for path in [r[3] for r in regions if r[3]]:
        try:
            os.unlink(path)
        except OSError:
            pass

def mode_text(image):
    parts = []
    regions = make_regions(image)
    try:
        for img, offset, scale, temp in regions:
            for psm in (6, 11):
                proc = subprocess.run(
                    ["tesseract", img, "stdout", "--psm", str(psm)],
                    stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, check=False,
                )
                parts.append(proc.stdout or "")
    finally:
        cleanup(regions)
    sys.stdout.write("\n".join(parts))

def region_text(img, psm):
    proc = subprocess.run(
        ["tesseract", img, "stdout", "--psm", str(psm)],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, check=False,
    )
    return proc.stdout or ""

def mode_has(image, pattern):
    regex = re.compile(pattern, re.I)
    regions = make_regions(image)
    try:
        for img, offset, scale, temp in regions:
            for psm in (6, 11):
                if regex.search(region_text(img, psm)):
                    return 0
    finally:
        cleanup(regions)
    return 1

def mode_click(image, pattern):
    regex = re.compile(pattern, re.I)
    regions = make_regions(image)
    try:
        for img, offset, scale, temp in regions:
            for psm in (6, 11):
                lines = tsv_lines(img, psm, offset, scale)
                for key in sorted(lines, key=lambda k: (min(w[1] for w in lines[k]), min(w[0] for w in lines[k]))):
                    words = lines[key]
                    text, positions = line_text(words)
                    match = regex.search(text)
                    if not match:
                        continue
                    chosen = []
                    for start, end, x, y, w, h, token in positions:
                        if end <= match.start() or start >= match.end():
                            continue
                        chosen.append((x, y, w, h, token))
                    if not chosen:
                        chosen = words
                    x0 = min(w[0] for w in chosen)
                    y0 = min(w[1] for w in chosen)
                    x1 = max(w[0] + w[2] for w in chosen)
                    y1 = max(w[1] + w[3] for w in chosen)
                    print(f"{int((x0 + x1) / 2)} {int((y0 + y1) / 2)}")
                    return 0
    finally:
        cleanup(regions)
    print(f"OCR pattern not found: {pattern}", file=sys.stderr)
    return 1

if __name__ == "__main__":
    mode = sys.argv[1]
    if mode == "text":
        mode_text(sys.argv[2])
    elif mode == "has":
        sys.exit(mode_has(sys.argv[2], sys.argv[3]))
    elif mode == "click":
        sys.exit(mode_click(sys.argv[2], sys.argv[3]))
    else:
        raise SystemExit(2)
OCR_PY
chmod +x /tmp/ui-ocr.py
cat >/tmp/proxy.cjs <<'PROXY_JS'
const http = require("node:http");
const net = require("node:net");
const fs = require("node:fs");

const logPath = process.argv[2];
const blockFile = process.argv[3];
const listenPort = Number(process.argv[4]);
const targetPort = Number(process.argv[5]);

function log(line) {
  try { fs.appendFileSync(logPath, line + "\n"); } catch {}
}

const server = http.createServer((req, res) => {
  const path = req.url || "/";
  if (path.split("?")[0] === "/api/v1/views/approvals/revoke" && fs.existsSync(blockFile)) {
    log(`BLOCK ${req.method} ${path} 503`);
    res.writeHead(503, { "Content-Type": "application/json", "Cache-Control": "no-store" });
    res.end(JSON.stringify({ error: "approval_unavailable" }));
    return;
  }
  const upstream = http.request({
    host: "127.0.0.1", port: targetPort, method: req.method, path,
    headers: req.headers, timeout: 0,
  }, (up) => {
    log(`${req.method} ${path} ${up.statusCode}`);
    res.writeHead(up.statusCode || 502, up.headers);
    up.pipe(res);
  });
  upstream.on("error", (error) => {
    log(`ERROR ${req.method} ${path} ${error.code || error.message}`);
    if (!res.headersSent) res.writeHead(502, { "Content-Type": "text/plain" });
    res.end("proxy upstream error");
  });
  req.on("aborted", () => upstream.destroy());
  req.pipe(upstream);
});
server.requestTimeout = 0;
server.headersTimeout = 0;

server.on("upgrade", (req, socket, head) => {
  const path = req.url || "/";
  log(`UPGRADE ${req.method} ${path}`);
  const upstream = net.connect(targetPort, "127.0.0.1", () => {
    let raw = `${req.method} ${path} HTTP/1.1\r\n`;
    for (let i = 0; i < req.rawHeaders.length; i += 2) {
      raw += `${req.rawHeaders[i]}: ${req.rawHeaders[i + 1]}\r\n`;
    }
    raw += "\r\n";
    upstream.write(raw);
    if (head && head.length) upstream.write(head);
    socket.pipe(upstream).pipe(socket);
  });
  upstream.on("error", () => socket.destroy());
  socket.on("error", () => upstream.destroy());
});

server.listen(listenPort, "127.0.0.1", () => log(`LISTEN ${listenPort}->${targetPort}`));
PROXY_JS
mkdir -p /tmp/hub/config /tmp/user/.local/share/keyrings /tmp/user/.config /tmp/user/Downloads /tmp/sample
dbus-update-activation-environment XDG_RUNTIME_DIR HOME XDG_DATA_HOME XDG_CONFIG_HOME
printf '\n' | gnome-keyring-daemon --unlock --components=secrets --daemonize > /artifacts/keyring.log 2>&1
cat >/tmp/hub/config/config.toml <<'CFG'
config_version = 3
machine_id = "remembered-ui"
[[proxy]]
id = "demo"
title = "Demo"
host = "demo.orqella.localhost"
base_url = "http://127.0.0.1:32101"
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
cat >/tmp/sample/module.toml <<'MODULE'
schema=1
id="sample"
name="Sample"
api_version="1"
version="1.0.0"
entry="index.html"
permissions=["storage"]
MODULE
cat >/tmp/sample/index.html <<'HTML'
<!doctype html><meta charset="utf-8"><title>Sample remembered window</title>
<style>body{font:26px sans-serif;background:white;color:black;margin:24px}textarea{font:inherit;width:90%}</style>
<h1 id="heading">Sample remembered window</h1>
<textarea id="draft" aria-label="Draft" autofocus></textarea><p id="draftview"></p><p id="ready">loading</p>
<script>
const draft = document.getElementById("draft");
const draftview = document.getElementById("draftview");
draft.addEventListener("input", () => { draftview.textContent = "Draft " + draft.value; });
const focusDraft = () => { try { draft.focus(); } catch (_) {} };
focusDraft(); setTimeout(focusDraft, 50); setTimeout(focusDraft, 300);
addEventListener("focus", focusDraft);
addEventListener("keydown", event => {
  if (document.activeElement === draft || event.ctrlKey || event.metaKey || event.altKey || event.key.length !== 1) return;
  event.preventDefault(); focusDraft(); draft.value += event.key; draft.dispatchEvent(new Event("input"));
});
if (window.orqella && window.orqella.ready) window.orqella.ready(() => { document.getElementById("ready").textContent = "sample-ready"; });
else document.getElementById("ready").textContent = "sample-ready";
window.addEventListener("load", focusDraft);
</script>
HTML
/usr/bin/env HOME=/tmp/user ORQELLA_HOME=/tmp/hub /orqella module install /tmp/sample > /artifacts/install-module.log 2>&1
review=$(/usr/bin/env HOME=/tmp/user ORQELLA_HOME=/tmp/hub /orqella shell install /official.tar.gz --activate 2>/artifacts/review.log)
proof=()
if jq -e .manifest.connect_report <<<"$review" >/dev/null; then proof=(--reviewed-connect "$(jq -er .manifest.connect_report.tree_sha256 <<<"$review")"); fi
/usr/bin/env HOME=/tmp/user ORQELLA_HOME=/tmp/hub /orqella shell install /official.tar.gz --activate --approve "$(jq -er .digest <<<"$review")" "${proof[@]}" > /artifacts/install-shell.log 2>&1
printf 'output * mode 2880x1200\nxwayland disable\ndefault_border none\n' >/tmp/sway.conf
WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 sway -c /tmp/sway.conf >/artifacts/sway.log 2>&1 &
sway=$!
export WAYLAND_DISPLAY=wayland-1
for _ in {1..100}; do [[ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]] && break; sleep .1; done
[[ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]]
ENV=(env HOME=/tmp/user ORQELLA_HOME=/tmp/hub LANG=C.UTF-8)
"${ENV[@]}" /orqella serve >/artifacts/daemon.log 2>&1 &
daemon_pid=$!
for _ in {1..100}; do curl -fsS http://127.0.0.1:9477/healthz >/dev/null 2>&1 && break; sleep .1; done
curl -fsS http://127.0.0.1:9477/healthz >/dev/null
node /tmp/proxy.cjs /artifacts/proxy.log /artifacts/block-revoke 9476 9477 > /artifacts/proxy.stdout 2>&1 &
proxy_pid=$!
for _ in {1..100}; do curl -fsS http://127.0.0.1:9476/healthz >/dev/null 2>&1 && break; sleep .1; done
curl -fsS http://127.0.0.1:9476/healthz >/dev/null
SWAYSOCK=$(echo "$XDG_RUNTIME_DIR"/sway-ipc*.sock); export SWAYSOCK
dbus-update-activation-environment WAYLAND_DISPLAY XDG_RUNTIME_DIR GDK_BACKEND
wtype -s 125000 -k F12 &
cc -x c - -o /tmp/pointer -lwayland-client <<'C'
#include <wayland-client.h>
#include <string.h>
static const struct wl_interface pointer = { "zwlr_virtual_pointer_v1", 1 };
static const struct wl_interface *types[] = { &wl_seat_interface, &pointer };
static const struct wl_message create = { "create_virtual_pointer", "?on", types };
static const struct wl_interface manager = { "zwlr_virtual_pointer_manager_v1", 1, 1, &create };
static void global(void *data, struct wl_registry *reg, uint32_t id, const char *name, uint32_t version) {
  if (strcmp(name, manager.name)) return;
  struct wl_proxy *proxy = wl_registry_bind(reg, id, &manager, 1);
  wl_proxy_marshal_flags(proxy, 0, &pointer, 1, 0, NULL, NULL);
}
static void removed(void *data, struct wl_registry *reg, uint32_t id) {}
int main(void) {
  struct wl_display *display = wl_display_connect(NULL);
  if (!display) return 1;
  const struct wl_registry_listener listener = {global, removed};
  wl_registry_add_listener(wl_display_get_registry(display), &listener, NULL);
  while (wl_display_dispatch(display) >= 0) {}
}
C
/tmp/pointer &
for _ in {1..50}; do swaymsg -t get_seats | jq -e 'any(.[]; .capabilities % 4 == 3)' >/dev/null && break; sleep .05; done
ORQELLA_LOCAL_HUB=http://127.0.0.1:9476 /usr/bin/env HOME=/tmp/user XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" WAYLAND_DISPLAY="$WAYLAND_DISPLAY" GDK_BACKEND=wayland LIBGL_ALWAYS_SOFTWARE=1 WEBKIT_DISABLE_DMABUF_RENDERER=1 WEBKIT_DMABUF_RENDERER_FORCE_SHM=1 LD_LIBRARY_PATH="$LD_LIBRARY_PATH" /orqella-desktop > /artifacts/desktop.log 2>&1 &
client=$!
cleanup(){ status=$?; kill "$client" 2>/dev/null || true; kill "${proxy_pid:-}" 2>/dev/null || true; kill "$daemon_pid" 2>/dev/null || true; kill "$sway" 2>/dev/null || true; wait "$client" 2>/dev/null || true; wait "${proxy_pid:-}" 2>/dev/null || true; wait "$daemon_pid" 2>/dev/null || true; wait "$sway" 2>/dev/null || true; exit $status; }
trap cleanup EXIT

main_id(){ swaymsg -t get_tree | jq -er '[.. | objects | select(.app_id == "orqella-desktop" and ((.name | endswith(" — Orqella")) | not))] | select(length == 1) | .[0].id'; }
main_rect(){ swaymsg -t get_tree | jq -er '[.. | objects | select(.app_id == "orqella-desktop" and ((.name | endswith(" — Orqella")) | not))] | select(length == 1) | .[0].rect | "\(.x),\(.y) \(.width)x\(.height)"'; }
app_windows(){ swaymsg -t get_tree | jq -r '[.. | objects | select(.app_id == "orqella-desktop" and (.name | endswith(" — Orqella"))) | .id] | map(tostring) | join(" ")'; }
window_count(){ swaymsg -t get_tree | jq -r '[.. | objects | select(.app_id == "orqella-desktop" and (.name | endswith(" — Orqella")))] | length'; }
window_exists(){ swaymsg -t get_tree | jq -e --argjson id "$1" '[.. | objects | select(.id == $id)] | length == 1' >/dev/null; }
window_title(){ swaymsg -t get_tree | jq -r --argjson id "$1" '.. | objects | select(.id == $id) | .name'; }
wait_windows(){ local want=$1 attempts=${2:-80}; for ((i=0;i<attempts;i++)); do [[ "$(window_count)" == "$want" ]] && return 0; sleep .1; done; echo "Wanted $want app windows, got $(window_count): [$(app_windows)]" >&2; return 1; }
capture_main(){ local name=$1 rect; rect=$(main_rect 2>/dev/null || true); [[ -n "$rect" ]] || return 1; grim -g "$rect" "/artifacts/$name.png" 2>/dev/null || grim "/artifacts/$name.png" 2>/dev/null || true; }
capture_id(){ local id=$1 name=$2 rect; rect=$(swaymsg -t get_tree | jq -er --argjson id "$id" '.. | objects | select(.id == $id) | .rect | "\(.x),\(.y) \(.width)x\(.height)"' 2>/dev/null || true); [[ -n "$rect" ]] || return 1; grim -g "$rect" "/artifacts/$name.png" 2>/dev/null || grim "/artifacts/$name.png" 2>/dev/null || true; }
ocr_text(){ local name=$1; python3 /tmp/ui-ocr.py text "/artifacts/$name.png" > "/artifacts/$name.txt" 2>/dev/null || true; }
has_text(){ python3 /tmp/ui-ocr.py has "/artifacts/$1.png" "$2"; }
wait_text(){ local pattern=$1 attempts=${2:-40} name=${3:-wait}; for ((i=0;i<attempts;i++)); do if capture_main "$name" && has_text "$name" "$pattern"; then echo "Visible: $pattern"; return 0; fi; sleep .2; done; echo "Missing: $pattern" >&2; ocr_text "$name"; cat "/artifacts/$name.txt" >&2 || true; return 1; }
wait_id_text(){ local id=$1 pattern=$2 attempts=${3:-60} name=${4:-window}; for ((i=0;i<attempts;i++)); do if capture_id "$id" "$name" && has_text "$name" "$pattern"; then echo "Visible ($id): $pattern"; return 0; fi; sleep .2; done; echo "Missing in $id: $pattern" >&2; ocr_text "$name"; cat "/artifacts/$name.txt" >&2 || true; return 1; }
assert_main_has(){ local pattern=$1 name=$2 text; ocr_text "$name"; text=$(tr '\n' ' ' < "/artifacts/$name.txt" | tr -s ' '); if ! grep -Eiq "$pattern" <<<"$text"; then echo "Expected OCR /$pattern/ in $name" >&2; cat "/artifacts/$name.txt" >&2; return 1; fi; }
assert_main_not_has(){ local pattern=$1 name=$2 text; ocr_text "$name"; text=$(tr '\n' ' ' < "/artifacts/$name.txt" | tr -s ' '); if grep -Eiq "$pattern" <<<"$text"; then echo "Unexpected OCR /$pattern/ in $name" >&2; cat "/artifacts/$name.txt" >&2; return 1; fi; }
assert_id_has(){ local id=$1 pattern=$2 name=$3; ocr_text "$name"; if ! grep -Eiq "$pattern" "/artifacts/$name.txt"; then echo "Expected OCR /$pattern/ in $name" >&2; cat "/artifacts/$name.txt" >&2; return 1; fi; }
click_text(){ local pattern=$1 rect x y attempt; swaymsg -q "[con_id=$main_id] focus"; sleep .2; rect=$(main_rect); for ((attempt=0; attempt<30; attempt++)); do capture_main click; if coords=$(python3 /tmp/ui-ocr.py click "/artifacts/click.png" "$pattern" 2>/dev/null); then x=${coords% *}; y=${coords#* }; rx=${rect%%,*}; ry=${rect#*,}; ry=${ry% *}; x=$((x+rx)); y=$((y+ry)); echo "Click $pattern at $x,$y"; swaymsg -q seat seat0 cursor set "$x" "$y"; sleep .1; swaymsg -q seat seat0 cursor press button1; sleep .05; swaymsg -q seat seat0 cursor release button1; sleep .35; return 0; fi; sleep .2; done; echo "Cannot click $pattern" >&2; ocr_text click; cat /artifacts/click.txt >&2 || true; return 1; }
click_home(){ local rect rx ry; swaymsg -q "[con_id=$main_id] focus"; sleep .2; rect=$(main_rect); rx=${rect%%,*}; ry=${rect#*,}; ry=${ry% *}; rx=$((rx+70)); ry=$((ry+39)); echo "Click Home brand at $rx,$ry"; swaymsg -q seat seat0 cursor set "$rx" "$ry"; sleep .1; swaymsg -q seat seat0 cursor press button1; sleep .05; swaymsg -q seat seat0 cursor release button1; sleep .35; }
keys(){ wtype -s 90 "$@" -s 100; sleep .25; }
type_in_window(){ local id=$1 text=$2 rect rx ry; swaymsg -q "[con_id=$id] focus"; sleep .25; rect=$(swaymsg -t get_tree | jq -er --argjson id "$id" '.. | objects | select(.id == $id) | .rect | "\(.x),\(.y) \(.width)x\(.height)"'); rx=${rect%%,*}; ry=${rect#*,}; ry=${ry% *}; swaymsg -q seat seat0 cursor set $((rx+300)) $((ry+210)); sleep .1; swaymsg -q seat seat0 cursor press button1; sleep .05; swaymsg -q seat seat0 cursor release button1; sleep .25; keys "$text"; }
renew_count(){ grep -c 'POST /__orqella/approvals/v1/renew' /artifacts/proxy.log || true; }
block_count(){ grep -c '^BLOCK POST /api/v1/views/approvals/revoke' /artifacts/proxy.log || true; }
revoke_ok_count(){ grep -c 'POST /api/v1/views/approvals/revoke 200' /artifacts/proxy.log || true; }
wait_renew(){ local want=$1 attempts=${2:-60}; for ((i=0;i<attempts;i++)); do [[ "$(renew_count)" == "$want" ]] && return 0; sleep .1; done; echo "Wanted $want renew calls, got $(renew_count)" >&2; return 1; }
query_hub_approvals(){ local output=$1 action=$2 expected=$3 token; token=$(tr -d '\n' </tmp/hub/data/bootstrap.token); node --input-type=module - "$token" "$action" "$expected" "$output" <<'NODE'
import { writeFile } from "node:fs/promises";
const [token, action, expected, output] = process.argv.slice(2);
const base = "http://127.0.0.1:9477";
const boot = await fetch(base + "/__orqella/bootstrap", {
  method: "POST", headers: { "X-Orqella": "1", "X-Orqella-Bootstrap": token },
});
if (!boot.ok) throw new Error(`bootstrap failed ${boot.status}`);
const cookies = boot.headers.getSetCookie?.() || [boot.headers.get("set-cookie") || ""];
const pair = cookies.map(value => value.split(";")[0]).find(value => value.startsWith("orqella_session="));
if (!pair) throw new Error("missing Home session cookie");
const sessionResponse = await fetch(base + "/__orqella/session", { headers: { Cookie: pair } });
if (!sessionResponse.ok) throw new Error(`session failed ${sessionResponse.status}`);
const session = await sessionResponse.json();
if (!session.session_revision) throw new Error("missing session revision");
const response = await fetch(base + "/api/v1/views/approvals", {
  headers: { Cookie: pair, "X-Orqella": "1", "X-Orqella-Session-Revision": session.session_revision },
});
if (!response.ok) throw new Error(`approvals failed ${response.status}`);
const body = await response.json();
if (!Array.isArray(body.approvals)) throw new Error("invalid approvals response");
await writeFile(output, JSON.stringify(body, null, 2));
const rows = body.approvals.filter(record => record?.receipt?.action === action);
if (rows.length !== 1) throw new Error(`expected exactly one hub approval for ${action}, saw ${rows.length}`);
if (expected === "pending") {
  if (rows[0].revoked_at != null) throw new Error("pending hub approval is already revoked");
} else if (expected === "revoked") {
  if (typeof rows[0].revoked_at !== "string" || rows[0].revoked_at.length === 0) throw new Error("hub approval has no revoked_at");
} else throw new Error(`unknown expectation ${expected}`);
NODE
}
assert_window_private_dom_absent(){ local id=$1 name=$2; capture_id "$id" "$name"; ocr_text "$name"; if grep -Eiq "Sample remembered window|sample-ready|Draft forgetme" "/artifacts/$name.txt"; then echo "Concealed native window still exposed private module DOM" >&2; cat "/artifacts/$name.txt" >&2; return 1; fi; }

sleep 2
wait_text "Sample is installed|Open Sample" 60 home
main_id=$(main_id)
echo "main_id=$main_id"
# 1. Explicit Remember review and confirm.
click_text "\bSettings\b"
wait_text "Find a setting" 40 settings
click_text "\bApps\b"
wait_text "Remembered access on this device" 40 apps
click_text "Remember on this device"
wait_text "Confirm and remember" 50 review
ocr_text review
assert_main_has "Remember Sample on this device" review
assert_main_has "storage" review
assert_main_has "Review confirmation expires" review
echo "app windows during review: $(window_count)"
test "$(window_count)" = 0
test "$(renew_count)" = 0
click_text "Confirm and remember"
wait_text "Approval remembered for Sample|Open app window" 60 remembered
ocr_text remembered
assert_main_has "Remembered on this device" remembered
test "$(renew_count)" = 0
grep -q '"phase":"remembered"' /tmp/user/.config/io.orqella.desktop/scoped-approvals-v1.json
env HOME=/tmp/user XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" secret-tool search --all service io.orqella.desktop > /artifacts/secret-confirm.txt 2>&1
grep -q 'scoped-approval-v1-' /artifacts/secret-confirm.txt
echo "Remembered review/confirm and real keyring entry verified"
click_text "\bClose\b"
sleep .4

# 2. Home activation opens native window; second Home activation focuses same window before new grant.
click_home
wait_text "Open Sample" 40 home2
click_text "Open Sample"
wait_windows 1 80
app1=$(app_windows)
test -n "$app1"
echo "app1=$app1 title=$(window_title "$app1")"
wait_id_text "$app1" "Sample remembered window" 80 window1
wait_renew 1
type_in_window "$app1" "orig"
wait_id_text "$app1" "Draft orig" 50 window1-draft
ocr_text window1-draft
swaymsg -q "[con_id=$main_id] focus"; sleep .3
before_focus_renew=$(renew_count)
click_text "Open Sample"
wait_text "Focused Sample app window" 50 focused-status
ocr_text focused-status
sleep .3
test "$(renew_count)" = "$before_focus_renew"
test "$(window_count)" = 1
test "$(app_windows)" = "$app1"
swaymsg -t get_tree | jq -e --argjson id "$app1" '.. | objects | select(.id == $id) | (.focused == true or (.urgent // false) == true)' >/dev/null
wait_id_text "$app1" "Draft orig" 30 window1-after-focus
echo "Home focused existing native window without a new renewal grant"
# 3. Explicit duplicate opens a second independent window.
click_text "\bSettings\b"
wait_text "Find a setting" 40 settings2
click_text "\bApps\b"
wait_text "Open another view" 50 remembered-row
ocr_text remembered-row
before_dup_renew=$(renew_count)
click_text "Open another view"
wait_windows 2 80
ids=($(app_windows))
test "${#ids[@]}" = 2
test "${ids[0]}" != "${ids[1]}"
dup=
for id in "${ids[@]}"; do [[ "$id" != "$app1" ]] && dup=$id; done
test -n "$dup"
wait_renew $((before_dup_renew + 1))
wait_id_text "$dup" "Sample remembered window" 80 window-dup
echo "duplicate=$dup distinct from app1=$app1"
type_in_window "$dup" "dup"
wait_id_text "$dup" "Draft dup" 50 window-dup-draft
wait_id_text "$app1" "Draft orig" 30 window1-still-orig
ocr_text window-dup-draft
swaymsg -q "[con_id=$app1] focus"; sleep .3
wait_id_text "$app1" "Draft orig" 30 window1-still-orig2
echo "Duplicate has its own writable draft and independent DOM"
# 4. Close duplicate keeps original, Home and remembered approval; Home close keeps native window; closing last native window keeps Home/remembered.
swaymsg -q "[con_id=$dup] kill"
wait_windows 1 60
window_exists "$app1"
wait_id_text "$app1" "Draft orig" 30 window1-after-close
swaymsg -q "[con_id=$main_id] focus"; sleep .2
swaymsg -q "[con_id=$main_id] kill"
for _ in {1..80}; do [[ -z "$(main_id 2>/dev/null || true)" ]] && break; sleep .1; done
[[ -z "$(main_id 2>/dev/null || true)" ]]
window_exists "$app1"
wait_id_text "$app1" "Draft orig" 30 window1-main-closed
curl -fsS http://127.0.0.1:9477/healthz >/dev/null
ORQELLA_LOCAL_HUB=http://127.0.0.1:9476 timeout 10 /usr/bin/env HOME=/tmp/user XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" WAYLAND_DISPLAY="$WAYLAND_DISPLAY" GDK_BACKEND=wayland LIBGL_ALWAYS_SOFTWARE=1 WEBKIT_DISABLE_DMABUF_RENDERER=1 WEBKIT_DMABUF_RENDERER_FORCE_SHM=1 LD_LIBRARY_PATH="$LD_LIBRARY_PATH" /orqella-desktop > /artifacts/reactivate.log 2>&1 || true
for _ in {1..100}; do main_id=$(main_id 2>/dev/null || true); [[ -n "$main_id" ]] && break; sleep .1; done
test -n "$main_id"
window_exists "$app1"
wait_id_text "$app1" "Draft orig" 30 window1-home-reopened
wait_text "Open Sample|Find a setting|Remembered access" 40 home-reopened
echo "Home close hid launcher while native window stayed alive; second activation restored Home"
swaymsg -q "[con_id=$app1] kill"
wait_windows 0 60
click_home
wait_text "Open Sample" 40 home-after-close
before_reopen_renew=$(renew_count)
click_text "Open Sample"
wait_windows 1 80
app2=$(app_windows)
test -n "$app2"
wait_renew $((before_reopen_renew + 1))
wait_id_text "$app2" "Sample remembered window" 80 window2
type_in_window "$app2" "forgetme"
wait_id_text "$app2" "Draft forgetme" 50 window2-draft
echo "Closing every native window did not revoke remembered access; Home reopened a fresh window"
# 5. Forget exact pending and completion through real UI.
cp /tmp/user/.config/io.orqella.desktop/scoped-approvals-v1.json /artifacts/metadata-before-forget.json
click_text "\bSettings\b"
wait_text "Find a setting" 40 settings3
click_text "\bApps\b"
wait_text "Open another view" 50 remembered-row2
click_text "Forget$"
wait_text "Forget on this device" 50 forget-confirm
ocr_text forget-confirm
assert_main_has "Forget Sample" forget-confirm
assert_main_has "revokes its remembered hub approval" forget-confirm
touch /artifacts/block-revoke
click_text "Forget on this device"
wait_text "Cleared on this device|Forget pending" 80 forget-pending
ocr_text forget-pending
assert_main_has "Cleared on this device" forget-pending
assert_main_has "Hub revocation pending" forget-pending
assert_main_has "(Retry|reuy|Retr[a-z]*) (Forget|Forge)" forget-pending
assert_main_not_has "Forgotten on this device and hub approval revoked" forget-pending
test "$(block_count)" -ge 1
cp /tmp/user/.config/io.orqella.desktop/scoped-approvals-v1.json /artifacts/metadata-pending.json
jq -e -n --slurpfile p /artifacts/metadata-pending.json '
  ($p[0].records | length) == 1 and
  ($p[0].records[0].phase == "forget_pending_revoke") and
  ($p[0].records[0].local_purge_complete == true) and
  ($p[0].records[0].hub_revoke_complete == false) and
  ($p[0].records[0].intent.receipt.action == $p[0].records[0].action) and
  ($p[0].records[0].intent.scope.approval == $p[0].records[0].intent.receipt.id) and
  ($p[0].records[0].intent.scope.generation == $p[0].records[0].intent.receipt.generation) and
  ($p[0].records[0].intent.scope.device == $p[0].device) and
  ($p[0].records[0].intent.scope.destination == {"kind":"module","id":"sample"}) and
  ($p[0].records[0].intent.receipt.installation == $p[0].records[0].intent.scope.installation)
' >/dev/null
pending_action=$(jq -er '.records[0].action' /artifacts/metadata-pending.json)
query_hub_approvals /artifacts/hub-approvals-pending.json "$pending_action" pending
jq -e --arg action "$pending_action" '[.approvals[] | select(.receipt.action == $action)] | length == 1 and (.[0].revoked_at == null)' /artifacts/hub-approvals-pending.json >/dev/null
env HOME=/tmp/user XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" secret-tool search --all service io.orqella.desktop > /artifacts/secret-after-forget.txt 2>&1 || true
if grep -q 'scoped-approval-v1-' /artifacts/secret-after-forget.txt; then echo "Keychain credential survived local purge" >&2; cat /artifacts/secret-after-forget.txt >&2; exit 1; fi
test "$(window_count)" = 1
test "$(app_windows)" = "$app2"
window_exists "$app2"
assert_window_private_dom_absent "$app2" window-forget-pending
echo "Forget pending locally purged, cleared real keyring credential, and left hub revoke pending"
rm /artifacts/block-revoke
sleep .5
if ! has_text forget-pending "(Retry|reuy|Retr[a-z]*) (Forget|Forge)"; then echo "Pending modal did not retain Retry Forget before explicit retry" >&2; exit 1; fi
click_text "(Retry|reuy|Retr[a-z]*) (Forget|Forge)"
wait_text "Hub approval revoked|Forgotten on this device" 60 forget-complete
ocr_text forget-complete
assert_main_has "Cleared on this device" forget-complete
assert_main_has "Hub approval revoked" forget-complete
assert_main_has "Forgotten on this device and hub approval revoked" forget-complete
assert_main_not_has "(Retry|reuy|Retr[a-z]*) (Forget|Forge)" forget-complete
test "$(revoke_ok_count)" -ge 1
cp /tmp/user/.config/io.orqella.desktop/scoped-approvals-v1.json /artifacts/metadata-completed.json
jq -e -n --slurpfile p /artifacts/metadata-pending.json --slurpfile c /artifacts/metadata-completed.json '
  ($c[0].records | length) == 1 and
  ($c[0].records[0].phase == "forgotten_revoked") and
  ($c[0].records[0].action == $p[0].records[0].action) and
  ($c[0].records[0].local_generation == ($p[0].records[0].local_generation + 1)) and
  ($c[0].records[0].finalized.action == $p[0].records[0].action) and
  ($c[0].records[0].finalized.local_generation == $p[0].records[0].local_generation) and
  ($c[0].records[0].finalized.device == $c[0].device) and
  ($c[0].device == $p[0].device) and
  ($c[0].records[0].finalized.scope == $p[0].records[0].intent.scope) and
  (($c[0].records[0] | has("intent")) | not) and
  (($c[0].records[0] | has("local_purge_complete")) | not) and
  (($c[0].records[0] | has("hub_revoke_complete")) | not)
' >/dev/null
query_hub_approvals /artifacts/hub-approvals-completed.json "$pending_action" revoked
jq -e --arg action "$pending_action" '[.approvals[] | select(.receipt.action == $action)] | length == 1 and (.[0].revoked_at | type == "string" and length > 0)' /artifacts/hub-approvals-completed.json >/dev/null
test "$(window_count)" = 1
test "$(app_windows)" = "$app2"
window_exists "$app2"
assert_window_private_dom_absent "$app2" window-forget-complete
echo "Forget completion verified after explicit retry"
click_text "\bClose\b"
sleep .4
click_text "Access & devices"
wait_text "No active remembered approvals" 60 access-after-forget
ocr_text access-after-forget
assert_main_has "No active remembered approvals" access-after-forget
assert_main_has "Forgotten or revoked approvals" access-after-forget
assert_main_not_has "(Retry|reuy|Retr[a-z]*) (Forget|Forge)" access-after-forget
test "$(window_count)" = 1
test "$(app_windows)" = "$app2"
window_exists "$app2"
assert_window_private_dom_absent "$app2" window-forget-end
echo "app windows at end: $(window_count)"
echo "proxy renew count=$(renew_count) block=$(block_count) revoke_ok=$(revoke_ok_count)"
echo FULL_JOURNEY_DONE
INSIDE
then
  tail -40 "$out/session.log" >&2 || true
  exit 1
fi
