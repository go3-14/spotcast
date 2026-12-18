# Photo models: SigLIP2 with full-precision photos and int8 text

## The question

Which model should Spotcast use to find photos by a description: CLIP ViT-B/32 or
SigLIP2 B/16? And at which precision: full or int8?

## The answer

Use SigLIP2 B/16, with full-precision photo weights and int8 text weights.

- It finds the captioned photo in the top 10 for 94.9% of queries (95% interval
  93.5% to 96.2%). The best CLIP setting reaches 87.3%.
- The cost is speed and memory. Indexing a photo with SigLIP2 takes about 5 times
  as long as with CLIP at its fastest batch size. The text model takes about 433 MiB
  of memory once loaded.
- The int8 SigLIP2 photo file loses about 22 points. So photos stay at full precision.

## Method

- **Photos and queries.** 1,000 photos from COCO val2017, each with one caption
  (see `eval/README.md`). The caption is the query, and the photo it describes is
  the one correct answer.
- **Strict scoring.** A result counts only if it is the captioned photo. A photo
  that looks almost the same still counts as a miss. Ties count against the query.
- **Chance.** With 1,000 photos, a random guess finds the right one in the top 10
  for 1% of queries.
- **Intervals.** 95% bootstrap intervals over the 1,000 queries, 2,000 resamples,
  fixed seed. Paired differences resample the same queries for both sides.
- **Runs.** Each model and precision was embedded in its own process, so memory
  figures are per model.

## Hardware

From `eval/data/bench/environment.txt` (accuracy run):

- CPU: AMD Ryzen 7 7435HS, 8 cores and 16 threads
- Memory: 15.4 GiB
- Kernel: Linux 7.2.15 (Omarchy)
- Power: mains, CPU governor `performance`
- Load average at the start of the accuracy run: 6.29 (1 minute). Other work was
  running during that run, but accuracy does not depend on timing.

The timing runs were separate from the accuracy run. They ran on mains power with a
load average of about 1.1 at the start, using 8 threads. The batch-size sweep
recorded its own environment in `eval/data/bench/environment-timing.txt`, with a
load average of 2.35 at the start.

## Accuracy

Recall is the share of the 1,000 queries whose photo is in the top k. Median rank
is the position of the correct photo; lower is better.

| Model | Photo | Query | Recall@1 | Recall@5 | Recall@10 (95% interval) | Median rank |
|---|---|---|---|---|---|---|
| CLIP | full | full | 0.498 | 0.769 | 0.873 (0.852 to 0.893) | 2 |
| CLIP | full | int8 | 0.400 | 0.687 | 0.804 (0.778 to 0.829) | 2 |
| CLIP | int8 | full | 0.480 | 0.761 | 0.864 (0.842 to 0.885) | 2 |
| CLIP | int8 | int8 | 0.388 | 0.694 | 0.807 (0.782 to 0.831) | 2 |
| SigLIP2 | full | full | 0.691 | 0.904 | 0.952 (0.939 to 0.965) | 1 |
| SigLIP2 | full | int8 | 0.653 | 0.889 | 0.949 (0.935 to 0.962) | 1 |
| SigLIP2 | int8 | full | 0.356 | 0.628 | 0.735 (0.706 to 0.762) | 3 |
| SigLIP2 | int8 | int8 | 0.331 | 0.604 | 0.711 (0.683 to 0.738) | 3 |

Paired differences in recall@10, in percentage points (95% interval):

| Comparison | Difference |
|---|---|
| SigLIP2 minus CLIP, full photo and full query | +7.9 (+5.9 to +10.0) |
| SigLIP2 full photo and int8 query, minus CLIP full photo and full query (the chosen setting) | +7.6 (+5.7 to +9.7) |
| SigLIP2 minus CLIP, int8 photo and int8 query | -9.6 (-12.8 to -6.4) |
| CLIP int8 minus full, both int8 and full | -6.6 (-8.7 to -4.5) |
| SigLIP2 int8 minus full, both int8 and full | -24.1 (-26.8 to -21.2) |
| SigLIP2 int8 photo minus full photo (query full) | -21.7 (-24.4 to -19.1) |
| SigLIP2 int8 query minus full query (photo full) | -0.3 (-1.3 to +0.6) |
| CLIP int8 photo minus full photo (query full) | -0.9 (-2.3 to +0.4) |
| CLIP int8 query minus full query (photo full) | -6.9 (-9.0 to -4.8) |

For the chosen setting, recall@1 is 0.653 against 0.498 for CLIP full/full, a gain of
15.5 points.

Reading the paired rows: the photo precision is what hurts SigLIP2, and the query
precision hardly matters for it. For CLIP it is the other way round. That is why
SigLIP2 can take int8 text at almost no cost while keeping full photos.

## Speed

Inference time per photo, full precision, 100 sampled photos, 8 threads. The sweep
excludes decoding and preprocessing, and reports the median of two runs.

