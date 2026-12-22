#!/usr/bin/env python3
"""Make the corpus folder and the queries for the combined search evaluation.

    python3 eval/fetch_text_sets.py     # first, once
    python3 eval/make_search_set.py

Writes, all with a fixed seed:
    eval/data/search/corpus/*.txt        XQuAD-en paragraphs and the SciFact sample, one file each
    eval/data/search/development.json    development queries, none of them among the test queries
    eval/search_queries.json             the 50 test queries (committed; never edited by hand)

For XQuAD and SciFact only the query ids are stored, not the dataset's text. The other 15
queries are made by rule from the corpus: 5 exact file names, 5 file names without the
extension and with one typing error, and 5 pairs of rare words from one document.
Standard library only.
"""

import json
import random
import re
import string
from collections import Counter
from pathlib import Path

EVAL = Path(__file__).resolve().parent
TEXT = EVAL / "data" / "text"
OUT = EVAL / "data" / "search"
QUERIES = EVAL / "search_queries.json"

SEED = 20261222
XQUAD_QUERIES = 20
SCIFACT_QUERIES = 15
PER_RULE = 5
# The one-word check: how many words, and in how many documents each must be.
ONE_WORDS = 30
WORD_DOCUMENTS = (5, 50)
NAME_CHARS = 60


def slug(title):
    """A title as a file name: letters, digits and spaces, cut at a word."""
    words = re.findall(r"[A-Za-z0-9]+", title)
    name = ""
    for word in words:
        longer = f"{name} {word}" if name else word
        if len(longer) > NAME_CHARS:
            break
        name = longer
    return name or "untitled"


def file_names(xquad, scifact):
    """{(set, document id): file name}. Names are unique without regard to case."""
    names, taken = {}, set()
    for key, data in (("xquad", xquad), ("scifact", scifact)):
        for doc in data["corpus"]:
            stem = slug(doc["title"])
            if key == "xquad":
                stem = f"{stem} {doc['id'].split('-')[1]}"
            if stem.lower() in taken:
                stem = f"{stem} {doc['id']}"
            assert stem.lower() not in taken
            taken.add(stem.lower())
            names[(key, doc["id"])] = f"{stem}.txt"
    return names


def words_of(text):
    return set(re.findall(r"[a-z]{5,}", text.lower()))


def typo(stem, rng):
    """One typing error: two letters swapped, or one dropped, doubled or replaced."""
    while True:
        at = rng.randrange(1, len(stem) - 1)
        kind = rng.choice(["swap", "drop", "double", "replace"])
        if not stem[at].isalpha():
            continue
        if kind == "swap":
            if not stem[at + 1].isalpha() or stem[at] == stem[at + 1]:
                continue
            return stem[:at] + stem[at + 1] + stem[at] + stem[at + 2:]
        if kind == "drop":
            return stem[:at] + stem[at + 1:]
        if kind == "double":
            return stem[:at] + stem[at] + stem[at:]
        other = rng.choice([c for c in string.ascii_lowercase if c != stem[at].lower()])
        return stem[:at] + other + stem[at + 1:]


def main():
    xquad = json.loads((TEXT / "xquad-en.json").read_text(encoding="utf-8"))
    scifact = json.loads((TEXT / "scifact.json").read_text(encoding="utf-8"))
    names = file_names(xquad, scifact)

    corpus = OUT / "corpus"
    corpus.mkdir(parents=True, exist_ok=True)
    for old in corpus.glob("*.txt"):
        old.unlink()
    # The runner's index is of the old files.
    for old in OUT.glob("index.db*"):
        old.unlink()
    documents = {}
    for key, data in (("xquad", xquad), ("scifact", scifact)):
        for doc in data["corpus"]:
            # The title of an XQuAD article is its file name only; the paragraph is the text.
            text = doc["text"] if key == "xquad" else f"{doc['title']}\n\n{doc['text']}"
            name = names[(key, doc["id"])]
            documents[name] = text
            (corpus / name).write_text(text + "\n", encoding="utf-8")

    rng = random.Random(SEED)
    xquad_ids = sorted(q["id"] for q in xquad["queries"])
    scifact_ids = sorted(q["id"] for q in scifact["queries"])
    chosen_xquad = sorted(rng.sample(xquad_ids, XQUAD_QUERIES))
    chosen_scifact = sorted(rng.sample(scifact_ids, SCIFACT_QUERIES))

    generated = []
    all_names = sorted(documents)
    for name in rng.sample(all_names, PER_RULE):
        generated.append({"class": "exact_name", "query": name, "file": name})
    long_enough = [n for n in all_names if len(n) >= 12]
    for name in rng.sample(long_enough, PER_RULE):
        generated.append({"class": "typo_name", "query": typo(name[:-4], rng), "file": name})

    frequency = Counter()
    for text in documents.values():
        frequency.update(words_of(text))
    name_words = {n: words_of(n) for n in all_names}
    order = all_names[:]
    rng.shuffle(order)
    pairs = 0
    for name in order:
        # Words that no other document has, and that the file name does not give away.
        rare = sorted(w for w in words_of(documents[name]) - name_words[name] if frequency[w] == 1)
        if len(rare) < 2:
            continue
        generated.append({"class": "rare_words", "query": " ".join(rng.sample(rare, 2)), "file": name})
        pairs += 1
        if pairs == PER_RULE:
            break

    out = {"seed": SEED, "xquad_en": chosen_xquad, "scifact": chosen_scifact, "generated": generated}
    QUERIES.write_text(json.dumps(out, indent=1) + "\n", encoding="utf-8")

    # Everything else is for development: choosing the minimum score of meaning search.
    development = []
    for key, data, chosen in (("xquad", xquad, chosen_xquad), ("scifact", scifact, chosen_scifact)):
        for query in data["queries"]:
            if query["id"] in chosen:
                continue
            relevant = [names[(key, d)] for d in data["qrels"][query["id"]] if (key, d) in names]
            development.append({"set": key, "query": query["text"], "files": relevant})

    # The test queries with their text and answers, for the runner. Not committed.
    test = []
    for key, data, chosen in (("xquad", xquad, chosen_xquad), ("scifact", scifact, chosen_scifact)):
        texts = {q["id"]: q["text"] for q in data["queries"]}
        for query_id in chosen:
            relevant = [names[(key, d)] for d in data["qrels"][query_id]]
            test.append({"class": key, "query": texts[query_id], "files": relevant})
    test += [{"class": g["class"], "query": g["query"], "files": [g["file"]]} for g in generated]

    # Single words that a fair number of documents have, for the one-word check.
    usable = sorted(w for w, n in frequency.items() if WORD_DOCUMENTS[0] <= n <= WORD_DOCUMENTS[1])
    one_words = random.Random(SEED).sample(usable, ONE_WORDS)
    (OUT / "words.json").write_text(json.dumps(one_words), encoding="utf-8")

    (OUT / "development.json").write_text(json.dumps(development), encoding="utf-8")
    (OUT / "test.json").write_text(json.dumps(test), encoding="utf-8")
    print(f"{len(documents)} files, {len(test)} test and {len(development)} development queries")


if __name__ == "__main__":
    main()
