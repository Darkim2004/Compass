#!/usr/bin/env bash
# Usage: scripts/launcher-test.sh [folder with compass-service and compass-ui], target/debug by default.
# compass-ui is built with the features launcher and custom-protocol, after the page. It runs in an
# X server and on a session bus of its own: needs xvfb, openbox, xdotool, xclip, xrdb, xprop, dbus,
# python3-gi and the typelib of GTK 3 (gir1.2-gtk-3.0 on Debian and Ubuntu).
set -euo pipefail

if [ -z "${LAUNCHER_TEST_INSIDE:-}" ]; then
  export LAUNCHER_TEST_INSIDE=1
  exec xvfb-run --auto-servernum --server-args="-screen 0 1280x800x24" dbus-run-session -- bash "$0" "$@"
fi

here=$(realpath "$(dirname "$0")")
build=$(realpath "${1:-$here/../target/debug}")
work=$(mktemp -d)
started=()

export HOME=$work/home COMPASS_SOCKET=$work/compass.sock XDG_RUNTIME_DIR=$work/run
unset COMPASS_DATA_DIR COMPASS_ROOTS COMPASS_EXCLUSIONS XDG_CACHE_HOME XDG_CONFIG_HOME XDG_DATA_HOME
unset WAYLAND_DISPLAY XDG_CURRENT_DESKTOP KDE_SESSION_VERSION GDK_CORE_DEVICE_EVENTS GDK_SCALE GDK_DPI_SCALE
plan="$HOME/files/holiday plan.txt"
log=$HOME/.local/share/compass/logs/compass-ui.log

finish() {
  local code=$?
  if [ $code -ne 0 ]; then
    xdotool search --onlyvisible --name '^Compass$' getwindowgeometry --shell %@ >&2 || true
  fi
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
is_gone() { gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus --method org.freedesktop.DBus.NameHasOwner dev.compass.launcher | grep -q false; }
has_ended() { ! kill -0 "$launcher" 2>/dev/null; }
toggle() { gapplication action dev.compass.launcher toggle; }

# As a menu does. `gio launch` can leave the bus before the launcher is there, and its call is lost.
menu() {
  python3 - <<'PYTHON'
from gi.repository import Gio, GLib

def started(entry, result):
    loop.quit()
    entry.launch_uris_finish(result)

loop = GLib.MainLoop()
entry = Gio.DesktopAppInfo.new_from_filename("/usr/share/applications/dev.compass.launcher.desktop")
entry.launch_uris_async([], None, None, started)
loop.run()
PYTHON
}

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

# Where in the window clicks are taken, and how large that is: all of it, or its input shape where it
# is larger than the page.
shown_part() {
  python3 - "$1" <<'PYTHON'
import ctypes
import sys

class Rectangle(ctypes.Structure):
    _fields_ = [("x", ctypes.c_short), ("y", ctypes.c_short), ("width", ctypes.c_ushort), ("height", ctypes.c_ushort)]

x11 = ctypes.CDLL("libX11.so.6")
shape = ctypes.CDLL("libXext.so.6")
x11.XOpenDisplay.restype = ctypes.c_void_p
shape.XShapeGetRectangles.restype = ctypes.POINTER(Rectangle)
shape.XShapeGetRectangles.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_void_p, ctypes.c_void_p]
display = x11.XOpenDisplay(None)
count, order = ctypes.c_int(), ctypes.c_int()
INPUT = 2
rectangles = shape.XShapeGetRectangles(display, int(sys.argv[1]), INPUT, ctypes.byref(count), ctypes.byref(order))
parts = rectangles[: count.value]
left, top = min((part.x for part in parts), default=0), min((part.y for part in parts), default=0)
right = max((part.x + part.width for part in parts), default=0)
bottom = max((part.y + part.height for part in parts), default=0)
print(left, top, right - left, bottom - top)
PYTHON
}

