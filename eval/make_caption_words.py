#!/usr/bin/env python3
"""Short queries for the blended-pictures measurement, made from the COCO captions.

Every word of 3 or more letters, and every pair of neighbouring words, that is in the captions
of 5 to 100 of the 1,000 pictures in `queries.json`. Stop words are left out, and for pairs a
pair with a stop word is left out too. If there are more than 1,500, 1,500 are taken with a
fixed random seed. The right answers of a query are the pictures with that word or pair in any
of their captions.

Usage: python3 eval/make_caption_words.py <coco folder> <output json>
"""

import json
import random
import re
import sys

SEED = 33
LOW, HIGH = 5, 100
MAX_QUERIES = 1500

# A small fixed list of English stop words.
STOP = set(
    """a an and are as at be been but by for from had has have he her his i in is it its
    of on or she that the their them then there these they this to was we were will with
    while who which up down near next two one three some other over under into onto out
    about also is are being do does did not no yes""".split()
)


def words(caption):
    return [w for w in re.findall(r"[a-z]+", caption.lower())]


def main(coco, out):
    ann = json.load(open(f"{coco}/captions_val2017.json"))
    queries = json.load(open(f"{coco}/queries.json"))
    wanted = {int(q["image"].split(".")[0]) for q in queries}
    print(f"pictures: {len(wanted)}")

    captions = {}
    for a in ann["annotations"]:
        if a["image_id"] in wanted:
            captions.setdefault(a["image_id"], []).append(a["caption"])
    print(f"pictures with captions: {len(captions)}")

    singles, pairs = {}, {}
    for pic, texts in captions.items():
        for text in texts:
            ws = words(text)
            for w in ws:
                if len(w) >= 3:
                    singles.setdefault(w, set()).add(pic)
            for a, b in zip(ws, ws[1:]):
                pairs.setdefault((a, b), set()).add(pic)

    chosen = []
    for w, pics in singles.items():
        if w not in STOP and LOW <= len(pics) <= HIGH:
            chosen.append((w, sorted(pics)))
    for (a, b), pics in pairs.items():
        if a in STOP or b in STOP or len(a) < 3 or len(b) < 3:
            continue
        if LOW <= len(pics) <= HIGH:
            chosen.append((f"{a} {b}", sorted(pics)))
    chosen.sort()
    print(f"words and pairs in 5 to 100 pictures: {len(chosen)}")
    if len(chosen) > MAX_QUERIES:
        chosen = random.Random(SEED).sample(chosen, MAX_QUERIES)
    print(f"queries written: {len(chosen)}")

    names = {int(q["image"].split(".")[0]): q["image"] for q in queries}
    data = [
        {"query": q, "pictures": [names[p] for p in pics]}
        for q, pics in chosen
    ]
    with open(out, "w") as f:
        json.dump(data, f)


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
