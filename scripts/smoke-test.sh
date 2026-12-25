#!/usr/bin/env bash
# Usage: scripts/smoke-test.sh [folder with compass and compass-service], target/debug by default.
set -euo pipefail

build=$(realpath "${1:-$(dirname "$0")/../target/debug}")
work=$(mktemp -d)
host=

export HOME=$work/home COMPASS_SOCKET=$work/compass.sock COMPASS_NO_UPDATE_CHECK=1
unset COMPASS_DATA_DIR COMPASS_ROOTS COMPASS_EXCLUSIONS XDG_CACHE_HOME XDG_CONFIG_HOME XDG_DATA_HOME
files=$HOME/files

finish() {
  local code=$?
  if [ -n "$host" ]; then
    kill -9 "$host" 2>/dev/null || true
    wait "$host" 2>/dev/null || true
  fi
  if [ $code -ne 0 ]; then
    echo "The host's output:"
    cat "$work/host.txt" || true
  fi >&2
  chmod -R u+rwx "$work"
  rm -rf "$work"
}
trap finish EXIT

fail() {
  echo "FAILED: $*" >&2
  exit 1
}

start_host() {
  "$build/compass-service" --foreground >>"$work/host.txt" 2>&1 &
  host=$!
}

# expect CODE OUTPUT ARGUMENTS...: waits until `compass ARGUMENTS` ends with both.
expect() {
  local code output deadline=$((SECONDS + 20))
  while true; do
    code=0
    output=$("$build/compass" "${@:3}" 2>"$work/stderr.txt") || code=$?
    if [ "$code" = "$1" ] && [ "$output" = "$2" ]; then return; fi
    if [ $SECONDS -ge $deadline ]; then
      fail "compass ${*:3}: exit code $code instead of $1, output '$output' instead of '$2'. $(cat "$work/stderr.txt")"
    fi
    sleep 0.05
  done
}

full_scans() {
  grep -c "full scan finished" "$work/host.txt" || true
}

mkdir -p "$files/docs/sub" "$files/private" "$HOME/.cache" "$HOME/.config/compass"
echo 'A sample report' >"$files/docs/report.pdf"
echo 'Notes' >"$files/notes.txt"
echo 'Left out by default' >"$HOME/.cache/report.pdf"
echo 'Left out by config.json' >"$files/private/report.pdf"
echo "{\"exclusions\": [\"$files/private\"]}" >"$HOME/.config/compass/config.json"

start_host
expect 0 "$files/docs/report.pdf" report
expect 0 "$files/docs/report.pdf" repotr
expect 0 "$files/docs/report.pdf" '*.pdf' --size '>1B' --under "$files/docs"
cd "$files/docs/sub"
expect 0 "$files/docs/report.pdf" report --under ..
cd "$work"
expect 1 '' nothing-has-this-name

[ -f "$HOME/.local/share/compass/index.db" ] || fail 'the index is not in the data folder'
status=$("$build/compass" status)
[[ $status == *'"complete": true'* && $status == *'"state": "ready"'* ]] || fail "status: $status"

echo 'Created' >"$files/created.txt"
expect 0 "$files/created.txt" created
mv "$files/docs" "$files/renamed"
expect 0 "$files/renamed/report.pdf" report
rm "$files/created.txt"
expect 1 '' created

before=$(full_scans)
"$build/compass" index rebuild >/dev/null
for _ in {1..400}; do
  if [ "$(full_scans)" -gt "$before" ]; then break; fi
  sleep 0.05
done
[ "$(full_scans)" -gt "$before" ] || fail 'the rebuild did not end'
expect 0 "$files/renamed/report.pdf" report

kill -9 "$host"
wait "$host" 2>/dev/null || true
expect 2 '' report
rm "$files/notes.txt"
echo 'Created while stopped' >"$files/offline.txt"
start_host
expect 0 "$files/offline.txt" offline
expect 1 '' notes
expect 0 "$files/renamed/report.pdf" report

if [ "$(id -u)" -ne 0 ]; then
  chmod 000 "$files/renamed"
  expect 3 '' report
  chmod 700 "$files/renamed"
  expect 0 "$files/renamed/report.pdf" report
fi

stop_host() {
  local code=0
  kill -INT "$host"
  wait "$host" || code=$?
  host=
  [ $code -eq 0 ] || fail "Ctrl+C ended the host with $code"
}

# Bytes that are not UTF-8: people see U+FFFD, programs get the name itself.
odd=$files/$'latin-\xE9'
odd_shown=$files/$'latin-\xEF\xBF\xBD'
odd_json=$files/$'latin-\xF4\x8F\x83\xA9'
mkdir "$odd"
echo 'Below a name in Latin-1' >"$odd/below.txt"
expect 0 "$odd_shown/below.txt" below
expect 0 "$odd_shown/below.txt" below --under "$odd"
expect 0 "$odd_shown/below.txt" below --under "$odd_json"
"$build/compass" below --print0 >"$work/exact.txt"
printf '%s\0' "$odd/below.txt" | cmp - "$work/exact.txt" || fail 'print0 does not give the name itself'
[[ $("$build/compass" below --json) == *"\"path\":\"$odd_json/below.txt\""* ]] || fail 'the JSON path'
stop_host

cd "$odd"
root=$'root-\xE9'
mkdir -p "$root"/$'skip-\xE9'
echo 'Below the root' >"$root/deeper.txt"
echo 'Left out by COMPASS_EXCLUSIONS' >"$root"/$'skip-\xE9'/skipped.txt
export COMPASS_ROOTS=$root COMPASS_EXCLUSIONS=$root/$'skip-\xE9' COMPASS_DATA_DIR=data
root_shown=$odd_shown/$'root-\xEF\xBF\xBD'
start_host
expect 0 "$root_shown/deeper.txt" deeper
expect 1 '' skipped
expect 1 '' below
echo 'Created' >"$root/later.txt"
expect 0 "$root_shown/later.txt" later
[ -f "$odd/data/index.db" ] || fail 'a relative data folder is not below the current one'
stop_host
cd "$work"

echo 'PASS: search, typos, filters, status, create, directory rename, delete, rebuild, restart, unreadable folder, names that are not Unicode, stop'
