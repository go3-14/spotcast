#!/usr/bin/env bash
# A smoke test of an installed or unpacked Spotcast, run as a user with an empty home folder.
#
#   smoke.sh CLI ENGINE EXEC_MARKER
#
# CLI is the `spotcast` command line and ENGINE the `spotcastd` engine: paths, or names on PATH.
# EXEC_MARKER is text that the `ExecStart=` line of `service print` must contain, such as the
# AppImage file name with `engine`, or `/usr/bin/spotcastd`.
#
# It starts the engine, adds a folder of made-up files, finds one by name and one by a word
# inside a file, checks `status` and `service print`, then stops the engine with SIGTERM. Every
# wait has a deadline. Only the engine started here is stopped. Set SMOKE_WORK to keep the files.
set -euo pipefail

if [ "$#" -ne 3 ]; then
    echo "usage: smoke.sh CLI ENGINE EXEC_MARKER" >&2
    exit 2
fi
cli=$1
engine=$2
marker=$3
deadline=60

work=${SMOKE_WORK:-$(mktemp -d)}
mkdir -p "$work"
engine_pid=""

cleanup() {
    # Stops the engine and everything in its process group, if this script started it. An
    # AppImage run with --appimage-extract-and-run keeps the engine in a child process, so the
    # group is the only way to reach it.
    if [ -n "$engine_pid" ] && kill -0 -- "-$engine_pid" 2>/dev/null; then
        kill -KILL -- "-$engine_pid" 2>/dev/null || true
    fi
}
trap cleanup EXIT

# A new home folder, so nothing from the real user is read or written.
home="$work/home"
mkdir -p "$home" "$work/run"
export HOME="$home"
export SPOTCAST_DATA_DIR="$work/data"
export SPOTCAST_MODELS_DIR="$work/models"
export SPOTCAST_SOCKET="$work/run/engine.sock"
unset XDG_RUNTIME_DIR

say() { printf 'smoke: %s\n' "$*"; }

fail() {
    echo "smoke: FAILED: $*" >&2
    echo "--- engine log ---" >&2
    cat "$work/engine.log" >&2 || true
    exit 1
}

# Succeeds when the command's output contains the text. Usage: shows TEXT CLI_ARGS...
shows() {
    local text=$1
    shift
    local out
    out=$("$cli" "$@" 2>/dev/null) || true
    [[ "$out" == *"$text"* ]]
}

# Waits until a condition holds, up to the deadline, and fails if the engine has stopped.
wait_for() {
    local description=$1
    shift
    local start=$SECONDS
    until "$@"; do
        if ! kill -0 "$engine_pid" 2>/dev/null; then
            fail "the engine stopped while waiting for: $description"
        fi
        if [ $((SECONDS - start)) -ge "$deadline" ]; then
            fail "timed out after ${deadline}s waiting for: $description"
        fi
        sleep 0.2
    done
    say "$description"
}

# The made-up files. Their names and words are chosen to be unlikely anywhere else.
mkdir -p "$home/docs/plans"
printf 'The quokka met the committee on Monday.\n' > "$home/docs/minutes.txt"
printf 'Plain notes for the trip.\n' > "$home/docs/plans/annual-plan.txt"

# With job control the engine gets a process group of its own, named by its pid.
set -m
"$engine" > "$work/engine.log" 2>&1 &
engine_pid=$!
set +m
answers() { "$cli" status > /dev/null 2>&1; }
wait_for "the engine answers" answers

"$cli" folders add "$home/docs" > "$work/add.out" 2>&1 || fail "folders add failed"
grep -q "Added" "$work/add.out" || fail "folders add did not confirm: $(cat "$work/add.out")"
say "a folder is added"

wait_for "a search by name finds annual-plan.txt" shows "annual-plan.txt" search annual-plan
wait_for "a search by a word inside a file finds minutes.txt" shows "minutes.txt" search quokka
wait_for "status reports two files in one folder" shows "Up to date: 2 files in 1 folder" status

shows "~/docs" folders list || fail "folders list does not show the folder"

service_text=$("$cli" service print 2>&1) || fail "service print failed: $service_text"
case "$service_text" in
    *"ExecStart="*"$marker"*) say "service print names the program" ;;
    *) fail "service print does not name $marker: $service_text" ;;
esac

# SIGTERM is the stop that the service manager sends. It goes to the whole process group, so
# the engine gets it even when the foreground program is the AppImage runtime, which does not
# pass the signal on and ends with 143. The engine's own "stopped" line is the proof that it
# shut down. Zombie processes make a "group is empty" check unreliable, so it is not used.
stopped_line() { grep -q "stopped" "$work/engine.log" 2>/dev/null; }
kill -TERM -- "-$engine_pid" 2>/dev/null || fail "the engine group could not be signalled"
wait_for "the engine logs that it stopped" stopped_line
status=0
wait "$engine_pid" || status=$?
engine_pid=""
case "$status" in
    0 | 143) ;;
    *) fail "the engine exited with $status" ;;
esac
say "the engine stops cleanly"

set +e
"$cli" status > /dev/null 2> "$work/after.err"
code=$?
set -e
[ "$code" -eq 2 ] || fail "status after stop should exit 2, got $code"
grep -q "not running" "$work/after.err" || fail "the message after stop is not clear"
say "status after stop says the engine is not running"

say "all checks passed"
