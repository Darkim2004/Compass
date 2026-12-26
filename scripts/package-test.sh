#!/usr/bin/env bash
# package-test.sh --disposable [FOLDER]: installs, removes, upgrades and deletes the package that
# build-packages.sh left in FOLDER (target/packages) on this computer, as root. Not where Compass is installed.
set -euo pipefail

here=$(realpath "$(dirname "$0")")
admin=compass-admin stranger=compass-stranger
home=/home/$admin
file=$home/compass-package.txt
link=/etc/systemd/system/multi-user.target.wants/compass.service

die() { echo "$*" >&2; exit 2; }
fail() {
  echo "FAILED: $*" >&2
  journalctl -u compass -n 20 --no-pager -o cat >&2 || true
  exit 1
}

[ "${1:-}" = --disposable ] || die 'it changes this computer: run it on a throwaway one, with --disposable'
[ "$(id -u)" = 0 ] || die 'run it as root'
[ -d /run/systemd/system ] || die 'systemd does not run here'
packages=$(realpath "${2:-$here/../target/packages}")
for left in /etc/compass /var/lib/compass /usr/bin/compass /usr/local/bin/compass /etc/systemd/system/compass.service "$home"; do
  [ ! -e "$left" ] || die "$left is there already"
done
! getent passwd _compass >/dev/null || die 'the account _compass is there already'
! getent group compass >/dev/null || die 'the group compass is there already'

if command -v apt-get >/dev/null; then
  format=deb install=(apt-get install -y) remove=(apt-get remove -y)
elif command -v dnf >/dev/null; then
  format=rpm install=(dnf install -y) remove=(dnf remove -y)
else
  format=rpm install=(zypper --non-interactive install --allow-unsigned-rpm) remove=(zypper --non-interactive remove)
