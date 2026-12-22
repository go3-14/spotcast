#!/usr/bin/env bash
# OCR benchmark: PP-OCRv6 tiny and small (ONNX, this crate) and Tesseract 5 (system command).
#
# Builds the ocr_benchmark example once, makes sure both models are on disk, then runs every
# candidate on every set, one process per candidate and set, so memory figures are per
# candidate. ONNX runs and Tesseract use 4 threads. Runs go one after another. Load is
# recorded before each run. The scorer prints the table and applies the rule in eval/score_ocr.py.
#
# Usage:
#   eval/run_ocr_benchmark.sh [DATA_DIR]
#
# Defaults: eval/data/ocr. Run eval/fetch_ocr_sets.py first. Models go to DATA_DIR/models.
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$script_dir/.." && pwd)"
data="${1:-$repo/eval/data/ocr}"
models="$data/models"
results="$data/results"
mkdir -p "$results"

if command -v mise >/dev/null 2>&1; then
    cargo=(mise exec -- cargo)
else
    cargo=(cargo)
fi
(cd "$repo" && "${cargo[@]}" build --release -p spotcast-models --example ocr_benchmark)
target_dir="${CARGO_TARGET_DIR:-$repo/target}"
bin="$target_dir/release/examples/ocr_benchmark"

for model in tiny small; do
    echo "== ensure: $model"
    "$bin" ensure --model "$model" --models "$models"
done

for set in screens scans photos; do
    for model in tiny small; do
        echo
        echo "== ocr-$model $set (load $(cut -d' ' -f1-3 /proc/loadavg))"
        "$bin" run --model "$model" --models "$models" --set "$set" --data "$data" \
            --out "$results/ocr-$model""__$set.jsonl" --threads 4
    done
done

for set in screens scans photos; do
    psms=(3)
    if [ "$set" != "scans" ]; then
        psms=(3 11)
    fi
    for psm in "${psms[@]}"; do
        echo
        echo "== tesseract psm $psm $set (load $(cut -d' ' -f1-3 /proc/loadavg))"
        python3 "$script_dir/run_tesseract.py" "$set" --psm "$psm" --data "$data" --threads 4
    done
done

echo
echo "== score"
python3 "$script_dir/score_ocr.py" "$data" | tee "$results/summary.md"
