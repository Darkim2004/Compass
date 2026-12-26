#!/usr/bin/env bash
# Usage: scripts/launcher-test.sh [folder with compass-service and compass-ui], target/debug by default.
# compass-ui is built with the features launcher and custom-protocol, after the page. It runs in an
# X server and on a session bus of its own: needs xvfb, openbox, xdotool, xclip and dbus.
set -euo pipefail

if [ -z "${LAUNCHER_TEST_INSIDE:-}" ]; then
  export LAUNCHER_TEST_INSIDE=1
  exec xvfb-run --auto-servernum --server-args="-screen 0 1280x800x24" dbus-run-session -- bash "$0" "$@"
fi

build=$(realpath "${1:-$(dirname "$0")/../target/debug}")
work=$(mktemp -d)
started=()

export HOME=$work/home COMPASS_SOCKET=$work/compass.sock XDG_RUNTIME_DIR=$work/run
unset COMPASS_DATA_DIR COMPASS_ROOTS COMPASS_EXCLUSIONS XDG_CACHE_HOME XDG_CONFIG_HOME XDG_DATA_HOME
unset WAYLAND_DISPLAY XDG_CURRENT_DESKTOP
plan="$HOME/files/holiday plan.txt"
log=$HOME/.local/share/compass/logs/compass-ui.log

finish() {
  local code=$?
  for pid in "${started[@]}"; do
    kill -9 "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
  done
  if [ $code -ne 0 ]; then
    echo "The output of the programs and the launcher's log:"
    cat "$work"/*.txt "$log" || true
  fi >&2
  rm -rf "$work"
}
trap finish EXIT

fail() {
  echo "FAILED: $*" >&2
  exit 1
}

# eventually WHAT COMMAND...: waits until the command succeeds.
eventually() {
  local deadline=$((SECONDS + 30))
  until "${@:2}"; do
    if [ $SECONDS -ge $deadline ]; then fail "$1"; fi
    sleep 0.1
  done
}

is_shown() { xdotool search --onlyvisible --name '^Compass$' >/dev/null 2>&1; }
is_hidden() { ! is_shown; }
has_ended() { ! kill -0 "$launcher" 2>/dev/null; }
toggle() { gapplication action dev.compass.launcher toggle; }

show() {
  if is_hidden; then "$build/compass-ui"; fi
  eventually "the bar is not shown" is_shown
}

# Keys sent before the bar has the focus, or before its rows are there, do nothing: each step is
# repeated until it works.
escape_closes() {
  xdotool key Escape
  sleep 0.3
  is_hidden
}

copies_the_path() {
  show
  xdotool type "$1"
  sleep 0.5
  xdotool key ctrl+shift+c
  sleep 0.3
  [ "$(timeout 2 xclip -selection clipboard -o 2>/dev/null)" = "$2" ] && return
  xdotool key ctrl+a BackSpace
  return 1
}

opens() {
  show
  xdotool type "$1"
  sleep 0.5
  xdotool key Return
  sleep 0.3
  [ -e "$work/opened" ] && [ "$(cat "$work/opened")" = "$2" ] && return
  if is_shown; then xdotool key ctrl+a BackSpace; fi
  return 1
}

is_refused() {
  show
  xdotool type "$1"
  sleep 0.5
  xdotool key Return
  sleep 0.3
  grep -qs "$1.*does not run programs" "$log" && return
  xdotool key ctrl+a BackSpace
  return 1
}

pressing_the_hotkey_shows() {
  xdotool key super+alt+space
  sleep 0.3
  is_shown
}

pressing_the_hotkey_closes() {
  xdotool key super+alt+space
  sleep 0.3
  is_hidden
}

mkdir -p "$HOME/files" "$HOME/.config/compass" "$HOME/.local/share/applications" "$work/run"
chmod 700 "$work/run"
echo 'By the sea' >"$plan"
printf 'MZ' >"$HOME/files/quagga.exe"
cat >"$work/viewer" <<EOF
#!/bin/sh
printf %s "\$1" >"$work/opened"
EOF
chmod +x "$work/viewer"
cat >"$HOME/.local/share/applications/test-viewer.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Quokka Viewer
Exec=$work/viewer %f
MimeType=text/plain;
EOF
program_type=$(gio info -a standard::content-type "$HOME/files/quagga.exe" | sed -n 's/.*standard::content-type: //p')
case $program_type in
application/vnd.microsoft.portable-executable | application/x-ms*) ;;
*) fail "a Windows program is of type $program_type here" ;;
esac
cat >"$work/runner" <<EOF
#!/bin/sh
echo "\$1" >"$work/ran"
EOF
chmod +x "$work/runner"
cat >"$HOME/.local/share/applications/test-runner.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Runner
Exec=$work/runner %f
MimeType=$program_type;
EOF
cat >"$HOME/.config/mimeapps.list" <<EOF
[Default Applications]
text/plain=test-viewer.desktop
$program_type=test-runner.desktop
EOF

# Nothing is downloaded.
settings=$HOME/.config/compass/ui-settings.json
echo '{"currency": false, "updates": false}' >"$settings"

openbox >"$work/openbox.txt" 2>&1 &
started+=($!)
"$build/compass-service" --foreground >"$work/service.txt" 2>&1 &
started+=($!)
"$build/compass-ui" --hidden >"$work/launcher.txt" 2>&1 &
launcher=$!
started+=("$launcher")

echo "Start hidden"
eventually "the page is not ready" grep -qs "the page is ready" "$log"
is_hidden || fail "--hidden shows the bar"

echo "Show with a second start, search, copy the path"
eventually "Copy path does not copy $plan" copies_the_path "holiday" "$plan"
eventually "the bar is not closed by Copy path" is_hidden

echo "Open a file and an app"
eventually "$plan is not opened" opens "holiday" "$plan"
eventually "the bar is not closed by Open" is_hidden
rm "$work/opened"
eventually "the app is not started" opens "quokka" ""
eventually "the bar is not closed by starting an app" is_hidden

echo "Refuse to run a program"
eventually "quagga.exe is not refused" is_refused "quagga"
is_shown || fail "the bar is closed by a refusal"
[ ! -e "$work/ran" ] || fail "quagga.exe was run"
eventually "Escape does not close the bar" escape_closes

echo "Toggle, and close with Escape"
toggle
eventually "the toggle does not show the bar" is_shown
toggle
eventually "the toggle does not close the bar" is_hidden
show
eventually "Escape does not close the bar" escape_closes

echo "Take the hotkey, as an X11 session lets a program do"
grep -q '"hotkey": "Super+Alt+Space"' "$settings" || fail "the first start did not save the hotkey"
eventually "the hotkey does not show the bar" pressing_the_hotkey_shows
eventually "the hotkey does not close the bar" pressing_the_hotkey_closes

echo "Quit"
"$build/compass-ui" --quit
eventually "the launcher still runs" has_ended
wait "$launcher" || fail "the launcher ended with exit code $?"

echo "The launcher works."
