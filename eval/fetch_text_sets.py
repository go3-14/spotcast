#!/usr/bin/env python3
"""Fetch the public text-search sets: SciFact and NFCorpus (BEIR), and XQuAD in five languages.

    python3 eval/fetch_text_sets.py                  # download or resume, then build the sets
    python3 eval/fetch_text_sets.py --verify         # check downloads against the pinned sizes and hashes
    python3 eval/fetch_text_sets.py --print-pins     # print sizes and hashes of the raw downloads

Writes one JSON file per set into eval/data/text/ (git-ignored; the text never enters git):
    {"corpus": [{"id", "title", "text"}], "queries": [{"id", "text"}], "qrels": {query: {doc: grade}}}

BEIR sets: the test split only. Queries are the test queries with judgements, at most 300,
sampled with a fixed seed. Every document relevant to a chosen query is kept (if these alone
exceed 2,000, queries are dropped until they fit). The rest of the 2,000 are random others.
XQuAD: each question is a query, its paragraph is the one relevant answer, and the corpus is
all paragraphs of that language.

Standard library only. Pinned sizes and SHA-256 are in PINS below. Licences are in eval/README.md.
"""

import argparse
import hashlib
import io
import json
import random
import sys
import time
import urllib.request
import zipfile
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
OUT_DIR = SCRIPT_DIR / "data" / "text"
RAW_DIR = OUT_DIR / "raw"

BEIR_BASE = "https://public.ukp.informatik.tu-darmstadt.de/thakur/BEIR/datasets"
XQUAD_COMMIT = "7d30520c717524000f0d9d2f9c10a069acd9d285"
XQUAD_BASE = f"https://raw.githubusercontent.com/google-deepmind/xquad/{XQUAD_COMMIT}"
XQUAD_LANGS = ["en", "de", "es", "hi", "zh"]

SEED = 20261222
MAX_QUERIES = 300
MAX_DOCUMENTS = 2000
USER_AGENT = "spotcast-eval"
TIMEOUT_SECONDS = 60
ATTEMPTS = 4

# name -> (url, size in bytes, SHA-256), checked on every run.
PINS = {
    "scifact.zip": (f"{BEIR_BASE}/scifact.zip", 2816079, "536e14446a0ba56ed1398ab1055f39fe852686ecad24a6306c80c490fa8e0165"),
    "nfcorpus.zip": (f"{BEIR_BASE}/nfcorpus.zip", 2448432, "efe5be03f8c5b86a5870102d0599d227c8c6e2484328e68c6522560385671b0b"),
    "xquad.en.json": (f"{XQUAD_BASE}/xquad.en.json", 609383, "e4c57d1c9143aaa1c5d265ba5987a65f4e69528d2a98f29d6e75019b10344f29"),
    "xquad.de.json": (f"{XQUAD_BASE}/xquad.de.json", 669810, "990b5d746746ed65ed4702ea5f35f99ffa4e2f1c390c07d003642acd937916f9"),
    "xquad.es.json": (f"{XQUAD_BASE}/xquad.es.json", 684322, "dcbae93ec3a9f4b9e78fd834a171d6f96c1a875e10e15b7530b7e4ef4971e37e"),
    "xquad.hi.json": (f"{XQUAD_BASE}/xquad.hi.json", 1680538, "df2cce3532b37e9beb8979704b5c9a4bf874358f105395a298b89427b43b9d24"),
    "xquad.zh.json": (f"{XQUAD_BASE}/xquad.zh.json", 808652, "691d0b3359bc6b8faa8de931dfdfe21d50a65861ae348e32a0d1a0190b0c8835"),
}


def die(message):
    print(f"error: {message}", file=sys.stderr)
    sys.exit(1)


def sha256_of(path):
    digest = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def download(url, dest):
    """Fetches url into dest, retrying a few times. Never leaves a partial file behind."""
    request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    part = dest.with_name(dest.name + ".part")
    for attempt in range(1, ATTEMPTS + 1):
        try:
            with urllib.request.urlopen(request, timeout=TIMEOUT_SECONDS) as r, open(part, "wb") as f:
                while True:
                    block = r.read(1 << 16)
                    if not block:
                        break
                    f.write(block)
            part.replace(dest)
            return
        except OSError as e:
            if attempt == ATTEMPTS:
                part.unlink(missing_ok=True)
                die(f"cannot download {url}: {e}")
            time.sleep(2 ** attempt)


def ensure_raw(name):
    """Returns the path of a raw download, checked against its pin."""
    url, size, digest = PINS[name]
    path = RAW_DIR / name
    if not path.exists():
        RAW_DIR.mkdir(parents=True, exist_ok=True)
        print(f"downloading {name}")
        download(url, path)
    actual_size = path.stat().st_size
    actual_hash = sha256_of(path)
    if size is None or digest is None:
        print(f"note: {name} has no pin yet; size {actual_size}, sha256 {actual_hash}")
    elif (actual_size, actual_hash) != (size, digest):
        path.unlink()
        die(f"{name} does not match its pin (size {actual_size}, sha256 {actual_hash}); deleted it, run again")
    return path


