#!/usr/bin/env python3
"""Score OCR runs against the drawn or annotated text, and apply the fixed choice rule.

    python3 eval/score_ocr.py [DATA_DIR]             # default DATA_DIR: eval/data/ocr

Reads DATA_DIR/<set>/manifest.json (the "truth" of each picture) and DATA_DIR/results/*.jsonl,
one file per candidate and set (see eval/run_ocr_benchmark.sh). Writes DATA_DIR/results/summary.json
and prints a Markdown table.

Words: runs of letters or digits of at least 3 characters, case-folded, punctuation dropped,
counted as a multiset. Per picture: precision = matched / predicted words, recall = matched /
true words, F1 = 2PR / (P + R). Per set: the mean F1, with the mean recall and precision.

THE RULE, fixed before any measured number was seen (do not change it to suit the scores):
  1. Score = the mean of the three per-set F1 values (screens, scans, photos).
  2. An ONNX candidate qualifies if its peak memory (VmHWM) is at most 500 MiB and the median
     time for a screens picture is at most 3 s.
  3. Of the qualifying ONNX candidates, tiny wins if its score is within 0.03 of small's,
     otherwise small. If one qualifies, it is the choice. If none does, nothing is chosen.
  4. Tesseract is chosen only if its score beats the chosen ONNX model by more than 0.05.
  Tesseract's entry uses, per set, the better of --psm 3 and --psm 11 (psm 11 is tried on
  screens and photos only).

Standard library only.
"""

import json
import re
import statistics
import sys
from collections import Counter
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
DEFAULT_DATA = SCRIPT_DIR / "data" / "ocr"
SETS = ["screens", "scans", "photos"]
WORD = re.compile(r"[^\W_]{3,}")

MEMORY_LIMIT_KIB = 500 * 1024
SCREEN_TIME_LIMIT_S = 3.0
TINY_VS_SMALL_MARGIN = 0.03
TESSERACT_MARGIN = 0.05


def words(text):
    return Counter(WORD.findall(text.casefold()))


def f1_of(truth, pred):
    """Precision, recall and F1 of two word multisets."""
    t_total = sum(truth.values())
    p_total = sum(pred.values())
    matched = sum((truth & pred).values())
    recall = matched / t_total if t_total else 0.0
    precision = matched / p_total if p_total else 0.0
    f1 = 2 * precision * recall / (precision + recall) if precision + recall else 0.0
    return precision, recall, f1


def read_run(path):
    """A run file: per-picture records and one summary line (the last line)."""
    records, summary = {}, None
    for line in path.read_text(encoding="utf-8").splitlines():
        if not line.strip():
            continue
        obj = json.loads(line)
        if obj.get("summary"):
            summary = obj
        else:
            records[obj["id"]] = obj
    return records, summary


def score_set(manifest_path, records):
    """Mean F1, recall and precision for one set, plus the per-picture seconds."""
    doc = json.loads(manifest_path.read_text(encoding="utf-8"))
    rows, seconds, missing = [], [], 0
    for entry in doc["pictures"]:
        record = records.get(entry["id"])
        if record is None:
            missing += 1
            rows.append((0.0, 0.0, 0.0))
            continue
        rows.append(f1_of(words(entry["truth"]), words(record["text"])))
        seconds.append(float(record["seconds"]))
    if not rows:
        raise SystemExit(f"no pictures in {manifest_path}")
    precision, recall, f1 = (statistics.fmean(col) for col in zip(*rows))
    return {
        "f1": f1,
        "recall": recall,
        "precision": precision,
        "pictures": len(rows),
        "missing": missing,
        "median_seconds": statistics.median(seconds) if seconds else None,
        "p95_seconds": percentile(seconds, 0.95),
        "per_picture_f1": {e["id"]: row[2] for e, row in zip(doc["pictures"], rows)},
    }


def percentile(values, q):
    if not values:
        return None
    ordered = sorted(values)
    index = min(len(ordered) - 1, max(0, round(q * (len(ordered) - 1) + 0.5) - 1))
    return ordered[index]


