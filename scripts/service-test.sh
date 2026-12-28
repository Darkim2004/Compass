#!/usr/bin/env bash
# Usage: sudo scripts/service-test.sh --disposable [folder with compass and compass-service], target/debug by default.
# Installs the service on this computer, checks it and removes it with its data: only for a disposable computer.
set -euo pipefail

here=$(realpath "$(dirname "$0")")
unit=/etc/systemd/system/compass.service
drop_ins=$unit.d
account=_compass accounts=$(realpath "$here/../packaging/linux/compass.sysusers")
member=compass-member stranger=compass-stranger
home=/home/$member
disk=compass-test-disk
loop=
work=$(mktemp -d)

die() {
  echo "$*" >&2
  rm -rf "$work"
  exit 2
}

[ "${1:-}" = --disposable ] || die 'it changes this computer: pass --disposable if that is what it is for'
[ "$(id -u)" -eq 0 ] || die 'it needs root'
[ -d /run/systemd/system ] || die 'it needs systemd'
build=$(realpath "${2:-$here/../target/debug}")
for left in "$unit" "$drop_ins" /etc/compass /var/lib/compass /usr/local/bin/compass{,-service} "$home" /etc/fscrypt.conf /.fscrypt; do
  [ ! -e "$left" ] || die "$left is there already"
done
! getent passwd "$account" >/dev/null || die "the account $account is there already"
! getent group compass >/dev/null || die 'the group compass is there already'
unset COMPASS_SOCKET XDG_RUNTIME_DIR
export COMPASS_NO_UPDATE_CHECK=1
cd /

finish() {
  local code=$?
  if [ $code -ne 0 ]; then
    systemctl status compass --no-pager || true
    journalctl -u compass --no-pager -n 20 || true
    tail -n 60 /var/lib/compass/logs/service.log || true
  fi >&2
  systemctl stop compass 2>/dev/null || true
  unmount_disk
  rm -rf "$unit" "$drop_ins" /etc/compass /var/lib/compass /usr/local/bin/compass{,-service} /etc/fscrypt.conf /.fscrypt "$work"
  systemctl daemon-reload
  for person in "$member" "$stranger"; do userdel -r "$person" 2>/dev/null || true; done
  userdel "$account" 2>/dev/null || true
  groupdel compass 2>/dev/null || true
}
trap finish EXIT

mark=0
took() {
  echo "$((SECONDS - mark)) s: $*"
  mark=$SECONDS
}

fail() {
  echo "FAILED: $*" >&2
  exit 1
}

as() {
  runuser -u "$1" -- /usr/local/bin/compass "${@:2}"
}

# expect ACCOUNT CODE OUTPUT ARGUMENTS...: waits until `compass --no-fuzzy ARGUMENTS` ends with both.
expect() {
  local code output deadline=$((SECONDS + 300))
  while true; do
    code=0
    output=$(as "$1" --no-fuzzy "${@:4}" 2>"$work/stderr.txt") || code=$?
    if [ "$code" = "$2" ] && [ "$output" = "$3" ]; then return; fi
    if [ $SECONDS -ge $deadline ]; then
      fail "compass ${*:4}: exit code $code instead of $2, output '$output' instead of '$3'. $(cat "$work/stderr.txt")"
    fi
    sleep 0.1
  done
}

refused() {
  local code=0
  "${@:2}" >"$work/stdout.txt" 2>"$work/stderr.txt" || code=$?
  [ $code -ne 0 ] || fail "${*:2}: it was not refused"
  grep -q "$1" "$work/stderr.txt" || fail "${*:2}: no '$1' in: $(cat "$work/stderr.txt")"
}

# systemd starts a service that failed again by itself, and gives up after five times.
start_over() {
  systemctl stop compass
  systemctl reset-failed compass 2>/dev/null || true
}

not_started() {
  refused . systemctl start compass
  [ "$(property ExecMainStatus)" = "$1" ] || fail "the service ended with $(property ExecMainStatus) instead of $1"
  start_over
}

property() {
  systemctl show compass --property "$1" --value
}