# is_placed X Y WIDTH HEIGHT: where the bar is on the screen, in pixels.
is_placed() {
  local WINDOW X Y WIDTH HEIGHT SCREEN left top width height
  eval "$(xdotool search --onlyvisible --name '^Compass$' getwindowgeometry --shell %1 2>/dev/null)"
  [ -n "${WINDOW:-}" ] || return
  read -r left top width height <<<"$(shown_part "$WINDOW")"
  [ "$((X + left)) $((Y + top)) $width $height" = "$*" ]
}

# window_size WIDTH HEIGHT: how large the window itself is.
window_size() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdotool search --onlyvisible --name '^Compass$' getwindowgeometry --shell %1 2>/dev/null)"
  [ "${WIDTH:-} ${HEIGHT:-}" = "$*" ]
}

# window_under X Y: the window that a click there goes to, or to its frame.
window_under() {
  local X Y SCREEN WINDOW
  xdotool mousemove "$1" "$2"
  eval "$(xdotool getmouselocation --shell)"
  echo "$WINDOW"
}

# screen keep|compare X Y WIDTH HEIGHT: keeps a part of the screen, or compares it with what was kept.
# Exit code 3 says that they differ. Some versions of WebKitGTK draw the same thing again with
# differences of up to 3 of 255; a hover style is one of 18 or more.
screen() {
  GDK_BACKEND=x11 KEPT=$work/screen python3 - "$@" <<'PYTHON'
import os
import pathlib
import sys

import gi

gi.require_version("Gdk", "3.0")
from gi.repository import Gdk

kept = pathlib.Path(os.environ["KEPT"])
now = Gdk.pixbuf_get_from_window(Gdk.get_default_root_window(), *map(int, sys.argv[2:])).get_pixels()
if sys.argv[1] == "keep":
    kept.write_bytes(now)
elif any(abs(one - other) > 8 for one, other in zip(now, kept.read_bytes(), strict=True)):
    sys.exit(3)
PYTHON
}

