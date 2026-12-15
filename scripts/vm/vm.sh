#!/usr/bin/env bash
set -euo pipefail

host=${COMPASS_VM:-compass-vm}
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ssh_options=(-o BatchMode=yes -o ConnectTimeout=10)
powershell='powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File'
work='C:\cw\vm'
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

usage() {
    cat >&2 <<'EOF'
usage: vm.sh run [--pwsh] <script> [args...]
       vm.sh job <name> [--elevated | --system] [--pwsh] <script> [args...]
       vm.sh wait <name> [seconds]
       vm.sh log <name>
       vm.sh stop <name>
       vm.sh put <local>... <existing vm folder>
       vm.sh get <vm path> <local>
       vm.sh status

<script> is a local .ps1 file, - for a script read from stdin, or else the
path of a .ps1 file on the VM (C:\...). The VM is the ssh host $COMPASS_VM
(default compass-vm).
EOF
    exit 2
}

die() {
    echo "vm.sh: $*" >&2
    exit 2
}

remote() {
    ssh "${ssh_options[@]}" -n -T "$host" "$@"
}

copy() {
    scp -q -r "${ssh_options[@]}" "$@"
}

with_bom() {
    if [[ $(head -c3 "$1" | od -An -tx1 | tr -d ' \n') != efbbbf ]]; then
        printf '\xef\xbb\xbf' >"$2"
    else
        : >"$2"
    fi
    cat "$1" >>"$2"
}

stage() {
    local folder=$1 shell=$2 script=$3 target
    shift 3
    cp "$here/remote.ps1" "$folder/"
    if [[ $script == - ]]; then
        cat >"$tmp/stdin.ps1"
        with_bom "$tmp/stdin.ps1" "$folder/stdin.ps1"
        target=stdin.ps1
    elif [[ -f $script ]]; then
        [[ $script == *.ps1 ]] || die "not a .ps1 file: $script"
        target=$(basename "$script")
        [[ ${target,,} != remote.ps1 ]] || die "a local script cannot be named remote.ps1"
        with_bom "$script" "$folder/$target"
    elif [[ $script =~ ^[A-Za-z]:[\\/] ]]; then
        [[ $script == *.ps1 ]] || die "not a .ps1 file: $script"
        target=$script
    else
        die "no local file $script, and not a path on the VM (C:\\...)"
    fi
    printf '%s\n%s\n' "$shell" "$target" >"$folder/target"
    : >"$folder/args"
    if (($#)); then
        printf '%s\0' "$@" >"$folder/args"
    fi
}

job_name() {
    [[ ${1:-} =~ ^[A-Za-z0-9_-]{1,40}$ ]] || die "a job name is 1 to 40 letters, digits, - or _"
}

run_folder() {
    local id
    id=$(date +%Y%m%d-%H%M%S)-$$-$RANDOM
    mkdir "$tmp/$id"
    echo "$id"
}

upload_run() {
    copy "$tmp/$1" "$host:C:/cw/vm/run/" 2>/dev/null || {
        remote "if not exist $work\\run mkdir $work\\run"
        copy "$tmp/$1" "$host:C:/cw/vm/run/"
    }
}

run() {
    local shell=powershell id
    if [[ ${1:-} == --pwsh ]]; then
        shell=pwsh
        shift
    fi
    (($#)) || usage
    id=$(run_folder)
    stage "$tmp/$id" "$shell" "$@"
    upload_run "$id"
    remote "$powershell $work\\run\\$id\\remote.ps1 run"
}

job() {
    local name=${1:-} mode=desktop shell=powershell
    job_name "$name"
    shift
    while [[ ${1:-} == --* ]]; do
        case $1 in
        --elevated | --system)
            [[ $mode == desktop ]] || die "choose one of --elevated and --system"
            mode=${1#--}
            ;;
        --pwsh) shell=pwsh ;;
        *) usage ;;
        esac
        shift
    done
    (($#)) || usage
    mkdir "$tmp/job-$name"
    stage "$tmp/job-$name" "$shell" "$@"
    remote "mkdir $work\\jobs\\job-$name" || die "job $name already exists on the VM: pick a new name"
    copy "$tmp/job-$name"/* "$host:C:/cw/vm/jobs/job-$name/"
    remote "$powershell $work\\jobs\\job-$name\\remote.ps1 start $mode"
}

in_job() {
    job_name "$1"
    remote "$powershell $work\\jobs\\job-$1\\remote.ps1 $2 ${3:-}"
}

command=${1:-}
if (($#)); then
    shift
fi
case $command in
run) run "$@" ;;
job) job "$@" ;;
wait)
    [[ ${2:-540} =~ ^[0-9]+$ ]] || usage
    in_job "${1:-}" wait "${2:-540}"
    ;;
stop) in_job "${1:-}" stop ;;
log)
    job_name "${1:-}"
    remote "type $work\\jobs\\job-$1\\out.log"
    ;;
put)
    (($# >= 2)) || usage
    destination=${*: -1}
    destination=${destination//\\//}
    copy "${@:1:$#-1}" "$host:${destination%/}/"
    ;;
get)
    (($# == 2)) || usage
    copy "$host:${1//\\//}" "$2"
    ;;
status)
    id=$(run_folder)
    cp "$here/remote.ps1" "$tmp/$id/"
    upload_run "$id"
    remote "$powershell $work\\run\\$id\\remote.ps1 status"
    ;;
*) usage ;;
esac