# The mark names the disk by the number that the kernel gives it.
followed_whole() {
  local number
  number=$(mountpoint -d "$1")
  grep -qs "^fanotify sdev:$(printf %x $((${number%:*} << 20 | ${number#*:}))) " "/proc/$(property MainPID)"/fdinfo/* || fail "$1 is not followed whole"
}

# A loop device is an image, not a disk of the computer, but one mapped onto it passes for one.
make_disk() {
  rm -f "$work/disk.img"
  truncate -s "$2M" "$work/disk.img"
  "mkfs.$1" -q "${@:3}" "$work/disk.img"
  loop=$(losetup --find --show "$work/disk.img")
  dmsetup create "$disk" --table "0 $(($2 * 2048)) linear $loop 0"
  dmsetup mknodes "$disk"
}

# mount_disk FOLDER KIND MEGABYTES
mount_disk() {
  make_disk "$2" "$3"
  mount "/dev/mapper/$disk" "$1"
}

unmount_disk() {
  [ -n "$loop" ] || return 0
  umount --all-targets "/dev/mapper/$disk" 2>/dev/null || true
  dmsetup remove "$disk" 2>/dev/null || true
  losetup --detach "$loop" 2>/dev/null || true
  loop=
}

install -m 755 "$build/compass" "$build/compass-service" /usr/local/bin/
install -m 644 "$here/../packaging/linux/compass.service" "$unit"
systemd-analyze verify "$unit"
systemctl daemon-reload
refused 'started by systemd' timeout 10 env NOTIFY_SOCKET=/nowhere /usr/local/bin/compass-service
useradd --system --no-user-group "$account"
not_started 216
systemd-sysusers "$accounts"
userdel "$account"
not_started 217
systemd-sysusers "$accounts"
useradd --create-home --groups compass "$member"
useradd --create-home "$stranger"
mkdir -p "$home"/{docs,point,closed,.cache} /etc/compass
touch "$home"/{docs,closed,.cache}/compass-report.pdf "$home/point/compass-covered.txt"
chown -R "$member:$member" "$home"
chown root:root "$home/closed"
chmod 700 "$home" "$home/closed"
# As a service that ran as root left it.
mkdir -p /var/lib/compass/logs
echo 'from before' >/var/lib/compass/logs/service.log

echo '{"roots": 1}' >/etc/compass/config.json
refused . systemctl start compass
grep -q 'FATAL host.configuration' /var/lib/compass/logs/service.log || fail 'the log does not name the configuration'
start_over
rm /etc/compass/config.json
# The tools preinstalled on a CI runner are much of its disk, which every walk of it would read.
skipped=()
for folder in /opt/hostedtoolcache /opt/ghc /usr/local/.ghcup /usr/local/lib/android /usr/share/dotnet /usr/share/swift; do
  [ ! -d "$folder" ] || skipped+=("\"$folder\"")
done
if [ ${#skipped[@]} -gt 0 ]; then
  (IFS=, && echo "{\"exclusions\": [${skipped[*]}]}") >/etc/compass/config.json
fi
# How many filters of system calls the unit alone gives.
mkdir "$drop_ins"
cat >"$drop_ins/filters.conf" <<'END'
[Service]
ExecStartPre=/bin/sh -c 'grep Seccomp_filters: /proc/self/status >/run/compass/filters'
END
systemctl daemon-reload
took 'installation and refused starts'
systemctl start compass

expect "$member" 0 "$home/closed/compass-report.pdf" compass-report.pdf --under "$home/closed"
took 'first start and index'
expect "$member" 0 "$home/docs/compass-report.pdf" compass-report.pdf --under "$home/docs"
expect "$member" 1 '' compass-report.pdf --under "$home/.cache"
expect "$stranger" 1 '' compass-report.pdf
found=$(as "$stranger" status)
[[ $found == *'"limited": true'* && $found != *"$home"* ]] || fail "an account outside the group is told too much: $found"
setfacl -m "u:$stranger:rx" "$home" "$home/docs"
expect "$stranger" 0 "$home/docs/compass-report.pdf" compass-report.pdf
setfacl -x "u:$stranger" "$home"
expect "$stranger" 1 '' compass-report.pdf
refused 'administrator privileges are required' as "$member" index rebuild
status=$(as "$member" status)
[[ $status == *'"path": "/"'* && $status != *'"path": "/home'* ]] || fail "the disk is not one volume: $status"
[ "$(stat -c '%U %a' /var/lib/compass)" = "$account 700" ] || fail 'others can read the index'
[ -z "$(find /var/lib/compass ! -user "$account")" ] || fail 'the service does not own its files'
grep -q 'from before' /var/lib/compass/logs/service.log || fail 'the log of before is gone'
refused 'administrator privileges are required' as "$account" index rebuild
[ "$(stat -c '%U:%G %a' /run/compass/compass.sock)" = "$account:compass 666" ] || fail 'the socket is not for every account'
process=/proc/$(property MainPID)/status
uid=$(id -u "$account")
grep -qx "Uid:.$uid.$uid.$uid.$uid" "$process" || fail 'the service has another account'
# CAP_SYS_ADMIN and CAP_DAC_READ_SEARCH.
[ "$(awk '/^Cap(Prm|Eff|Bnd|Amb):/ { print $2 }' "$process" | sort -u)" = 0000000000200004 ] || fail "the service has other rights: $(grep ^Cap "$process")"
filters=$(awk '{ print $2 }' /run/compass/filters)
of_threads=$({ cat "/proc/$(property MainPID)"/task/*/status 2>/dev/null || true; } | awk '/^Seccomp_filters:/ { print $2 }')
[ "$(wc -l <<<"$of_threads")" -ge 2 ] || fail 'the service has one thread'
[ "$(sort -u <<<"$of_threads")" = $((filters + 1)) ] || fail "not every thread has the service's own filter besides the $filters of the unit: $of_threads"

