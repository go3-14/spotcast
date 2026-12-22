#!/usr/bin/env bash
# Text-model benchmark: MiniLM-L6, bge-small-en and multilingual-e5-small, full and int8.
#
# Builds the text_benchmark example once, then runs every step in order, one process per
# model, precision and set, so memory figures are per model. Timing runs wait for a quiet
# machine (1-minute load average under 3, for up to 10 minutes) and run alone; the load
# is recorded in each timing result. Quality numbers do not depend on load.
#
# Usage:
#   eval/run_text_benchmark.sh [DATA_DIR] [OUT_DIR] [--quality-only | --timing-only]
#
# Defaults: eval/data/text and eval/data/text/results. Run eval/fetch_text_sets.py first.
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$script_dir/.." && pwd)"

quality=1
timing=1
positional=()
for arg in "$@"; do
    case "$arg" in
        --quality-only) timing=0 ;;
        --timing-only) quality=0 ;;
        *) positional+=("$arg") ;;
    esac
done
data="${positional[0]:-$repo/eval/data/text}"
out="${positional[1]:-$data/results}"
mkdir -p "$out"

if command -v mise >/dev/null 2>&1; then
    cargo=(mise exec -- cargo)
else
    cargo=(cargo)
fi
(cd "$repo" && "${cargo[@]}" build --release -p spotcast-models --example text_benchmark)
target_dir="${CARGO_TARGET_DIR:-$repo/target}"
bin="$target_dir/release/examples/text_benchmark"

models=(minilm bge-small e5-small)
precisions=(full int8)
sets=(scifact nfcorpus xquad-en xquad-de xquad-es xquad-hi xquad-zh)

# Wait for a quiet machine before a timing run.
wait_for_quiet() {
    for _ in $(seq 1 60); do
        load="$(cut -d' ' -f1 /proc/loadavg)"
        if awk -v l="$load" 'BEGIN { exit !(l < 3) }'; then
            return 0
        fi
        echo "load $load is high; waiting 10 seconds"
        sleep 10
    done
    echo "machine never went quiet; timings below are marked noisy in the summary"
}

for model in "${models[@]}"; do
    for precision in "${precisions[@]}"; do
        echo
        echo "== ensure: $model $precision"
        "$bin" ensure --model "$model" --precision "$precision"
    done
done

if [ "$quality" -eq 1 ]; then
    for model in "${models[@]}"; do
        for precision in "${precisions[@]}"; do
            for set in "${sets[@]}"; do
                echo
                echo "== quality: $model $precision $set"
                "$bin" quality --model "$model" --precision "$precision" --set "$set" \
                    --data "$data" --out "$out" || echo "FAILED: $model $precision $set"
            done
        done
    done
fi

if [ "$timing" -eq 1 ]; then
    for model in "${models[@]}"; do
        for precision in "${precisions[@]}"; do
            echo
            echo "== timing: $model $precision (load $(cut -d' ' -f1-3 /proc/loadavg))"
            wait_for_quiet
            "$bin" timing --model "$model" --precision "$precision" --data "$data" --out "$out" \
                || echo "FAILED: timing $model $precision"
        done
    done
fi

echo
echo "== summary"
"$bin" summary --out "$out" | tee "$out/summary.md"
