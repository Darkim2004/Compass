#!/usr/bin/env bash
# package-launcher-test.sh [FOLDER]: in a throwaway container, as root: installs the package that build-packages.sh
# left in FOLDER (target/packages) with what it recommends, and runs launcher-test.sh on the launcher in it.
set -euo pipefail

here=$(realpath "$(dirname "$0")")
packages=$(realpath "${1:-$here/../target/packages}")

die() { echo "$*" >&2; exit 1; }
[ "$(id -u)" = 0 ] && [ ! -d /run/systemd/system ] || die 'run it as root in a container of its own'

if command -v apt-get >/dev/null; then
  export DEBIAN_FRONTEND=noninteractive
  install=(apt-get install -yq) package=$packages/compass_*.deb
  tools=(--no-install-recommends dbus gir1.2-gtk-3.0 openbox python3-gi x11-utils x11-xserver-utils xauth xclip xdotool xvfb)
  apt-get update -q >/dev/null
else
  install=(dnf install -yq) package=$packages/compass-*.rpm
  tools=(--setopt=install_weak_deps=False dbus-daemon dbus-tools openbox python3-gobject-base xclip xdotool xorg-x11-server-Xvfb xorg-x11-xauth xprop xrdb)
fi

# The tools could bring what the package forgot to recommend, so they come after.
"${install[@]}" $package >/dev/null
missing=$(ldd /usr/bin/compass-ui | grep 'not found') && die "the launcher lacks: $missing"
command -v gapplication >/dev/null || die 'gapplication is not installed'
"${install[@]}" "${tools[@]}" >/dev/null

useradd --create-home compass-tester
runuser -u compass-tester -- bash "$here/launcher-test.sh" /usr/bin
