#!/usr/bin/env bash
# Run a packaged Linux Desktop executable in a private compositor. No host
# display, session bus, writable home, daemon, network or checkout is visible.
set -euo pipefail
if [[ $# != 3 ]]; then
  echo "Usage: $0 RELEASE_DAEMON DESKTOP_EXECUTABLE ATLAS_ARCHIVE" >&2
  exit 2
fi
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
if ! timeout 90 bwrap --die-with-parent --unshare-all --clearenv \
  --ro-bind /usr /usr --symlink usr/lib /lib --symlink usr/lib64 /lib64 --symlink usr/bin /bin \
  --ro-bind /etc/hosts /etc/hosts --ro-bind /etc/passwd /etc/passwd --ro-bind /etc/group /etc/group \
  --ro-bind /etc/fonts /etc/fonts --ro-bind /etc/machine-id /etc/machine-id --ro-bind /etc/nsswitch.conf /etc/nsswitch.conf \
  --ro-bind /etc/dbus-1 /etc/dbus-1 --ro-bind /var/cache/fontconfig /var/cache/fontconfig \
  --tmpfs /tmp --dir /tmp/user --tmpfs /run --dev /dev --proc /proc \
  --ro-bind "$(realpath "$1")" /orqella --ro-bind "$(realpath "$2")" /orqella-desktop \
  --ro-bind "$(realpath "$3")" /atlas.tar.gz \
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
base_url = "http://127.0.0.1:32102"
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
permissions=[]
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
  const width = innerWidth;
  function report() {
    status.textContent = [context.client, context.surface, document.documentElement.dataset.orqellaMotion,
      innerWidth < width ? "enlarged" : "normal"].join(" ");
  }
  window.addEventListener("resize", report);
  report();
});
</script>
HTML
/orqella module install /tmp/sample >/dev/null
printf 'output * mode 1440x960\nxwayland disable\ndefault_border none\n' >sway.conf
WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 sway -c /tmp/sway.conf >sway.log 2>&1 &
/orqella serve >hub.log 2>&1 &
export WAYLAND_DISPLAY=wayland-1
for _ in {1..100}; do
  if [[ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]] && curl -fsS http://127.0.0.1:9477/healthz >/dev/null; then break; fi
  sleep .1
done
[[ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]]
SWAYSOCK=$(echo "$XDG_RUNTIME_DIR"/sway-ipc*.sock)
export SWAYSOCK
dbus-update-activation-environment WAYLAND_DISPLAY XDG_RUNTIME_DIR GDK_BACKEND
# Keep a keyboard attached between gestures, including before GTK starts.
wtype -s 95000 -k F12 &
sleep .2
# Older clients could share a WebView origin across profiles. Exercise
# startup migration before allowing even the embedded shell to run there.
profile="$HOME/.config/io.orqella.desktop/profile.json"
mkdir -p "$(dirname "$profile")"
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
  local text
  for _ in {1..15}; do
    kill -0 "$client"
    grim screen.png
    text=$(tesseract screen.png stdout --psm 11 2>/dev/null | tr '\n' ' ')
    if grep -Eiq "$1" <<<"$text"; then echo "Visible: $1"; return; fi
    sleep .2
  done
  echo "Missing: $1" >&2
  return 1
}
keys() { wtype -s 90 "$@" -s 100; sleep .25; }
# wtype assigns successive keycodes starting at 1. Reserve the first 51
# using releases so WebKit gets the physical Period (KEY_DOT = 52).
pad=()
for key in {a..z} {0..9} F{1..15}; do pad+=(-p "$key"); done
shortcut() { keys "${pad[@]}" -M ctrl -M shift -s 80 -k period -s 100 -m shift -m ctrl; }
expect "desktop overview reduce normal"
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
shortcut
expect "unsaved work"
keys -k Return
keys " editing"
expect "keep editing"
keys -M ctrl -k equal -m ctrl
expect "desktop overview reduce enlarged"
keys -M ctrl -k 0 -m ctrl
expect "desktop overview reduce normal"
shortcut
expect "unsaved work"
keys -k Tab -s 100 -k Return
expect "Hub: desktop-test"
keys -k Tab -s 100 -k Return
expect "Open Sample"
keys -k F5
expect "desktop overview reduce normal"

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
keys -k F5
expect "script failed to start"
keys -k Tab -s 100 -k Tab -s 100 -k Return
expect "Open Sample"
test "$revision" = "$(/orqella shell list | jq -er .revision)"
echo "Linux Desktop offline recovery, keyboard editing, zoom, reload and failed startup passed"

# Resolve the same mount on two peers in opposite orders across an actual
# Desktop restart. No external app, network or saved user profile is used.
/orqella shell init leases --id org.example.leases --name Leases >/dev/null
jq '.product.clients += ["desktop"]' leases/shell.json >updated.json
mv updated.json leases/shell.json
cat >leases/web/start.js <<'JS'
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
})();
JS
/orqella shell pack leases >/dev/null
activate leases/dist/orqella-shell-0.1.0.tar.gz org.example.leases
keys -k F5
expect "Verified peer order one two"
jq -e '.peer_app_origins.local | .["one|demo|demo.one.orqella.localhost"].ip == 2 and
  .["two|demo|demo.two.orqella.localhost"].ip == 3' "$profile" >/dev/null
test "$(stat -c %a "$profile")" = 600
kill "$client"
wait "$client" || true
/orqella-desktop >restarted.log 2>&1 &
client=$!
expect "Verified peer order two one"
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
if curl -fsS http://127.0.0.1:19479/healthz >/dev/null 2>&1; then exit 1; fi
keys -k Tab -s 150 -k Return
expect "Verified peer order two one"
jq -e '.mode == "local" and .auto_connect' "$profile" >/dev/null
echo "Desktop waited for deliberate selection after sign-out"
CHECK
then
  tail -12 "$tmp/session.log" >&2
  exit 1
fi