looks_the_same() { screen compare "$@"; }
looks_different() {
  local code=0
  screen compare "$@" || code=$?
  [ $code -eq 3 ]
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
python3 "$here/launcher-test-portal.py" >"$work/portal.txt" 2>&1 &
portal=$!
started+=("$portal")
eventually "the test's portal does not start" grep -qs ready "$work/portal.txt"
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
xdotool key super+alt+space
eventually "the hotkey does not show the bar" is_shown
sleep 0.5
xdotool key super+alt+space
eventually "the hotkey does not close the bar" is_hidden
sleep 0.5
is_hidden || fail "the hotkey shows the bar again after closing it"

echo "Put an icon in the tray, which starts after Compass and may be replaced or restarted"
! grep "tray:" "$log" || fail "a desktop without a tray is reported"
mkfifo "$work/tray.in"
# The desktop's tray, with the arguments of launcher-test-tray.py.
start_tray() {
  python3 "$here/launcher-test-tray.py" "$@" <"$work/tray.in" >"$work/tray.txt" 2>&1 &
  tray=$!
  started+=("$tray")
  exec 8>"$work/tray.in"
}
in_tray() { echo "$*" >&8; }
tray_shows() {
  in_tray menu
  sleep 0.3
  [ "$(grep '^menu:' "$work/tray.txt" | tail -1)" = "menu: $*" ]
}
start_tray handover
eventually "the icon is not in the tray that took over" grep -qs "registered with 2" "$work/tray.txt"
grep -q "handed over by 1" "$work/tray.txt" || fail "the first tray did not hand over"
keys="(Super+Alt+Space)"
eventually "the menu is not that of Compass" tray_shows \
  "Compass $keys | Show $keys | Open settings file | Clear history | Check for updates | - | Quit"
in_tray click
eventually "a click does not show the bar" is_shown
eventually "Escape does not close the bar" escape_closes
in_tray choose Show
eventually "Show does not show the bar" is_shown
eventually "Escape does not close the bar" escape_closes
rm -f "$work/opened"
in_tray choose Open settings file
eventually "the settings file is not opened" grep -qs "$settings" "$work/opened"
sed -i 's/"history": true/"history": false/' "$settings"
eventually "Clear history stays enabled without a history" tray_shows \
  "Compass $keys | Show $keys | Open settings file | [Clear history] | Check for updates | - | Quit"
kill "$tray"
wait "$tray" || true
start_tray
eventually "the icon does not come back with the tray" grep -qs "registered with 1" "$work/tray.txt"

echo "Quit, from the tray"
in_tray choose Quit
eventually "the launcher still runs" has_ended
wait "$launcher" || fail "the launcher ended with exit code $?"

echo "Ask the desktop for the hotkey, as in a Wayland session that is not GNOME's"
! grep -q Shortcuts "$work/portal.txt" || fail "an X11 session asked the desktop for the hotkey"
cp "$settings" "$work/settings.json"
WAYLAND_DISPLAY=none "$build/compass-ui" --hidden >"$work/launcher-wayland.txt" 2>&1 &
launcher=$!
started+=("$launcher")
eventually "the desktop gives no hotkey" grep -qs "hotkey Meta+Alt+Space, given by the desktop" "$log"
keys="(Meta+Alt+Space)"
eventually "the tray does not name the desktop's hotkey" tray_shows \
  "Compass $keys | Show $keys | Open settings file | [Clear history] | Check for updates | - | Quit"
grep -q "BindShortcuts.*LOGO+ALT+space" "$work/portal.txt" || fail "no keys are proposed to the desktop"
! grep -q "cannot be registered" "$log" || fail "the launcher tries to take a hotkey itself"
kill -USR1 "$portal"
eventually "the desktop's hotkey does not show the bar" is_shown
sleep 0.5
kill -USR1 "$portal"
eventually "the desktop's hotkey does not close the bar" is_hidden
cmp "$settings" "$work/settings.json" || fail "the settings file is changed by a hotkey that is the desktop's"
"$build/compass-ui" --quit
eventually "the launcher still runs" has_ended
wait "$launcher" || fail "the launcher ended with exit code $?"

echo "Fit the page on Plasma at 160 %, in a work area narrower than the screen"
echo 'Xft.dpi: 153.6' | xrdb -nocpp -merge
mkdir -p "$HOME/.config/openbox"
# take_right PIXELS: how much of the screen's right side is not in the work area.
take_right() {
  cat >"$HOME/.config/openbox/rc.xml" <<EOF
<openbox_config xmlns="http://openbox.org/3.4/rc">
  <margins><top>0</top><bottom>100</bottom><left>0</left><right>$1</right></margins>
</openbox_config>
EOF
  openbox --reconfigure
}
take_right 280
echo '{"currency": false, "updates": false, "seasonal": false, "theme": "light"}' >"$settings"
xdotool mousemove 5 5
WAYLAND_DISPLAY=none XDG_CURRENT_DESKTOP=KDE GDK_CORE_DEVICE_EVENTS=1 "$build/compass-ui" >"$work/launcher-plasma.txt" 2>&1 &
launcher=$!
started+=("$launcher")
eventually "the bar is not 1088x90 in the middle of the screen" is_placed 96 60 1088 90
types_a_search() {
  xdotool type "holiday"
  sleep 0.5
  is_placed 96 60 1088 628 && return
  xdotool key ctrl+a BackSpace
  return 1
}
eventually "the results are not 1088x628, above the bottom margin" types_a_search
# The right end of Copy path, which has no tooltip to be taken for a hover style.
button=(1130 636 40 40)
sleep 0.5
screen keep "${button[@]}"
xdotool mousemove 1140 656
eventually "Copy path does not change under the pointer" looks_different "${button[@]}"
xdotool mousemove 5 5
eventually "Copy path stays as it was under the pointer" looks_the_same "${button[@]}"
xdotool key ctrl+a BackSpace
eventually "the bar does not shrink to 1088x90 again" is_placed 96 60 1088 90

echo "Let a blur through where the desktop has one, and only while it does"
blur=_KDE_NET_WM_BLUR_BEHIND_REGION
# blurs LEFT TOP WIDTH HEIGHT: the first rectangle of those that the bar asks to be blurred.
blurs() {
  local window
  window=$(xdotool search --onlyvisible --name '^Compass$' | head -1)
  xprop -id "$window" "$blur" | grep -q "= $1, $2, $3, $4, "
}
# Stands for KWin: this tells that windows are composited, and the property that the effect is on.
composite() {
  GDK_BACKEND=x11 python3 - >"$work/compositor.txt" 2>&1 <<'PYTHON' &
import gi

gi.require_version("Gdk", "3.0")
gi.require_version("Gtk", "3.0")
from gi.repository import Gdk, Gtk

owner = Gtk.Invisible()
owner.realize()
Gdk.selection_owner_set(owner.get_window(), Gdk.Atom.intern("_NET_WM_CM_S0", False), Gdk.CURRENT_TIME, False)
print("ready", flush=True)
Gtk.main()
PYTHON
  compositor=$!
  started+=("$compositor")
  eventually "the test's compositor does not start" grep -qs ready "$work/compositor.txt"
}
announce() { xprop -root -f "$blur" 32c -set "$blur" 0; }
# A part of the bar with nothing on it.
surface=(800 80 100 40)
sleep 0.5
screen keep "${surface[@]}"
eventually "the bar does not ask for a blur inside its corners" blurs 12 0 1064 90
announce
sleep 0.5
looks_the_same "${surface[@]}" || fail "the bar is translucent without a compositor"
# Openbox moves a window that grows out of the work area.
take_right 0
composite
eventually "the bar stays opaque over a blur" looks_different "${surface[@]}"
# 51 pixels for the shadow on each side, and the 12 that are left below the tallest bar.
eventually "the window does not stay at its tallest over a compositor" window_size 1190 691
eventually "the bar is not 1088x90 in a larger window" is_placed 96 60 1088 90
eventually "the blur is not where the bar is" blurs 63 51 1064 90
desktop=$(window_under 5 5)
[ "$(window_under 600 100)" != "$desktop" ] || fail "the bar takes no clicks"
[ "$(window_under 600 400)" = "$desktop" ] || fail "a click below the bar does not go through"
[ "$(window_under 600 155)" = "$desktop" ] || fail "the shadow below the bar takes a click"
[ "$(window_under 91 100)" = "$desktop" ] || fail "the shadow beside the bar takes a click"
xdotool mousemove 5 5
eventually "the results are not 1088x628 over a blur" types_a_search
eventually "the blur does not grow with the results" blurs 63 51 1064 628
xdotool key ctrl+a BackSpace
eventually "the blur does not shrink with the bar" blurs 63 51 1064 90
eventually "the bar does not shrink to 1088x90 over a compositor" is_placed 96 60 1088 90
window_size 1190 691 || fail "the window shrinks with the bar"
looks_different "${surface[@]}" || fail "the bar is opaque after a search"
xprop -root -remove "$blur"
eventually "the bar is translucent without a blur" looks_the_same "${surface[@]}"
announce
eventually "the bar stays opaque when the blur is back" looks_different "${surface[@]}"
kill "$compositor"
eventually "the bar is translucent after the compositor ended" looks_the_same "${surface[@]}"
eventually "the window stays larger than the bar without a compositor" window_size 1088 90
is_placed 96 60 1088 90 || fail "the bar is cut without a compositor"
is_shown || fail "the bar was closed meanwhile"
"$build/compass-ui" --quit
eventually "the launcher still runs" has_ended
wait "$launcher" || fail "the launcher ended with exit code $?"

if [ "$build" = /usr/bin ]; then
  echo "Start through D-Bus, as the applications menu and GNOME's shortcut do"
  dbus-update-activation-environment HOME COMPASS_SOCKET XDG_RUNTIME_DIR
  for start in menu toggle; do
    $start || fail "'$start' fails"
    eventually "'$start' does not start the launcher" is_shown
    "$build/compass-ui" --quit
    eventually "the launcher that '$start' started still runs" is_gone
  done
fi

echo "The launcher works."
