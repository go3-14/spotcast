# Evaluation photo set

A fixed set of 1,000 photos from COCO val2017, each with a caption. We use it to
measure photo search against known answers: the caption of each photo is the
query, and the photo is the expected result.

## Fetch it

```sh
python3 eval/fetch_coco.py            # download or resume into eval/data/coco
python3 eval/fetch_coco.py --verify   # check existing files, download nothing
```

Needs Python 3 only. The captions are read from the COCO annotations archive
with HTTP Range requests, so only the one small JSON file is downloaded (about
1 MB, not the 241 MB archive). The 1,000 photos are about 160 MB, fetched with
16 parallel downloads by default (`--workers`, 1 to 16).

Re-running is safe: files that already match are skipped, and a damaged file is
fetched again. Ctrl+C stops cleanly.

Output in `eval/data/coco/`:

- `images/<12-digit id>.jpg`: the photos
- `queries.json`: a list of `{"image": ..., "query": ...}` in manifest order

`eval/coco_manifest.json` is committed. It lists each photo's id, file name,
size and sha256, plus the sha256 of the captions file. It contains no captions.
A normal run checks every file against it.

## Not in version control

Photos and the downloaded annotations are never committed. `eval/data/` is in
`.gitignore`.

## Licences

The COCO annotations, including the captions, belong to the COCO Consortium and are licensed under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). The consortium does not own the photos. Each has its own licence chosen by its Flickr owner, and some do not allow commercial use or changes. Use of the photos must follow the Flickr Terms of Use. Spotcast uses this set only for local testing and does not redistribute it.

## Text sets

`eval/fetch_text_sets.py` downloads and builds the public text-search sets into `eval/data/text/`
(not in version control). Run it with `python3 eval/fetch_text_sets.py`. The downloads are pinned by size and
SHA-256 in the script.

- **SciFact** (BEIR test split, a fixed sample of at most 300 queries and 2,000 documents). Claims and evidence
  are [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/); the abstracts are
  [ODC-By 1.0](https://opendatacommons.org/licenses/by/1-0/), taken from S2ORC. Neither has a non-commercial or
  share-alike term.
- **NFCorpus** (BEIR test split, the same sampling). The BEIR page and the NFCorpus homepage name no licence. The
  homepage says the data is free for academic use and that other uses of the NutritionFacts.org data need the
  authors' consent. Spotcast uses it for local measurement only and does not redistribute it.
- **XQuAD** (commit `7d30520c717524000f0d9d2f9c10a069acd9d285`, English, German, Spanish, Hindi, Chinese). Licensed
  [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/), which requires share-alike for derived data.

`eval/make_search_set.py` builds the corpus of the combined search test from XQuAD-en and SciFact and picks the
test queries (`search_queries.json`), and `eval/run_search_eval.sh` runs them through the real search. The 15
generated queries contain some titles and words of those two sets, under their licences above.

None of these sets is a person's own files. Apart from that, the text is never committed. The text models are downloaded by
`ensure` in the benchmark script and verified against pinned hashes; their licences are MIT or Apache-2.0 upstream.

## OCR sets

`eval/fetch_ocr_sets.py` builds three sets into `eval/data/ocr/` (not in version control). Run it with
`python3 eval/fetch_ocr_sets.py`. It installs Pillow into `eval/data/ocr/venv` on first use, never into the system.

- **screens** (100 rendered pictures): window, column, code and chat layouts, Liberation Sans, Serif and Mono fonts
  (SIL Open Font License 1.1), 11 to 20 px text, light, dark and low-contrast grey themes. The text is XQuAD-en,
  so the pictures are derived from it and carry its [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/)
  licence. They are local data only.
- **scans** (60 rendered A4 pages at 150 to 200 dpi, rotated, blurred, noisy, unevenly lit, JPEG quality 40 to 70): same
  text and licence as screens.
- **photos** (200 pictures): the annotations are TextOCR 0.1 val, [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).
  The pictures come from the TextVQA image archive, which takes them from Open Images. Each photo keeps the licence
  of its Flickr owner, so local testing only; do not redistribute them.

The models are PP-OCRv6 tiny and small from PaddlePaddle's ONNX exports on Hugging Face (Apache-2.0), downloaded by the
benchmark script into `eval/data/ocr/models`. Tesseract 5 is the system command (Apache-2.0).

## Speed and memory

Run by hand before a release, never in CI: CI machines are too uneven for timings.

- `eval/run_speed.sh` builds the release binaries, makes a corpus of made-up files in a folder on disk
  (under `/var/tmp`, never in `/tmp`, which is in memory) and measures the real `spotcastd` through its
  socket: start times, indexing of names, text and pictures, search latency (first reply and last reply,
  median, p95 and worst), memory, and CPU used while idle for 30 seconds. It writes
  `eval/data/speed/speed.md` and `speed.json`. Use `--update-limits` to write new limits from the run, and
  `--wait-unload` to also wait 11 minutes for the models to unload. `PHOTOS_DIR=<folder of JPEGs>` adds
  real picture indexing. It refuses to run on battery and warns when the load is above 1.
- `eval/run_launcher_speed.sh` measures the hotkey to a visible launcher in a nested Hyprland with its
  own runtime folder, so the real session is not touched. It writes `eval/data/speed/launcher.md`.
- `eval/speed_limits.json` holds the limits. Rows with a target come from `docs/ARCHITECTURE.md`. The other
  rows are 1.5 times the first good measurement (or a value / 1.5 for indexing rates). The values in this
  file were fixed on a quiet machine on 2026-12-23; `--update-limits` marks new ones as provisional again. The script ends with an error and names the
  rows that are over their limit.

The corpus is made up: 100,000 file rows (20,000 with text, 10,000 pictures), and 100,000 passage vectors.
The text is read by the engine, so text indexing is real. The picture and passage vectors are made up and
written into the database while the engine is stopped, so their scores mean nothing, but the time to search
them is real. The models are the real ones from `SPOTCAST_MODELS_DIR`.