def main():
    data = Path(sys.argv[1]) if len(sys.argv) > 1 else DEFAULT_DATA
    results = data / "results"
    runs = {}
    for path in sorted(results.glob("*.jsonl")):
        # File names: <candidate>__<set>.jsonl, where candidate is ocr-tiny, ocr-small or tesseract-psmN.
        candidate, _, set_name = path.stem.partition("__")
        if set_name not in SETS:
            continue
        records, summary = read_run(path)
        if summary is None:
            print(f"skipped {path.name}: no summary line (the run failed)", file=sys.stderr)
            continue
        scores = score_set(data / set_name / "manifest.json", records)
        scores["peak_kib"] = summary["peak_kib"]
        scores["load_seconds"] = summary.get("load_seconds")
        runs.setdefault(candidate, {})[set_name] = scores

    table = {}
    for candidate, per_set in runs.items():
        if "tesseract" in candidate:
            continue
        table[candidate] = per_set
    # Tesseract: per set, the better of psm 3 and psm 11 (psm 11 only on screens and photos).
    tess = {}
    for candidate, per_set in runs.items():
        if not candidate.startswith("tesseract-psm"):
            continue
        psm = candidate.removeprefix("tesseract-psm")
        for set_name, scores in per_set.items():
            tess.setdefault(set_name, {})
            current = tess[set_name].get("psm")
            if current is None or scores["f1"] > tess[set_name]["scores"]["f1"]:
                tess[set_name] = {"psm": psm, "scores": scores}
    if tess:
        table["tesseract"] = {s: dict(v["scores"], psm=v["psm"]) for s, v in tess.items()}

    summary = {}
    for candidate, per_set in table.items():
        if len(per_set) < len(SETS):
            continue
        mean_f1 = statistics.fmean(per_set[s]["f1"] for s in SETS)
        screen_median = per_set["screens"]["median_seconds"]
        peak = max(per_set[s]["peak_kib"] for s in SETS)
        summary[candidate] = {
            "score": mean_f1,
            "per_set": per_set,
            "peak_kib": peak,
            "screen_median_seconds": screen_median,
        }

    choice = choose(summary)
    out = {"candidates": summary, "choice": choice}
    (results / "summary.json").write_text(json.dumps(out, indent=1) + "\n", encoding="utf-8")
    print_table(summary, choice)


def choose(summary):
    """Applies the rule in the module docstring. Returns a dict that says what was chosen."""
    qualifying = []
    for name in ("ocr-tiny", "ocr-small"):
        if name not in summary:
            continue
        c = summary[name]
        ok_memory = c["peak_kib"] is not None and c["peak_kib"] <= MEMORY_LIMIT_KIB
        ok_time = c["screen_median_seconds"] is not None and c["screen_median_seconds"] <= SCREEN_TIME_LIMIT_S
        c["qualifies"] = bool(ok_memory and ok_time)
        if c["qualifies"]:
            qualifying.append(name)
    if not qualifying:
        return {"onnx": None, "tesseract": False, "note": "no ONNX candidate qualifies; stop and report"}
    if len(qualifying) == 2:
        tiny, small = summary["ocr-tiny"]["score"], summary["ocr-small"]["score"]
        onnx = "ocr-tiny" if tiny >= small - TINY_VS_SMALL_MARGIN else "ocr-small"
    else:
        onnx = qualifying[0]
    result = {"onnx": onnx, "tesseract": False}
    if "tesseract" in summary:
        if summary["tesseract"]["score"] > summary[onnx]["score"] + TESSERACT_MARGIN:
            result["tesseract"] = True
    result["final"] = "tesseract" if result["tesseract"] else onnx
    return result


def print_table(summary, choice):
    print("| candidate | screens F1 | scans F1 | photos F1 | score | recall (mean) | precision (mean) | screens median s | photos p95 s | peak MiB |")
    print("|---|---|---|---|---|---|---|---|---|---|")
    for name, c in summary.items():
        per = c["per_set"]
        recall = statistics.fmean(per[s]["recall"] for s in SETS)
        precision = statistics.fmean(per[s]["precision"] for s in SETS)
        peak = "" if c["peak_kib"] is None else f"{c['peak_kib'] / 1024:.0f}"
        label = name
        if name == "tesseract":
            label = "tesseract 5 (psm " + "/".join(f"{s}:{per[s]['psm']}" for s in SETS) + ")"
        print(
            f"| {label} | {per['screens']['f1']:.3f} | {per['scans']['f1']:.3f} | {per['photos']['f1']:.3f} | "
            f"{c['score']:.3f} | {recall:.3f} | {precision:.3f} | {c['screen_median_seconds']:.2f} | "
            f"{per['photos']['p95_seconds']:.2f} | {peak} |"
        )
    print()
    print("choice:", json.dumps(choice))


if __name__ == "__main__":
    main()