touch "$home/closed/compass-created.txt"
expect "$member" 0 "$home/closed/compass-created.txt" compass-created.txt
mv "$home/docs" "$home/compass-renamed"
expect "$member" 0 "$home/compass-renamed/compass-report.pdf" compass-report.pdf --under "$home/compass-renamed"
rm "$home/closed/compass-created.txt"
expect "$member" 1 '' compass-created.txt
took 'accounts, rights and changes'

expect "$member" 0 "$home/point/compass-covered.txt" compass-covered.txt
mount_disk "$home/point" ext4 32
touch "$home/point/compass-on-disk.txt"
expect "$member" 0 "$home/point/compass-on-disk.txt" compass-on-disk.txt
expect "$member" 1 '' compass-covered.txt
followed_whole "$home/point"
# Between two looks at the mounts nothing seems to have changed, but the disk is followed no more.
umount "$home/point" && mount "/dev/mapper/$disk" "$home/point"
touch "$home/point/compass-remounted.txt"
expect "$member" 0 "$home/point/compass-remounted.txt" compass-remounted.txt
umount "$home/point" || fail 'the service keeps the disk busy'
unmount_disk
expect "$member" 0 "$home/point/compass-covered.txt" compass-covered.txt
expect "$member" 1 '' compass-on-disk.txt
took 'a disk mounted, mounted again and unmounted'

mount_disk "$home/point" xfs 512
touch "$home/point/compass-second-disk.txt"
before=$(property MainPID)
kill -9 "$before"
for _ in {1..100}; do
  if [ "$(property ActiveState)" = active ] && [ "$(property MainPID)" != "$before" ]; then break; fi
  sleep 0.1
