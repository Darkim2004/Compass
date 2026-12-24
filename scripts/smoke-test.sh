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

kill -INT "$host"
code=0
wait "$host" || code=$?
host=
[ $code -eq 0 ] || fail "Ctrl+C ended the host with $code"

echo 'PASS: search, typos, filters, status, create, directory rename, delete, rebuild, restart, unreadable folder, stop'