| Batch size | 1 | 2 | 4 | 8 | 16 |
|---|---|---|---|---|---|
| CLIP full (ms per photo) | 23.7 | 18.4 | 14.4 | 17.2 | 13.5 |
| SigLIP2 full (ms per photo) | 68.6 | 68.2 | 77.0 | 88.2 | 98.3 |

The batch size used by default is the fastest one in the sweep: 16 for CLIP and 2
for SigLIP2. For SigLIP2, batch sizes 1 and 2 are within about 1% of each other, so the
choice between them does not matter much. The CLIP batch-8 figure is noisy (20.2 and
14.2 ms in the two runs); it does not change the choice.

At each model's fastest batch size, SigLIP2 takes about 5 times as long per photo as
CLIP (68.2 against 13.5 ms). At batch size 16 for both, the gap is about 7 times.

Full photo pipeline, from `eval/data/bench/time-images-*.json` (median per photo,
8 threads; decode and preprocessing included):

| Model and precision | Batch 1 total | Batch 16 total per photo |
|---|---|---|
| CLIP full | 23.6 ms | 13.7 ms |
| CLIP int8 | 14.9 ms | 10.4 ms |
| SigLIP2 full | 67.5 ms | 98.3 ms |
| SigLIP2 int8 | 40.4 ms | 69.4 ms |

A real index run with the default options indexed the 1,000 photos in 68.1 s, which
is 14.7 photos per second (SigLIP2 full, batch size 2, 4 decoding workers).

## Searching

Query time is the text model embedding one description, median over 200 queries,
8 threads (`eval/data/bench/time-texts-*.json`). A comparison with 1,000 stored vectors
takes about 0.3 ms for CLIP and about 0.5 ms for SigLIP2.

| Model and precision | Model load | Query time (median) |
|---|---|---|
| CLIP full | 466 ms | 8.3 ms |
| CLIP int8 | 303 ms | 3.9 ms |
| SigLIP2 full | 2,474 ms | 28.5 ms |
| SigLIP2 int8 | 1,208 ms | 14.6 ms |

## Memory

Resident memory (VmRSS) after loading, in MiB, from the timing files.

| Model and precision | Photo model | Text model |
|---|---|---|
| CLIP full | 585 | 377 |
| CLIP int8 | 181 | 139 |
| SigLIP2 full | 618 | 1,326 |
| SigLIP2 int8 | 184 | 433 |

The photo model is needed while indexing. The text model is needed while searching.

## Results against the targets

- **Recall@10 of at least 70%: met.** The chosen setting reaches 94.9%.
- **Query under 100 ms with the model loaded: met.** The chosen setting takes about 15 ms
  per query, median. Loading the text model takes about 1.2 s.
- **Idle memory under 300 MB: missed** while the text model is loaded (433 MiB).
  The plan is to unload the model when idle (issue #16).
- **SigLIP2 indexing speed:** about 5 times slower per photo than CLIP.

## Real run with the default options

Index the 1,000 photos with the defaults (`spotcast photos index`, SigLIP2 full photos)
into a temporary index, then search with `spotcast photos search "a red bus"` (int8
text, the default):

- Indexed: 1,000 new photos, none skipped, 68.1 s.
- Top results: `000000372317.jpg` (0.141), then `000000001584.jpg` (0.139), then
  `000000148508.jpg` (0.138).

The photo we expected first, `000000001584.jpg`, came second. With full-precision text
on the same index it came first (0.148, ahead of 0.146 for `000000452321.jpg`). So the
int8 text model changed the order of the top two. This is one query, not a measure of
accuracy. It is a reason to keep the text precision option in mind.

## Caveats

- COCO is a public set of everyday photos. A personal photo library is different and may
  be easier or harder.
- 1,000 photos is small. A library of tens of thousands will have more look-alikes, so
  recall will drop.
- The queries are caption sentences. Short searches such as "red bus" were tested only
  once, in the real run. They were not measured.
- A search always returns the best matches, even when nothing in the library fits.
- Strict scoring counts a near-match as a miss, so on this photo set the results may be
  more useful than the recall figures suggest.
- The intervals resample queries only. They do not account for which photos happen to
  be in the pool.
- Timing comes from one machine (CPU only). The batch-size sweep used 100 photos and
  two runs per batch size. It was measured at full precision; int8 was not swept.
- The int8 SigLIP2 photo file loses about 22 points. Python's ONNX Runtime gives
  similarly changed vectors from the same file, which points to the published file rather
  than our code. Recall was not measured in Python. Compressing the file ourselves might
  recover some of the loss, but we have not tried.

## How to reproduce

- Photos and captions: `python3 eval/fetch_coco.py` (see `eval/README.md`).
- Everything, accuracy and timing: `eval/run_benchmark.sh`.
- Accuracy only: `eval/run_benchmark.sh --accuracy-only`.
- Batch-size sweep only: `eval/run_benchmark.sh --sweep-only`.
- Results are written to `eval/data/bench/` (git-ignored): `results.md`, `results.json`,
  and the timing files.
- The CLI check: `spotcast photos index <folder> --index <file>`, then
  `spotcast photos search "a red bus" --index <file>`.