done
[ "$(property MainPID)" != "$before" ] || fail 'systemd did not start it again'
expect "$member" 0 "$home/compass-renamed/compass-report.pdf" compass-report.pdf --under "$home/compass-renamed"
expect "$member" 0 "$home/point/compass-second-disk.txt" compass-second-disk.txt
followed_whole "$home/point"
took 'crash and restart'
touch "$home/point/compass-on-xfs.txt"
expect "$member" 0 "$home/point/compass-on-xfs.txt" compass-on-xfs.txt
mv "$home/point/compass-on-xfs.txt" "$home/point/compass-moved.txt"
expect "$member" 0 "$home/point/compass-moved.txt" compass-moved.txt
expect "$member" 1 '' compass-on-xfs.txt
rm "$home/point/compass-moved.txt"
expect "$member" 1 '' compass-moved.txt
umount "$home/point" || fail 'the service keeps the disk busy'
unmount_disk
expect "$member" 0 "$home/point/compass-covered.txt" compass-covered.txt
# With inotify a folder that was covered at the start is only walked, every 15 minutes.
if ! grep -q ' / is followed folder by folder' /var/lib/compass/logs/service.log; then
  touch "$home/point/compass-uncovered.txt"
  expect "$member" 0 "$home/point/compass-uncovered.txt" compass-uncovered.txt
fi
took 'a second disk'
/usr/local/bin/compass index rebuild >/dev/null
took 'rebuild'

