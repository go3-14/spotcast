#!/usr/bin/env bash
# Photo-search benchmark: CLIP ViT-B/32 and SigLIP2 B/16, full and int8.
#
# Builds the photo_benchmark example once, then runs every step in order, one
# process at a time, so memory figures are per model and precision.
#
# Usage:
#   eval/run_benchmark.sh [PHOTOS_DIR] [QUERIES_FILE] [OUT_DIR] [--accuracy-only | --sweep-only]
#
# Defaults are relative to the repository. --accuracy-only skips the timing steps.
# --sweep-only runs only the batch-size sweep (inference per photo at batch sizes
# 1, 2, 4, 8 and 16, for both models at full precision). Run timing only when the
# machine is otherwise idle.
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$script_dir/.." && pwd)"

accuracy_only=0
sweep_only=0
positional=()
for arg in "$@"; do
    case "$arg" in
        --accuracy-only) accuracy_only=1 ;;
        --sweep-only) sweep_only=1 ;;
        *) positional+=("$arg") ;;
    esac
done
if [ "$accuracy_only" -eq 1 ] && [ "$sweep_only" -eq 1 ]; then
    echo "error: choose one of --accuracy-only and --sweep-only" >&2
    exit 2
fi
env_file="environment.txt"
if [ "$sweep_only" -eq 1 ]; then
    env_file="environment-timing.txt"
fi
photos="${positional[0]:-$repo/eval/data/coco/images}"
queries="${positional[1]:-$repo/eval/data/coco/queries.json}"
out="${positional[2]:-$repo/eval/data/bench}"
mkdir -p "$out"

# Environment first, so the results can be read in context.
{
    echo "# Environment"
    if [ "$(uname -s)" = "Darwin" ]; then
        echo "cpu: $(sysctl -n machdep.cpu.brand_string)"
        echo "cores: $(sysctl -n hw.ncpu)"
        echo "memory: $(sysctl -n hw.memsize | awk '{printf "%.1f GiB", $1/1073741824}')"
    else
        echo "cpu: $(awk -F': ' '/^model name/ {print $2; exit}' /proc/cpuinfo)"
        echo "cores: $(nproc)"
        echo "memory: $(awk '/^MemTotal/ {printf "%.1f GiB", $2/1048576}' /proc/meminfo)"
    fi
    echo "kernel: $(uname -sr)"

    mains_online=0
    has_battery=0
    for supply in /sys/class/power_supply/*; do
        [ -r "$supply/type" ] || continue
        case "$(cat "$supply/type")" in
            Mains)
                if [ "$(cat "$supply/online" 2>/dev/null || echo 0)" = "1" ]; then
                    mains_online=1
                fi
                ;;
            Battery) has_battery=1 ;;
        esac
    done
    if [ "$mains_online" = 1 ]; then
        power="mains"
    elif [ "$has_battery" = 1 ]; then
        power="battery"
    else
        power="unknown"
    fi
    echo "power source: $power"

    governor="$(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2>/dev/null || echo unknown)"
    echo "cpu governor: $governor"
    if [ -r /proc/loadavg ]; then
        echo "load average (1, 5, 15 min): $(cut -d' ' -f1-3 /proc/loadavg)"
    else
        echo "load average: $(uptime | sed 's/.*load averages\{0,1\}: *//')"
    fi
    echo "date (UTC): $(date -u '+%Y-%m-%dT%H:%M:%SZ')"
} | tee "$out/$env_file"

# Build once.
if command -v mise >/dev/null 2>&1; then
    cargo=(mise exec -- cargo)
else
    cargo=(cargo)
fi
(cd "$repo" && "${cargo[@]}" build --release -p spotcast-models --example photo_benchmark)
target_dir="${CARGO_TARGET_DIR:-$repo/target}"
bin="$target_dir/release/examples/photo_benchmark"

models=(clip siglip2)
precisions=(full int8)

if [ "$sweep_only" -eq 0 ]; then
    # Accuracy: embed photos and queries, one process each.
    for model in "${models[@]}"; do
        for precision in "${precisions[@]}"; do
            echo
            echo "== images: $model $precision"
            "$bin" images --model "$model" --precision "$precision" --photos "$photos" --out "$out"
            echo "== texts: $model $precision"
            "$bin" texts --model "$model" --precision "$precision" --queries "$queries" --out "$out"
        done
    done

    echo
    echo "== score"
    "$bin" score --out "$out"

    if [ "$accuracy_only" -eq 1 ]; then
        echo
        echo "Accuracy only: timing steps skipped."
        exit 0
    fi

    # Timing: one process per model and precision, in turn.
    for model in "${models[@]}"; do
        for precision in "${precisions[@]}"; do
            echo
            echo "== time-images: $model $precision"
            "$bin" time-images --model "$model" --precision "$precision" --photos "$photos" \
                > "$out/time-images-$model-$precision.json"
            echo "== time-texts: $model $precision"
            "$bin" time-texts --model "$model" --precision "$precision" --queries "$queries" \
                > "$out/time-texts-$model-$precision.json"
        done
    done
fi

# Batch-size sweep: one process per model, full precision.
for model in "${models[@]}"; do
    echo
    echo "== time-batches: $model full"
    "$bin" time-batches --model "$model" --precision full --photos "$photos" \
        --sizes 1,2,4,8,16 > "$out/batch-sweep-$model.json"
done
echo
echo "Done. Results are in the output folder."