fi
older=$(realpath "$packages"/older/*."$format") newer=$(realpath "$packages"/*."$format")

finish() {
  "${remove[@]}" compass >/dev/null 2>&1 || true
  delete_all >/dev/null 2>&1 || true
  rm -f /etc/sudoers.d/compass-package-test
  for person in "$admin" "$stranger"; do userdel -r "$person" 2>/dev/null || true; done
}

# What is left after a removal: a purge, or what the guide says for an .rpm.
delete_all() {
  if [ "$format" = deb ]; then
    apt-get purge -y compass
  else
    rm -rf /var/lib/compass /etc/compass
    userdel _compass
    groupdel compass
  fi
}

as() {
  local person=$1
  shift
  runuser -u "$person" -- "$@"
}

run() { as "$admin" sudo "$@" 2>&1; }

installed_version() {
  if [ "$format" = deb ]; then
    dpkg-query -W -f '${Version}' compass 2>/dev/null
  else
    rpm -q --qf '%{VERSION}' compass 2>/dev/null
  fi
}

refused() {
  local output
  if output=$(run "${install[@]}" "$older"); then fail "installed although $1: $output"; fi
  [[ $output == *"$2"* ]] || fail "refused without saying why, although $1: $output"
  [ ! -e /usr/bin/compass ] || fail "something was installed although $1"
}

running() {
  [ "$(systemctl is-active compass)" = active ] || fail "the service does not run $1"
}

counted() { as "$1" compass status | sed -n 's/^  "indexed_entries": \([0-9]*\),$/\1/p'; }

trap finish EXIT
useradd --create-home "$admin"
useradd --create-home "$stranger"
echo "$admin ALL=(ALL) NOPASSWD: ALL" >/etc/sudoers.d/compass-package-test
chmod 440 /etc/sudoers.d/compass-package-test
as "$admin" touch "$file"
chmod 700 "$home"

groupadd compass
refused "another program's group is there" 'every indexed name'
useradd --system --gid compass _compass
mkdir /var/lib/compass
chown _compass:compass /var/lib/compass
refused "another program's account, group and folder are there" 'every indexed name'
rmdir /var/lib/compass
userdel _compass
groupdel compass
useradd --system --gid "$(id -g "$admin")" _compass
refused "another program's account is there" 'every indexed name'
userdel _compass
touch /etc/systemd/system/compass.service
refused 'a unit was put there by hand' 'keep the index'
rm /etc/systemd/system/compass.service

output=$(run "${install[@]}" "$older") || fail "the installation: $output"
[[ $output == *'usermod -aG compass NAME'* ]] || fail "nothing is said about the group: $output"
[ "$(installed_version)" = 0.0.1 ] || fail "the older package is not what is installed: $(installed_version)"
running 'once installed'
[ "$(systemctl is-enabled compass)" = enabled ] || fail 'it would not start with the computer'
[ -z "$(getent group compass | cut -d: -f4)" ] || fail "somebody was added to the group: $(getent group compass)"
echo '{"roots": ["/home"]}' >/etc/compass/config.json
systemctl restart compass
for _ in $(seq 120); do
  found=$(as "$admin" compass compass-package.txt 2>&1) && [ "$found" = "$file" ] && break
  sleep 0.5
done
[ "$found" = "$file" ] || fail "who installed it does not find a file: $found"
found=$(as "$stranger" compass compass-package.txt 2>&1) && fail "an account finds a file in a folder it cannot open: $found"
[ -z "$found" ] || fail "an account is not simply told that there is nothing: $found"
[ "$(counted "$stranger")" -lt "$(counted "$admin")" ] || fail 'what an account cannot open is counted for it'
usermod -aG compass "$stranger"
found=$(as "$stranger" compass compass-package.txt 2>&1) || fail "a member of the group does not find every name: $found"
[ "$found" = "$file" ] || fail "a member of the group finds something else: $found"

output=$(run "${remove[@]}" compass) || fail "the removal: $output"
! systemctl cat compass >/dev/null 2>&1 || fail 'the unit is still there'
! pgrep -f /usr/bin/compass-service >/dev/null || fail 'the service still runs'
[ -s /var/lib/compass/index.db ] && [ -s /etc/compass/config.json ] || fail 'the index or the configuration is gone with the package'

output=$(run "${install[@]}" "$older") || fail "the installation after a removal: $output"
running 'when installed again'
[ "$(systemctl is-enabled compass)" = enabled ] || fail 'installed again, it would not start with the computer'

systemctl -q disable compass
echo '{"roots": 1}' >/etc/compass/config.json
output=$(run "${install[@]}" "$newer") || fail "the upgrade of a service that cannot start: $output"
[[ $output == *'Compass did not start'* ]] || fail "nothing says that the service did not start: $output"
echo '{"roots": ["/home"]}' >/etc/compass/config.json
systemctl reset-failed compass 2>/dev/null || true
systemctl start compass
running 'after the upgrade'
version=$(compass --version)
[ "compass $(installed_version | tr '~' -)" = "$version" ] || fail "the package is $(installed_version) and the program $version"
[ "$(systemctl is-enabled compass || true)" = disabled ] || fail 'the upgrade enabled a service that was disabled'

output=$(run "${remove[@]}" compass) || fail "the last removal: $output"
output=$(delete_all 2>&1) || fail "deleting what is left: $output"
for left in /etc/compass /var/lib/compass /run/compass /usr/bin/compass /usr/bin/compass-service /usr/bin/compass-ui /usr/share/doc/compass \
  /usr/share/applications/dev.compass.launcher.desktop /usr/share/dbus-1/services/dev.compass.launcher.service \
  /usr/lib/systemd/system/compass.service /usr/lib/sysusers.d/compass.conf "$link"; do
  [ ! -e "$left" ] && [ ! -L "$left" ] || fail "$left is left"
done
! getent passwd _compass >/dev/null || fail 'the account is left'
! getent group compass >/dev/null || fail 'the group is left'

output=$(run "${install[@]}" "$older") || fail "the installation after everything was deleted: $output"
output=$(run "${remove[@]}" compass) || fail "the removal after that: $output"
userdel _compass
groupdel compass
groupadd compass
refused 'another program took the name after the removal' 'every indexed name'
groupdel compass

echo "PASS (.$format): names of another program, a unit put there by hand, installation, who may search, removal, installation again, upgrade with a wrong configuration, nothing left, a name taken after the removal"