# A folder encrypted while the service runs, locked and unlocked as at a logout and a login.
make_disk ext4 64 -O encrypt
mount "/dev/mapper/$disk" "$home/point"
vault="$home/point/vault" key="$work/key"
head -c 32 /dev/urandom >"$key"
fscrypt setup --quiet </dev/null
[ -d "$home/point/.fscrypt" ] || fscrypt setup --quiet "$home/point" </dev/null
unlock() { fscrypt unlock "$vault" --quiet --key="$key"; }
only_the_vault() {
  expect "$member" 0 "$vault" vault --kind dir --under "$home/point"
  expect "$member" 1 '' --kind any --path "$vault/**"
}
mkdir "$vault"
only_the_vault
fscrypt encrypt "$vault" --quiet --source=raw_key --name=compass --key="$key"
touch "$vault/compass-diary.txt"
mkdir "$vault/papers"
touch "$vault/papers/compass-letter.txt"
expect "$member" 0 "$vault/compass-diary.txt" compass-diary.txt
expect "$member" 0 "$vault/papers/compass-letter.txt" compass-letter.txt
fscrypt lock "$vault"
only_the_vault
# Told under the encoded names, before the marker.
chmod 700 "$vault"/*
touch "$home/point/compass-marker.txt"
expect "$member" 0 "$home/point/compass-marker.txt" compass-marker.txt
only_the_vault
unlock
expect "$member" 0 "$vault/compass-diary.txt" compass-diary.txt
expect "$member" 0 "$vault/papers/compass-letter.txt" compass-letter.txt
touch "$vault/papers/compass-reply.txt"
expect "$member" 0 "$vault/papers/compass-reply.txt" compass-reply.txt
# Unlocked again before the round that asks for the key, while the last change is still being read.
for n in 1 2 3; do
  touch "$vault/papers/compass-quick-$n.txt"
  fscrypt lock "$vault"
  sleep 1
  unlock
  expect "$member" 0 "$vault/papers/compass-quick-$n.txt" "compass-quick-$n.txt"
done
# With a file open it is locked only in part, and lists some names as they are and some encoded.
exec 9<"$vault/papers/compass-letter.txt"
fscrypt lock "$vault" && fail 'a folder in use was locked completely'
only_the_vault
exec 9<&-
fscrypt lock "$vault" || fail 'the service keeps the folder from being locked'
umount "$home/point" && mount "/dev/mapper/$disk" "$home/point"
touch "$home/point/compass-remounted.txt"
expect "$member" 0 "$home/point/compass-remounted.txt" compass-remounted.txt
only_the_vault
unlock
expect "$member" 0 "$vault/papers/compass-letter.txt" compass-letter.txt
grep -q '1 encrypted folders are locked' /var/lib/compass/logs/service.log || fail 'the log does not tell of the locked folder'
umount "$home/point" || fail 'the service keeps the disk busy'
unmount_disk
expect "$member" 1 '' compass-letter.txt
took 'an encrypted folder'

# One btrfs volume with two subvolumes mounted, as distributions have it, and its top not.
make_disk btrfs 256
top="$work/top" system="$home/point" people="$home/point/people"
mkdir "$top"
mount "/dev/mapper/$disk" "$top"
btrfs -q subvolume create "$top/system"
btrfs -q subvolume create "$top/people"
mkdir "$top/system/people" "$top/people/projects"
touch "$top/system/compass-system.txt" "$top/people/projects/compass-project.txt"
btrfs -q subvolume create "$top/people/nested"
touch "$top/people/nested/compass-nested.txt"
# More than the kernel lists at once.
for n in {1..30}; do btrfs -q subvolume snapshot "$top/people/nested" "$top/people/before-$n"; done
umount "$top"
mount -o subvol=system "/dev/mapper/$disk" "$system"
mount -o subvol=people "/dev/mapper/$disk" "$people"

expect "$member" 0 "$system/compass-system.txt" compass-system.txt
expect "$member" 0 "$people/nested/compass-nested.txt" compass-nested.txt
expect "$member" 0 "$people/projects/compass-project.txt" compass-project.txt
grep -q "$people is followed folder by folder" /var/lib/compass/logs/service.log && fail 'btrfs is not followed whole'
touch "$system/compass-written.txt" "$people/nested/compass-inside.txt"
expect "$member" 0 "$system/compass-written.txt" compass-written.txt
expect "$member" 0 "$people/nested/compass-inside.txt" compass-inside.txt
umount "$people" && mount -o subvol=people "/dev/mapper/$disk" "$people"
umount "$people" && umount "$system"
mount -o subvol=system "/dev/mapper/$disk" "$system"
mount -o subvol=people "/dev/mapper/$disk" "$people"
touch "$people/nested/compass-again.txt"
expect "$member" 0 "$people/nested/compass-again.txt" compass-again.txt

mv "$people/projects" "$people/old"
btrfs -q subvolume create "$people/work"
mv "$people/old/compass-project.txt" "$people/work"
btrfs -q subvolume snapshot "$people/work" "$people/projects"
touch "$people/projects/compass-in-snapshot.txt" "$people/compass-marker.txt"
expect "$member" 0 "$people/compass-marker.txt" compass-marker.txt
expect "$member" 0 "$people/work/compass-project.txt" compass-project.txt
expect "$member" 1 '' compass-in-snapshot.txt

mkdir "$home/restored"
mount -o subvol=people/projects "/dev/mapper/$disk" "$home/restored"
expect "$member" 0 "$home/restored/compass-in-snapshot.txt" compass-in-snapshot.txt
umount "$home/restored"
expect "$member" 1 '' compass-in-snapshot.txt

# A deleted snapshot stays in the volume's list for as long as something in it is open.
exec 9<"$people/projects/compass-in-snapshot.txt"
btrfs -q subvolume delete "$people/projects"
touch "$people/compass-deleted.txt"
expect "$member" 0 "$people/compass-deleted.txt" compass-deleted.txt
exec 9<&-
umount "$people" && umount "$system" || fail 'the service keeps the volume busy'
grep -q "30 btrfs snapshots below $people are left out" /var/lib/compass/logs/service.log || fail 'the log does not tell of the snapshot'
unmount_disk
expect "$member" 1 '' compass-system.txt
took 'btrfs'

status=$(as "$member" status)
[[ $status != *store.write_failed* && -s /var/lib/compass/index.db ]] || fail 'the index is not saved'
began=$SECONDS
systemctl stop compass
[ $((SECONDS - began)) -lt 10 ] || fail "stopping took $((SECONDS - began)) s"
[ "$(property Result)" = success ] || fail "the service ended with $(property Result)"
grep -q 'stopped$' /var/lib/compass/logs/service.log || fail 'the service was killed, not stopped'
took 'stop'

echo 'PASS: missing group, missing account, invalid configuration, the account and its rights, its filter of system calls, who may search and rebuild, one volume, closed folders, changes, a disk mounted, mounted again and unmounted, crash and restart, a disk unmounted that was there at the start, an encrypted folder locked and unlocked, btrfs subvolumes and snapshots, stop'