def read_member(zf, name):
    """Reads one named member of a zip archive. Nothing is extracted to disk."""
    try:
        with zf.open(name) as f:
            return io.TextIOWrapper(f, encoding="utf-8").read()
    except KeyError:
        die(f"the archive has no member {name}")


def read_jsonl(text):
    return [json.loads(line) for line in text.splitlines() if line.strip()]


def read_qrels(text):
    """Judgements as {query: {doc: grade}}, keeping only grades above zero."""
    qrels = {}
    for line in text.splitlines()[1:]:  # first line is the header
        parts = line.split("\t")
        if len(parts) < 3:
            continue
        query, doc, grade = parts[0], parts[1], int(parts[2])
        if grade > 0:
            qrels.setdefault(query, {})[doc] = grade
    return qrels


def build_beir(name, zip_path):
    """The test split of one BEIR dataset, cut to a fixed subset."""
    folder = name
    with zipfile.ZipFile(zip_path) as zf:
        corpus_rows = read_jsonl(read_member(zf, f"{folder}/corpus.jsonl"))
        query_rows = read_jsonl(read_member(zf, f"{folder}/queries.jsonl"))
        qrels = read_qrels(read_member(zf, f"{folder}/qrels/test.tsv"))

    queries = {str(q["_id"]): q["text"] for q in query_rows}
    usable = sorted(q for q in qrels if q in queries)
    rng = random.Random(SEED)
    if len(usable) > MAX_QUERIES:
        usable = sorted(rng.sample(usable, MAX_QUERIES))

    # Keep whole queries while their relevant documents fit in the budget.
    chosen, relevant = [], set()
    order = usable[:]
    rng.shuffle(order)
    for q in order:
        added = relevant | set(qrels[q])
        if len(added) <= MAX_DOCUMENTS:
            chosen.append(q)
            relevant = added
    chosen.sort()

    corpus_by_id = {str(d["_id"]): d for d in corpus_rows}
    others = sorted(set(corpus_by_id) - relevant)
    rng.shuffle(others)
    keep = relevant | set(others[: max(0, MAX_DOCUMENTS - len(relevant))])

    corpus = [
        {"id": doc_id, "title": corpus_by_id[doc_id].get("title", ""), "text": corpus_by_id[doc_id]["text"]}
        for doc_id in sorted(keep)
    ]
    return {
        "corpus": corpus,
        "queries": [{"id": q, "text": queries[q]} for q in chosen],
        "qrels": {q: qrels[q] for q in chosen},
    }


def build_xquad(path):
    """XQuAD of one language: every question is a query, every paragraph is a document."""
    data = json.loads(path.read_text(encoding="utf-8"))
    corpus, queries, qrels = [], [], {}
    for a_index, article in enumerate(data["data"]):
        for p_index, paragraph in enumerate(article["paragraphs"]):
            doc_id = f"{a_index}-{p_index}"
            corpus.append({"id": doc_id, "title": article.get("title", ""), "text": paragraph["context"]})
            for qa in paragraph["qas"]:
                queries.append({"id": qa["id"], "text": qa["question"]})
                qrels[qa["id"]] = {doc_id: 1}
    return {"corpus": corpus, "queries": queries, "qrels": qrels}


def write_set(name, data):
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    out = OUT_DIR / f"{name}.json"
    with open(out, "w", encoding="utf-8") as f:
        json.dump(data, f, ensure_ascii=False)
    print(f"wrote {out.name}: {len(data['corpus'])} documents, {len(data['queries'])} queries")


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--verify", action="store_true", help="check downloads only")
    parser.add_argument("--print-pins", action="store_true", help="print sizes and hashes")
    args = parser.parse_args()

    names = list(PINS)
    if args.verify or args.print_pins:
        for name in names:
            path = RAW_DIR / name
            if not path.exists():
                print(f"missing {name}")
                continue
            size, digest = path.stat().st_size, sha256_of(path)
            if args.print_pins:
                print(f"{name}: {size} {digest}")
                continue
            _, pin_size, pin_hash = PINS[name]
            ok = (size, digest) == (pin_size, pin_hash)
            print(f"{name}: {'ok' if ok else 'DOES NOT MATCH THE PIN'}")
        return

    for name in names:
        ensure_raw(name)
    write_set("scifact", build_beir("scifact", RAW_DIR / "scifact.zip"))
    write_set("nfcorpus", build_beir("nfcorpus", RAW_DIR / "nfcorpus.zip"))
    for lang in XQUAD_LANGS:
        write_set(f"xquad-{lang}", build_xquad(ensure_raw(f"xquad.{lang}.json")))


if __name__ == "__main__":
    main()
