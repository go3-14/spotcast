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
