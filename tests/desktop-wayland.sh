#!/usr/bin/env bash
# Run a packaged Linux Desktop executable in a private compositor. No host
# display, session bus, writable home, daemon, network or checkout is visible.
set -euo pipefail
if [[ $# != 3 && $# != 4 ]]; then
  echo "Usage: $0 RELEASE_DAEMON DESKTOP_EXECUTABLE ATLAS_ARCHIVE [WINDOW_AWARE_OFFICIAL_ARCHIVE]" >&2
  exit 2
fi
official=()
if [[ $# == 4 ]]; then
  official=(--ro-bind "$(realpath "$4")" /official.tar.gz)
fi
# Optional verified, unpacked native dependencies. Overlay read-only inside
# the disposable namespace instead of installing packages on the host.
system=(--ro-bind /usr /usr)
if [[ -n ${ORQELLA_TEST_SYSROOT:-} ]]; then
  root=$(realpath "$ORQELLA_TEST_SYSROOT")
  test -d "$root/usr"
  system=(--overlay-src "$root/usr" --overlay-src /usr --ro-overlay /usr)
fi
tmp=$(mktemp -d)
trap 'if [[ $? == 0 ]]; then rm -rf "$tmp"; else echo "Native test artifacts: $tmp" >&2; fi' EXIT
if ! timeout 150 bwrap --die-with-parent --unshare-all --clearenv \
  "${system[@]}" --symlink usr/lib /lib --symlink usr/lib64 /lib64 --symlink usr/bin /bin \
  --ro-bind /etc/hosts /etc/hosts --ro-bind /etc/passwd /etc/passwd --ro-bind /etc/group /etc/group \
  --ro-bind /etc/fonts /etc/fonts --ro-bind /etc/machine-id /etc/machine-id --ro-bind /etc/nsswitch.conf /etc/nsswitch.conf \
  --ro-bind /etc/dbus-1 /etc/dbus-1 --ro-bind /var/cache/fontconfig /var/cache/fontconfig \
  --tmpfs /tmp --dir /tmp/user --tmpfs /run --dev /dev --proc /proc \
  --bind "$tmp" /test-artifacts \
  --ro-bind "$(realpath "$1")" /orqella --ro-bind "$(realpath "$2")" /orqella-desktop \
  --ro-bind "$(realpath "$3")" /atlas.tar.gz \
  "${official[@]}" \
  --ro-bind "$(realpath "$(dirname "$0")/desktop-app.mjs")" /desktop-app.mjs \
  --setenv PATH /usr/bin --setenv HOME /tmp/user --setenv LANG C.UTF-8 \
  --setenv ORQELLA_HOME /tmp/hub --chdir /tmp dbus-run-session -- bash -eu -o pipefail \
  2>"$tmp/session.log" <<'CHECK'
export XDG_RUNTIME_DIR=/tmp/run GDK_BACKEND=wayland LIBGL_ALWAYS_SOFTWARE=1
export WEBKIT_DISABLE_DMABUF_RENDERER=1 WEBKIT_DMABUF_RENDERER_FORCE_SHM=1
mkdir -m700 "$XDG_RUNTIME_DIR" hub hub/config sample
cat >hub/config/config.toml <<'CFG'
config_version = 3
machine_id = "desktop-test"
[[proxy]]
id = "saved"
title = "Saved"
host = "saved.orqella.localhost"
base_url = "http://127.0.0.1:32101"
[[proxy]]
id = "fresh"
title = "Fresh"
host = "fresh.orqella.localhost"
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
activate() {
  local review proof=()
  review=$(/orqella shell install "$1" --activate 2>review.log)
  jq -e --arg id "$2" '.manifest.product.id == $id' <<<"$review" >/dev/null
  if jq -e .manifest.connect_report <<<"$review" >/dev/null; then
    proof=(--reviewed-connect "$(jq -er .manifest.connect_report.tree_sha256 <<<"$review")")
  fi
  /orqella shell install "$1" --activate --approve "$(jq -er .digest <<<"$review")" "${proof[@]}" |
    jq -e .installed >/dev/null
}
activate /atlas.tar.gz io.orqella.examples.atlas
cat >sample/module.toml <<'MODULE'
schema=1
id="sample"
name="Sample"
api_version="1"
version="1.0.0"
entry="index.html"
overview="index.html"
overview_default=true
permissions=["app.open"]
MODULE
cat >sample/index.html <<'HTML'
<!doctype html>
<style>body{font:26px sans-serif;background:white;color:black}input{font:inherit;width:90%}</style>
<p id="status">Starting</p><input aria-label="Notes"><p id="preview"></p>
<script>
window.orqella.ready(context => {
  const status = document.querySelector("#status");
  const input = document.querySelector("input");
  input.oninput = () => document.querySelector("#preview").textContent = input.value;
  input.onkeydown = event => {
    if (event.key === "f" && context.surface === "page") {
      event.preventDefault();
      window.orqella.call("shell.fullscreen", { enabled: true }).then(result => {
        if (result.ok) status.textContent = "Fullscreen accepted";
      });
    }
    if (event.key === "Enter") window.orqella.call("app.open", {
      mount: "saved", handoff: "/pair", path: "/panel"
    }).catch(() => { status.textContent = "Launch failed"; });
  };
  const width = innerWidth;
  function report() {
    status.textContent = [context.client, context.surface, document.documentElement.dataset.orqellaMotion,
      innerWidth < width ? "enlarged" : "normal"].join(" ");
  }
  window.addEventListener("resize", report);
  report();
  if (context.surface === "page") {
    input.onfocus = () => { document.querySelector("#preview").textContent = "Ready to launch"; };
    input.onblur = () => { document.querySelector("#preview").textContent = ""; };
  }
});
</script>
HTML
/orqella module install /tmp/sample >/dev/null
printf 'output * mode 1440x960\nxwayland disable\ndefault_border none\n' >sway.conf
WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 sway -c /tmp/sway.conf >sway.log 2>&1 &
/orqella serve >hub.log 2>&1 &
daemon=$!
export WAYLAND_DISPLAY=wayland-1
for _ in {1..100}; do
  if [[ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]] && curl -fsS http://127.0.0.1:9477/healthz >/dev/null; then break; fi
  sleep .1
done
[[ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]]
curl -fsS http://127.0.0.1:9477/__orqella/ui/embedded > embedded.html
if ! grep -q "data-installation='official'" embedded.html; then
  echo "Use a release daemon with embedded fallback assets." >&2
  exit 1
fi
SWAYSOCK=$(echo "$XDG_RUNTIME_DIR"/sway-ipc*.sock)
export SWAYSOCK
dbus-update-activation-environment WAYLAND_DISPLAY XDG_RUNTIME_DIR GDK_BACKEND
dbus-monitor --session "type='method_call',interface='org.freedesktop.Notifications',member='Notify'" >notices.log &
node /desktop-app.mjs &
for _ in {1..100}; do
  if [[ -e app.ready ]]; then break; fi
  sleep .05
done
test -e app.ready
# Keep a keyboard and pointer attached before GTK starts. Headless Sway
# accepts cursor commands even with no pointer, but GTK then gets no events.
wtype -s 125000 -k F12 &
cc -x c - -o pointer -lwayland-client <<'C'
#include <wayland-client.h>
#include <string.h>
// Just create_virtual_pointer(null seat, new pointer); swaymsg drives it.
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
./pointer &
for _ in {1..50}; do
  if swaymsg -t get_seats | jq -e 'any(.[]; .capabilities % 4 == 3)' >/dev/null; then break; fi
  sleep .05
done
swaymsg -t get_seats | jq -e 'any(.[]; .capabilities % 4 == 3)' >/dev/null
# Older clients could share a WebView origin across profiles. Exercise
# startup migration before allowing even the embedded shell to run there.
profile="$HOME/.config/io.orqella.desktop/profile.json"
mkdir -p "$(dirname "$profile")"
mkdir -p "$HOME/Downloads"
echo 'XDG_DOWNLOAD_DIR="$HOME/Downloads"' >"$HOME/.config/user-dirs.dirs"
cat >"$profile" <<'JSON'
{
  "shell_port":19477,
  "shell_ports":{"local":19477,"first":19477,"second":19478},
  "app_origins":{"local|saved|saved.orqella.localhost":{"ip":7}},
  "hubs":[
    {"id":"first","name":"First","tailnet_url":"https://first.test:9443","tailnet_node_id":"one","machine_id":"first-hub"},
    {"id":"second","name":"Second","tailnet_url":"https://second.test:9443","tailnet_node_id":"two","machine_id":"second-hub"}
  ]
}
JSON
/orqella-desktop >client.log 2>&1 &
client=$!
expect() {
  local text attempt rect
  for ((attempt = 0; attempt < ${2:-15}; attempt++)); do
    kill -0 "$client"
    # Adjacent windows can put unrelated text on the same OCR line.
    if [[ ${3:-} == settings ]] && rect=$(swaymsg -t get_tree | jq -er '
      .. | objects | select(.name == "Desktop settings") | .rect | "\(.x),\(.y) \(.width)x\(.height)"'); then
      grim -g "$rect" screen.png
    elif [[ -n ${3:-} ]] && rect=$(swaymsg -t get_tree | jq -er --arg title "$3 · local — Orqella" '
      .. | objects | select(.name == $title) | .rect | "\(.x),\(.y) \(.width)x\(.height)"'); then
      grim -g "$rect" screen.png 2>/dev/null || grim screen.png
    else
      grim screen.png
    fi
    text=$(tesseract screen.png stdout --psm 11 2>/dev/null | tr '\n' ' ' | tr -s ' ')
    if grep -Eiq "$1" <<<"$text"; then echo "Visible: $1"; return; fi
    sleep .2
  done
  [[ ${4:-} == quiet ]] && return 1
  echo "Missing: $1" >&2
  cp screen.png /test-artifacts/screen.png
  tail -80 client.log > /test-artifacts/client.log
  swaymsg -t get_tree | jq -c '[.. | objects | select(.app_id != null) | {id,focused,name}]' >&2
  if [[ "$1" == "Socket login verified" ]]; then
    grep -Eio 'Opening app|Open this application|unlocked Orqella|Waiting for socket|Socket ended [0-9]+ (after|before) greeting|Checking child messages|Signing in|Launch failed [a-z_]+|Application open|Application closed|Login missing|Reloaded app' <<<"$text" >&2 || true
  else
    echo "Fixture screen: $text" >&2
  fi
  return 1
}
expect_id() {
  local id=$1 pattern=$2 attempts=${3:-20} text attempt rect
  for ((attempt = 0; attempt < attempts; attempt++)); do
    kill -0 "$client"
    rect=$(swaymsg -t get_tree | jq -er --argjson id "$id" '
      .. | objects | select(.id == $id) | .rect | "\(.x),\(.y) \(.width)x\(.height)"') || return 1
    grim -g "$rect" screen.png 2>/dev/null || grim screen.png
    text=$(tesseract screen.png stdout --psm 11 2>/dev/null | tr '\n' ' ' | tr -s ' ')
    if grep -Eiq "$pattern" <<<"$text"; then echo "Visible ($id): $pattern"; return; fi
    sleep .2
  done
  echo "Missing in window $id: $pattern" >&2
  echo "Window text: $text" >&2
  cp screen.png /test-artifacts/screen.png
  return 1
}
keys() { wtype -s 90 "$@" -s 100; sleep .25; }
desktop_id() {
  swaymsg -t get_tree | jq -er '[.. | objects | select(.app_id == "orqella-desktop" and
    (.name | endswith(" — Orqella") | not))] |
    select(length == 1) | .[0].id'
}
windows() {
  if [[ "$(desktop_id)" != "$main_id" ]]; then
    echo "Unexpected desktop window id (want $main_id)" >&2
    swaymsg -t get_tree | jq -c '[.. | objects | select(.app_id != null) | {id,focused,name}]' >&2
    return 1
  fi
  if ! swaymsg -t get_tree | jq -e --arg names "$*" --argjson id "$main_id" '
    [.. | objects | select(.app_id != null and .id != $id) | .name] | sort ==
      ($names | split(" ") | map(. + " · local — Orqella") | sort)' >/dev/null; then
    echo "Unexpected app windows, wanted: $*" >&2
    swaymsg -t get_tree | jq -c '[.. | objects | select(.app_id != null) | {id,focused,name}]' >&2
    return 1
  fi
}
app_id() {
  swaymsg -t get_tree | jq -er --arg title "$1 · local — Orqella" '
    [.. | objects | select(.name == $title)] | select(length == 1) | .[0].id'
}
window_ids() {
  swaymsg -t get_tree | jq -r --arg title "$1 · local — Orqella" '
    [.. | objects | select(.name == $title) | .id] | sort | map(tostring) | join(" ")'
}
window_count() {
  local ids
  read -r -a ids <<<"$(window_ids "$1")"
  echo "${#ids[@]}"
}
wait_window_count() {
  local title=$1 want=$2
  for ((attempt = 0; attempt < ${3:-100}; attempt++)); do
    if [[ "$(window_count "$title")" == "$want" ]]; then return 0; fi
    sleep .1
  done
  return 1
}
window_exists() {
  swaymsg -t get_tree | jq -e --argjson id "$1" '
    [.. | objects | select(.id == $id)] | length == 1' >/dev/null
}
fixture_counts() { curl -fsS http://127.0.0.1:32101/__counts; }
click_toolbar() {
  local x y
  # OCR only the top toolbar strip so adjacent window content cannot hide
  # the Back or Close app labels.
  grim -g "0,0 1440x100" screen.png
  read -r x y < <(tesseract screen.png stdout --psm 11 tsv 2>/dev/null |
    awk -v label="$1" '$1 == 5 && $8 < 100 && $12 == label {print int($7+$9/2), int($8+$10/2); exit}') || true
  if [[ -z ${x:-} || -z ${y:-} ]]; then
    echo "Toolbar label not found: $1" >&2
    cp screen.png /test-artifacts/screen.png
    tesseract screen.png stdout --psm 11 2>/dev/null >&2
    return 1
  fi
  echo "Clicking $1"
  swaymsg -q seat seat0 cursor set "$x" "$y"
  sleep .25
  swaymsg -q seat seat0 cursor press button1
  sleep .1
  swaymsg -q seat seat0 cursor release button1
  # The pointer survives restarts. Leaving it over Back lets GTK's
  # “Back (Alt+Left)” tooltip cover the next app's status heading.
  swaymsg -q seat seat0 cursor set 720 480
}
# wtype assigns successive keycodes starting at 1. Reserve the first 51
# using releases so WebKit gets the physical Period (KEY_DOT = 52).
pad=()
for key in {a..z} {0..9} F{1..15}; do pad+=(-p "$key"); done
shortcut() { keys "${pad[@]}" -M ctrl -M shift -s 80 -k period -s 100 -m shift -m ctrl; }
expect "desktop overview reduce normal"
main_id=$(desktop_id)
jq -e '.retired_ports == [19477] and .shell_ports.local == 19479 and
  .shell_ports.second == 19478 and (.shell_ports | has("first") | not) and
  [.hubs[].machine_id] == ["first-hub", "second-hub"]' "$profile" >/dev/null
curl -fsS http://127.0.0.1:19479/healthz | jq -e .ok >/dev/null
echo "Native Desktop retired the shared origin and preserved the independent profile"
tabs=()
for _ in {1..10}; do tabs+=(-k Tab -s 90); done
keys "${tabs[@]}"
keys "keep"
expect "keep"
keys -M ctrl -k comma -m ctrl
expect "machine selector"
keys -k Tab -s 100 -k Tab -s 100 -k Return
expect "Leave this dashboard"
keys -k Escape
expect "Local daemon"
keys -k Escape
windows
expect "keep"
echo "Stay kept the live module and its draft"
settings_id() {
  swaymsg -t get_tree | jq -er '[.. | objects | select(.name == "Desktop settings")] |
    select(length == 1) | .[0].id'
}
keys -M ctrl -k comma -m ctrl
expect "machine selector" 15 settings
panel_id=$(settings_id)
swaymsg -q "[con_id=$main_id] focus"
keys -M ctrl -k comma -m ctrl
test "$(settings_id)" = "$panel_id"
swaymsg -q "[con_id=$panel_id] kill"
expect "keep"
windows
echo "Repeated settings kept one window and native close preserved the draft"
shortcut
expect "unsaved work"
keys -k Return
keys " editing"
expect "keep editing"
keys -M ctrl -k equal -m ctrl
expect "desktop overview reduce enlarged"
keys -M ctrl -k 0 -m ctrl
expect "desktop overview reduce normal"
# Keep the paused draft until the user leaves. The native shortcut must
# work from the focused module even after the daemon has stopped.
kill "$daemon"
wait "$daemon" || true
expect "Desktop Settings" 60
test "$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:19479/healthz)" = 503
expect "keep editing"
windows
keys -M ctrl -k comma -m ctrl
expect "fresh dashboard session"
keys -k Tab -s 100 -k Tab -s 100 -k Return
expect "Leave this dashboard"
keys -k Escape
keys -k Escape
windows
expect "keep editing"
keys -M ctrl -k comma -m ctrl
expect "fresh dashboard session"
keys -k Tab -s 100 -k Tab -s 100 -k Return
expect "Leave this dashboard"
keys -k Tab -s 100 -k Return
expect "service is stopped or unreachable"
restart_service() {
  /orqella serve >restart.log 2>&1 &
  daemon=$!
  for _ in {1..80}; do
    if curl -fsS http://127.0.0.1:9477/healthz >/dev/null 2>&1; then return; fi
    sleep .1
  done
  return 1
}
sed -i 's/desktop-test/other-test/' hub/config/config.toml
restart_service
keys -k Return
expect "identity changed" 15 settings
kill "$daemon"
wait "$daemon" || true
sed -i 's/other-test/desktop-test/' hub/config/config.toml
restart_service
keys -k Return
expect "desktop overview reduce normal"
windows
echo "Local reconnect rejected a different installation and verified the original one"
keys "${tabs[@]}"
shortcut
expect "unsaved work"
keys -k Tab -s 100 -k Return
expect "Hub: desktop-test"
keys -k Tab -s 100 -k Return
expect "Open Sample"
keys -k F5
expect "desktop overview reduce normal"
keys "${tabs[@]}"
keys -k Return
expect "Socket login verified" 15 saved
windows saved
expect "Close app"
keys -M ctrl -k equal -m ctrl
expect "App enlarged"
keys -M ctrl -k 0 -m ctrl
expect "App normal"
keys -k Tab -s 100 -k Return
for _ in {1..40}; do
  if [[ -s "$HOME/Downloads/saved.txt" ]]; then break; fi
  sleep .05
done
printf 'app window download' | cmp - "$HOME/Downloads/saved.txt"
echo "The app view saved the authenticated file"
keys -k F5
expect "Reloaded app"
windows saved
keys -M ctrl -k w -m ctrl
expect "desktop overview reduce normal"
windows
echo "Atlas opened a separate app window and kept the dashboard"

# A correctly packaged but unusable dashboard can also ship global CSS
# that hides dialogs. The startup watchdog must still offer a way out.
/orqella shell init broken --id org.example.broken --name Broken >/dev/null
jq '.product.clients += ["desktop"]' broken/shell.json >updated.json
mv updated.json broken/shell.json
cat >broken/web/start.js <<'JS'
document.body.replaceChildren();
const css = document.createElement("style");
css.textContent = "dialog, body > div:empty {display:none!important} p {color:transparent!important}";
document.head.append(css);
throw new Error("deliberately broken");
JS
/orqella shell pack broken >/dev/null
activate broken/dist/orqella-shell-0.1.0.tar.gz org.example.broken
revision=$(/orqella shell list | jq -er .revision)
# A window-aware dashboard keeps focus inside the launching module. Move
# to the dashboard before F5 so the shortcut reloads the whole document.
swaymsg -q seat seat0 cursor set 12 12
swaymsg -q seat seat0 cursor press button1
swaymsg -q seat seat0 cursor release button1
keys -k F5
expect "script failed to start"
keys -k Tab -s 100 -k Tab -s 100 -k Return
expect "Open Sample"
test "$revision" = "$(/orqella shell list | jq -er .revision)"
echo "Linux Desktop offline recovery, keyboard editing, zoom, reload and failed startup passed"
if [[ -e /official.tar.gz ]]; then
  activate /official.tar.gz io.orqella.shell
  keys -k F5
  expect "Open Sample"
fi
keys -M ctrl -k k -m ctrl
keys "Sample"
keys -k Return
expect "desktop page reduce normal"
for _ in {1..24}; do
  keys -k Tab
  grim screen.png
  if tesseract screen.png stdout --psm 11 2>/dev/null | grep -iq "Ready to launch"; then break; fi
done
expect "Ready to launch"
keys "f"
expect "Fullscreen accepted"
swaymsg -t get_tree | jq -e --argjson id "$main_id" '.. | objects | select(.id == $id) | .fullscreen_mode == 1' >/dev/null
keys -k Return
expect "Socket login verified" 15 saved
windows saved
swaymsg -t get_tree | jq -e --argjson id "$main_id" '.. | objects | select(.id == $id) | .fullscreen_mode == 0' >/dev/null
echo "The app launch exited native fullscreen"
swaymsg -q "[con_id=$(app_id saved)] focus"
keys -M ctrl -k w -m ctrl
if [[ -e /official.tar.gz ]]; then
  expect "desktop page reduce normal"
  echo "Window-aware official kept its module mounted"
elif ! expect "desktop page reduce normal" 2 "" quiet; then
  # Earlier embedded dashboards use the native takeover/return callbacks.
  expect "Application closed"
  keys -M shift -k Tab -m shift -s 150 -k Return
  expect "desktop page reduce normal"
fi
windows

# Resolve the same mount on two peers in opposite orders across an actual
# Desktop restart. No external app, network or saved user profile is used.
/orqella shell init leases --id org.example.leases --name Leases >/dev/null
jq '.product.clients += ["desktop"]' leases/shell.json >updated.json
mv updated.json leases/shell.json
tar -C leases -xzf /atlas.tar.gz web/runtime/kit.js web/runtime/apps.js
cat >leases/web/start.js <<'JS'
import { presentApp } from "./runtime/apps.js";
import { createSession } from "./runtime/kit.js";
(async () => {
  const order = localStorage.getItem("peers") ? ["two", "one"] : ["one", "two"];
  for (const [mount, address] of [["saved", "127.0.0.7"], ["fresh", "127.0.1.2"]]) {
    const origin = await window.OrqellaClient.resolveApp({
      node: "local", mount, host: `${mount}.orqella.localhost`
    });
    if (new URL(origin).hostname !== address) throw Error("Wrong local app host");
  }
  const origins = {};
  for (const node of order) {
    const origin = await window.OrqellaClient.resolveApp({
      node, mount: "demo", host: `demo.${node}.orqella.localhost`
    });
    origins[node] = new URL(origin).hostname;
  }
  if (origins.one !== "127.0.2.2" || origins.two !== "127.0.3.2") throw Error("Wrong app host");
  localStorage.setItem("peers", "saved");
  document.body.innerHTML = `<h1>Verified peer order ${order.join(" ")}</h1>`;
  window.dispatchEvent(new Event("orqella:shell-ready"));
  const progress = document.createElement("h2");
  document.body.append(progress);
  progress.textContent = "Opening app";
  const siblingStatus = document.createElement("p");
  siblingStatus.id = "sibling-status";
  document.body.append(siblingStatus);
  const duplicateStatus = document.createElement("p");
  duplicateStatus.id = "duplicate-status";
  document.body.append(duplicateStatus);
  const stats = document.createElement("p");
  stats.id = "d009-stats";
  document.body.append(stats);
  const counts = { destination: 0, access: 0, handoff: 0, focus: 0 };
  function showStats() {
    stats.textContent = `focus ${counts.focus} grant ${counts.access} dest ${counts.destination} handoff ${counts.handoff}`;
  }
  showStats();
  const fetchPage = window.fetch.bind(window);
  const hub = createSession({
    transport(path, options) {
      if (path.startsWith("/api/v1/apps/destination")) counts.destination++;
      else if (path === "/api/v1/apps/access") counts.access++;
      else if (path === "/api/v1/apps/handoff") counts.handoff++;
      showStats();
      return fetchPage(path, options);
    },
  });
  const adapter = {
    ...hub.adapter,
    focusApp(destination, signal) {
      counts.focus++;
      showStats();
      return hub.adapter.focusApp(destination, signal);
    },
  };
  await hub.connect();
  const info = await hub.describe();
  const controller = new AbortController();
  let returns = 0;
  const payload = { node: "local", mount: "saved", host: "saved.orqella.localhost",
    url: "http://saved.orqella.localhost:9477/", handoff: "/pair", path: "/panel" };
  const siblingPayload = { node: "local", mount: "saved", host: "saved.orqella.localhost",
    url: "http://saved.orqella.localhost:9477/", path: "/panel" };
  const duplicatePayload = { node: "local", mount: "saved", host: "saved.orqella.localhost",
    url: "http://saved.orqella.localhost:9477/", path: "/", duplicate: true };
  // Same upstream, different app. Open without a handoff.
  const plain = new AbortController();
  const plainPayload = { node: "local", mount: "fresh", host: "fresh.orqella.localhost",
    url: "http://fresh.orqella.localhost:9477/", path: "/" };
  await presentApp(plainPayload, {
    hub, info, adapter, signal: plain.signal, onNative() { progress.textContent = "Plain app open"; },
  });
  showStats();
  // Simulate leaving the launcher, then opening another app and raising
  // the first one. The first document must survive both transitions.
  plain.abort();
  await new Promise(resolve => addEventListener("keydown", function start(event) {
    if (event.key === "n") {
      removeEventListener("keydown", start);
      resolve();
    }
  }));
  try {
    await presentApp({ ...payload, handoff: "/rejected", path: "/must-not-open" },
      { hub, info, adapter, signal: controller.signal });
    throw Error("Rejected handoff accepted");
  } catch (error) {
    if (error.code !== "handoff_failed") throw error;
  }
  await presentApp(payload, {
    hub, info, adapter, signal: controller.signal,
    onNative() { progress.textContent = "Application open"; },
    onReturn() { progress.textContent = ++returns === 1 && progress.textContent === "Application open"
      ? "Application closed" : "Unexpected close"; },
  }).catch(error => { progress.textContent = "Launch failed " + error.code; });
  showStats();
  addEventListener("keydown", event => {
    if (event.key === "p") {
      presentApp(plainPayload, { hub, info, adapter, signal: controller.signal }).then(showStats);
    }
    if (event.key === "s") {
      const sibling = new AbortController();
      presentApp(siblingPayload, {
        hub, info, adapter, signal: sibling.signal,
        onNative() { siblingStatus.textContent = "Sibling open"; },
        onReturn() { siblingStatus.textContent = "Sibling closed"; },
      }).then(showStats).catch(error => { siblingStatus.textContent = "Sibling failed " + error.code; });
    }
    if (event.key === "d") {
      const duplicate = new AbortController();
      presentApp(duplicatePayload, {
        hub, info, adapter, signal: duplicate.signal,
        onNative() { duplicateStatus.textContent = "Duplicate open"; },
        onReturn() { duplicateStatus.textContent = "Duplicate closed"; },
      }).then(showStats).catch(error => { duplicateStatus.textContent = "Duplicate failed " + error.code; });
    }
  });
})();
JS
/orqella shell pack leases >/dev/null
activate leases/dist/orqella-shell-0.1.0.tar.gz org.example.leases
saved_siblings() {
  local original sibling duplicate before after id
  local -a ids
  original=$(app_id saved)
  test "$(window_count saved)" = 1
  # Same-origin sibling at a non-root path with no handoff uses the shared
  # login cookie and same app storage while keeping a separate native window.
  before=$(fixture_counts)
  swaymsg -q "[con_id=$main_id] focus"
  keys -k s
  wait_window_count saved 2
  ids=($(window_ids saved))
  test "${#ids[@]}" = 2
  test "${ids[0]}" != "${ids[1]}"
  sibling=
  for id in "${ids[@]}"; do
    if [[ $id != "$original" ]]; then sibling=$id; fi
  done
  test -n "$sibling"
  window_exists "$original"
  expect_id "$sibling" "Socket login verified" 25
  after=$(fixture_counts)
  if ! jq -ne --argjson b "$before" --argjson a "$after" '
    $a.pair == $b.pair and $a.signIns == $b.signIns and
    $a.plain == $b.plain and $a.rootPanel == $b.rootPanel and
    $a.panel == ($b.panel + 1) and $a.upgrades == ($b.upgrades + 1)' >/dev/null; then
    echo "Unexpected sibling fixture counts: $before -> $after" >&2
    return 1
  fi
  windows fresh saved saved
  # Two live WebKit documents retain distinct unsent drafts through focus moves.
  swaymsg -q "[con_id=$original] focus"
  keys "alpha"
  expect_id "$original" "Draft alpha" 25
  swaymsg -q "[con_id=$sibling] focus"
  keys "beta"
  expect_id "$sibling" "Draft beta" 25
  swaymsg -q "[con_id=$original] focus"
  sleep .2
  expect_id "$original" "Draft alpha" 10
  swaymsg -q "[con_id=$sibling] focus"
  sleep .2
  expect_id "$sibling" "Draft beta" 10
  swaymsg -q "[con_id=$original] focus"
  sleep .2
  expect_id "$original" "Draft alpha" 10
  window_exists "$original"
  window_exists "$sibling"
  # Closing the newest window preserves the oldest document and its draft.
  swaymsg -q "[con_id=$sibling] focus"
  keys -M ctrl -k w -m ctrl
  wait_window_count saved 1
  if window_exists "$sibling"; then echo "Sibling window survived close" >&2; return 1; fi
  window_exists "$original"
  test "$(window_ids saved)" = "$original"
  windows fresh saved
  expect_id "$original" "Draft alpha" 15
  expect_id "$main_id" "Sibling closed" 20
  expect_id "$main_id" "Application open" 20
  # Existing cookie-login requests still succeed after the newest grant closes.
  swaymsg -q "[con_id=$original] focus"
  before=$(fixture_counts)
  keys -k F5
  for _ in {1..100}; do
    after=$(fixture_counts)
    if jq -ne --argjson b "$before" --argjson a "$after" '
      $a.pair == $b.pair and $a.signIns == $b.signIns and
      $a.plain == $b.plain and $a.rootPanel == $b.rootPanel and
      $a.panel == ($b.panel + 1) and $a.upgrades == ($b.upgrades + 1)' >/dev/null; then break; fi
    sleep .1
  done
  after=$(fixture_counts)
  if ! jq -ne --argjson b "$before" --argjson a "$after" '
    $a.pair == $b.pair and $a.signIns == $b.signIns and
    $a.plain == $b.plain and $a.rootPanel == $b.rootPanel and
    $a.panel == ($b.panel + 1) and $a.upgrades == ($b.upgrades + 1)' >/dev/null; then
    echo "Unexpected reload counts after sibling close: $before -> $after" >&2
    return 1
  fi
  expect_id "$original" "Reloaded app" 25
  # Explicit duplicate root launch bypasses focus and uses the saved root panel.
  swaymsg -q "[con_id=$main_id] focus"
  before=$(fixture_counts)
  keys -k d
  wait_window_count saved 2
  ids=($(window_ids saved))
  test "${#ids[@]}" = 2
  test "${ids[0]}" != "${ids[1]}"
  duplicate=
  for id in "${ids[@]}"; do
    if [[ $id != "$original" ]]; then duplicate=$id; fi
  done
  test -n "$duplicate"
  window_exists "$original"
  expect_id "$duplicate" "Socket login verified" 25
  after=$(fixture_counts)
  if ! jq -ne --argjson b "$before" --argjson a "$after" '
    $a.pair == $b.pair and $a.signIns == $b.signIns and
    $a.plain == $b.plain and $a.panel == ($b.panel + 1) and
    $a.rootPanel == ($b.rootPanel + 1) and $a.upgrades == ($b.upgrades + 1)' >/dev/null; then
    echo "Unexpected duplicate fixture counts: $before -> $after" >&2
    return 1
  fi
  windows fresh saved saved
  swaymsg -q "[con_id=$duplicate] focus"
  keys -M ctrl -k w -m ctrl
  wait_window_count saved 1
  if window_exists "$duplicate"; then echo "Duplicate window survived close" >&2; return 1; fi
  window_exists "$original"
  test "$(window_ids saved)" = "$original"
  windows fresh saved
  expect_id "$main_id" "Duplicate closed" 20
  expect_id "$main_id" "Application open" 20
  # Login and cookie ownership survive closing the newest duplicate as well.
  swaymsg -q "[con_id=$original] focus"
  before=$(fixture_counts)
  keys -k F5
  for _ in {1..100}; do
    after=$(fixture_counts)
    if jq -ne --argjson b "$before" --argjson a "$after" '
      $a.pair == $b.pair and $a.signIns == $b.signIns and
      $a.plain == $b.plain and $a.rootPanel == $b.rootPanel and
      $a.panel == ($b.panel + 1) and $a.upgrades == ($b.upgrades + 1)' >/dev/null; then break; fi
    sleep .1
  done
  after=$(fixture_counts)
  if ! jq -ne --argjson b "$before" --argjson a "$after" '
    $a.pair == $b.pair and $a.signIns == $b.signIns and
    $a.plain == $b.plain and $a.rootPanel == $b.rootPanel and
    $a.panel == ($b.panel + 1) and $a.upgrades == ($b.upgrades + 1)' >/dev/null; then
    echo "Unexpected reload counts after duplicate close: $before -> $after" >&2
    return 1
  fi
  expect_id "$original" "Reloaded app" 25
  windows fresh saved
  test "$(app_id saved)" = "$original"
  echo "Sibling and duplicate app views retained drafts, close ownership and shared login"
}
plain_app() {
  local visits before_counts after_counts
  expect "Isolated plain app"
  windows fresh
  plain_id=$(app_id fresh)
  swaymsg -q "[con_id=$main_id] focus"
  if [[ ${1:-} == wm ]]; then
    visits=$(cat plain-visits)
    before_counts=$(fixture_counts)
    keys -k F5
    expect "Verified peer order two one"
    expect "Isolated plain app" 15 fresh
    windows fresh
    test "$(window_count fresh)" = 1
    test "$(app_id fresh)" = "$plain_id"
    test "$(cat plain-visits)" = "$visits"
    # Ordinary root focus ran through Kit without issuing a grant or an
    # upstream document/sign-in request, and kept the same native window.
    expect_id "$main_id" "focus[[:space:]]*1[[:space:]]*grant[[:space:]]*0[[:space:]]*dest[[:space:]]*1[[:space:]]*handoff[[:space:]]*0" 25
    after_counts=$(fixture_counts)
    if ! jq -ne --argjson b "$before_counts" --argjson a "$after_counts" '$a == $b' >/dev/null; then
      echo "Pre-grant focus issued upstream requests: $before_counts -> $after_counts" >&2
      return 1
    fi
    swaymsg -q "[con_id=$main_id] focus"
    echo "A fresh launcher focused the existing root app across dashboard reload"
  fi
  keys -k n
  expect "Socket login verified"
  windows fresh saved
  echo "Verified two app windows beside dashboard"
  if [[ ${1:-} == siblings ]]; then
    saved_siblings
  fi
  swaymsg -q "[con_id=$main_id] focus"
  before_counts=$(fixture_counts)
  keys -k p
  sleep .4
  windows fresh saved
  test "$(app_id fresh)" = "$plain_id"
  after_counts=$(fixture_counts)
  if ! jq -ne --argjson b "$before_counts" --argjson a "$after_counts" '$a == $b' >/dev/null; then
    echo "Plain root focus issued upstream requests: $before_counts -> $after_counts" >&2
    return 1
  fi
  # Sway may mark an activation request urgent instead of granting focus.
  swaymsg -t get_tree | jq -e --argjson id "$plain_id" '.. | objects | select(.id == $id) | .focused or .urgent' >/dev/null
  swaymsg -q "[con_id=$plain_id] focus"
  if [[ ${1:-} == wm ]]; then
    swaymsg -q "[con_id=$plain_id] kill"
  else
    keys -M alt -k Left -m alt
  fi
  swaymsg -q "[con_id=$(app_id saved)] focus"
}
swaymsg -q seat seat0 cursor set 12 12
swaymsg -q seat seat0 cursor press button1
swaymsg -q seat seat0 cursor release button1
keys -k F5
plain_app wm
expect "Socket login verified"
windows saved
click_toolbar Back
expect "Previous page"
keys -M alt -k Left -m alt
expect "Application closed"
expect "Verified peer order two one"
windows
jq -e '.peer_app_origins.local | .["one|demo|demo.one.orqella.localhost"].ip == 2 and
  .["two|demo|demo.two.orqella.localhost"].ip == 3' "$profile" >/dev/null
test "$(stat -c %a "$profile")" = 600
kill "$client"
wait "$client" || true
/orqella-desktop >restarted.log 2>&1 &
client=$!
expect "Isolated plain app"
main_id=$(desktop_id)
live_id=$(app_id fresh)
keys -M ctrl -k comma -m ctrl
expect "machine selector" 15 settings
expect "Local daemon" 15 settings
keys -k Tab -s 100 -k Tab -s 100 -k Return
expect "Leave this dashboard" 15 settings
keys -k Return
# Verify Stay restored focus to the reconnect control in the narrow tile.
keys -k Return
expect "Leave this dashboard" 15 settings
keys -k Escape
keys -k Escape
windows fresh
test "$(app_id fresh)" = "$live_id"
echo "Stay preserved the existing app window"
plain_app
expect "Socket login verified"
windows saved
click_toolbar Close
expect "Application closed"
expect "Verified peer order two one"
windows
echo "Desktop retained private peer app addresses after restart"
kill "$client"
wait "$client" || true
# A remembered publisher sign-out takes precedence even with a working
# same-user daemon. Only a deliberate connection may leave Settings.
jq '.mode="signed_out" | .auto_connect=false | .last_target="first"' "$profile" >paused.json
mv paused.json "$profile"
/orqella-desktop >paused.log 2>&1 &
client=$!
expect "dashboard lost approval"
main_id=$(desktop_id)
if curl -fsS http://127.0.0.1:19479/healthz >/dev/null 2>&1; then exit 1; fi
keys -k Tab -s 150 -k Return
plain_app siblings
jq -e '.mode == "local" and .auto_connect' "$profile" >/dev/null
echo "Desktop waited for deliberate selection after sign-out"
expect "Reloaded app"
windows saved
live_id=$(app_id saved)
shortcut
expect "Hub: desktop-test"
test ! -e unexpected
windows saved
test "$(app_id saved)" = "$live_id"
swaymsg -q "[con_id=$main_id] focus"
keys -k F5
expect "Hub: desktop-test"
windows saved
test "$(app_id saved)" = "$live_id"
swaymsg -q "[con_id=$main_id] kill"
expect "Reloaded app" 15 saved
test "$(app_id saved)" = "$live_id"
swaymsg -t get_tree | jq -e '[.. | objects | select(.app_id != null)] | length == 1' >/dev/null
curl -fsS http://127.0.0.1:19479/healthz | jq -e .ok >/dev/null
timeout 10 /orqella-desktop >activation.log 2>&1
expect "Hub: desktop-test"
main_id=$(desktop_id)
windows saved
test "$(app_id saved)" = "$live_id"
keys -M ctrl -k comma -m ctrl
expect "machine selector" 15 settings
panel_id=$(settings_id)
swaymsg -q "[con_id=$main_id] kill"
swaymsg -q "[con_id=$live_id] kill"
expect "machine selector" 15 settings
curl -fsS http://127.0.0.1:19479/healthz | jq -e .ok >/dev/null
swaymsg -q "[con_id=$panel_id] kill"
wait "$client"
if curl -fsS http://127.0.0.1:19479/healthz >/dev/null 2>&1; then exit 1; fi
count=$(grep -c 'Orqella native notice' notices.log || true)
echo "App-owner notifications: $count"
test "$count" = 10
if grep -q 'Forbidden notice' notices.log; then exit 1; fi
echo "Native recovery, reload and Home closure preserved the app; last-window closure released the gateway"
echo "Only app-owner notifications reached D-Bus"
CHECK
then
  tail -12 "$tmp/session.log" >&2
  exit 1
fi
