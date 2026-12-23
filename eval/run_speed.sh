#!/bin/sh
# Speed and memory of the real spotcastd, measured through its socket on made-up data.
# Run by hand before a release, on mains power with nothing else building. Not in CI:
# CI machines are too uneven for timings. It builds the release binaries once, then runs
# every measurement one after another, and ends with an error if a row is over its limit
# in eval/speed_limits.json.
#
#   eval/run_speed.sh                  # the measurements, with the limits check
#   eval/run_speed.sh --update-limits  # also write the limits from this run (provisional)
#   eval/run_speed.sh --wait-unload    # also wait 11 minutes for the models to unload
#   PHOTOS_DIR=/path/to/jpegs eval/run_speed.sh   # also index real pictures (200 of them)
#
# The data folder must be on disk, not in /tmp (which is in memory). It is made with
# mktemp under /var/tmp, which is short, because the socket path must be short. Set
# SPOTCAST_SPEED_DIR to choose another folder on disk. KEEP=1 keeps the data afterwards.
set -eu
cd "$(dirname "$0")/.."
ROOT=$PWD

export CARGO_BUILD_JOBS=3

# Refuse on battery, and warn when the machine is busy: the numbers would not be fair.
POWER=$(python3 -c 'import sys; sys.path.insert(0, "eval"); import speed_bench; print(speed_bench.power_state())')
if [ "$POWER" = "battery" ]; then
    echo "run_speed: the computer is on battery. Plug it in, then run this again." >&2
    exit 1
fi
LOAD=$(awk '{print $1}' /proc/loadavg)
if awk -v l="$LOAD" 'BEGIN { exit !(l > 1) }'; then
    echo "run_speed: warning: the load is $LOAD (above 1). Close other programs before timing." >&2
fi

MODELS=${SPOTCAST_MODELS_DIR:-$HOME/.local/share/spotcast/models}
if [ ! -d "$MODELS" ]; then
    echo "run_speed: no models folder at $MODELS. Set SPOTCAST_MODELS_DIR. Photo and meaning rows need the models." >&2
fi

if [ -n "${SPOTCAST_SPEED_DIR:-}" ]; then
    WORK=$SPOTCAST_SPEED_DIR
    mkdir -p "$WORK"
else
    WORK=$(mktemp -d /var/tmp/spotcast-speed.XXXXXX)
fi
FS=$(df -P -T "$WORK" | awk 'NR == 2 {print $2}')
if [ "$FS" = "tmpfs" ]; then
    echo "run_speed: $WORK is in memory (tmpfs). Set SPOTCAST_SPEED_DIR to a folder on disk." >&2
    exit 1
fi
FREE_GB=$(df -P -BG "$WORK" | awk 'NR == 2 {gsub("G", "", $4); print $4}')
if [ "$FREE_GB" -lt 5 ]; then
    echo "run_speed: only ${FREE_GB} GB free in $WORK. The corpus needs about 5 GB." >&2
    exit 1
fi
if [ "${KEEP:-0}" != "1" ] && [ -z "${SPOTCAST_SPEED_DIR:-}" ]; then
    trap 'rm -rf "$WORK"' EXIT
fi

echo "run_speed: building the release binaries ..."
cargo build --release --locked -p spotcast-engine -p spotcast-cli
echo "run_speed: measuring in $WORK (power: $POWER, load: $LOAD)"

OUT_DIR=$ROOT/eval/data/speed
mkdir -p "$OUT_DIR"
EXTRA=""
for arg in "$@"; do
    case "$arg" in
        --update-limits | --wait-unload) EXTRA="$EXTRA $arg" ;;
        *) echo "run_speed: unknown option $arg" >&2; exit 2 ;;
    esac
done
STARTED=$(date +%s)
set +e
# shellcheck disable=SC2086 # EXTRA is a list of options, split on purpose
python3 eval/speed_bench.py \
    --work "$WORK" \
    --bin-dir "$ROOT/target/release" \
    --models "$MODELS" \
    --photos-real "${PHOTOS_DIR:-}" \
    --out "$OUT_DIR/speed.md" \
    --json "$OUT_DIR/speed.json" \
    $EXTRA
STATUS=$?
set -e
echo "run_speed: the measurements took $(( $(date +%s) - STARTED )) s after the build. Table: $OUT_DIR/speed.md"
exit $STATUS
