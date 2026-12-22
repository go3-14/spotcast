#!/usr/bin/env python3
"""Run the system Tesseract on one set, one picture at a time, and write the run file that
eval/score_ocr.py reads.

    python3 eval/run_tesseract.py SET --psm 3 [--data DIR] [--threads 4]

Runs `tesseract <picture> stdout -l eng --psm N` for each picture of DIR/SET/manifest.json,
with OMP_THREAD_LIMIT set to the thread count. Seconds per picture are wall-clock times of the
subprocess. Peak memory is the largest peak resident size of any tesseract process (getrusage
of the children, KiB; on Linux this is the VmHWM of the largest one).

Output: DIR/results/tesseract-psmN__SET.jsonl: one line per picture, then a summary line.
Standard library only.
"""

import argparse
import json
import os
import resource
import subprocess
import sys
import time
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
DEFAULT_DATA = SCRIPT_DIR / "data" / "ocr"


def tesseract_version():
    out = subprocess.run(["tesseract", "--version"], capture_output=True, text=True)
    return (out.stdout or out.stderr).splitlines()[0].strip()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("set")
    parser.add_argument("--psm", type=int, default=3)
    parser.add_argument("--data", default=str(DEFAULT_DATA))
    parser.add_argument("--threads", type=int, default=4)
    args = parser.parse_args()

    data = Path(args.data)
    set_dir = data / args.set
    results = data / "results"
    results.mkdir(parents=True, exist_ok=True)
    out_path = results / f"tesseract-psm{args.psm}__{args.set}.jsonl"
    manifest = json.loads((set_dir / "manifest.json").read_text(encoding="utf-8"))

    env = dict(os.environ, OMP_THREAD_LIMIT=str(args.threads))
    started_load = time.perf_counter()
    subprocess.run(["tesseract", "--list-langs"], capture_output=True, env=env, check=True)
    load_seconds = time.perf_counter() - started_load

    with out_path.open("w", encoding="utf-8") as f:
        for entry in manifest["pictures"]:
            started = time.perf_counter()
            proc = subprocess.run(
                ["tesseract", str(set_dir / entry["file"]), "stdout", "-l", "eng", "--psm", str(args.psm)],
                capture_output=True, text=True, env=env,
            )
            seconds = time.perf_counter() - started
            if proc.returncode != 0:
                sys.exit(f"tesseract failed on {entry['id']}: exit {proc.returncode}")
            f.write(json.dumps({"id": entry["id"], "seconds": seconds, "text": proc.stdout}) + "\n")
        summary = {
            "summary": True,
            "model": f"tesseract psm {args.psm}",
            "set": args.set,
            "threads": args.threads,
            "pictures": len(manifest["pictures"]),
            "load_seconds": load_seconds,
            "peak_kib": resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss,
            "version": tesseract_version(),
        }
        f.write(json.dumps(summary) + "\n")
    print(f"wrote {out_path}")


if __name__ == "__main__":
    main()
