# Photos in the engine (Phase 3)

Measured on 2026-12-19 with release builds and the real SigLIP2 models, on a laptop with a Ryzen 7 7435HS and 15 GB of memory. The photos and captions are 1,000 public ones from COCO.

## Targets

| Target | Result | Met |
|---|---|---|
| Finds photos as well as Phase 1 (94.9% in the top 10, at most 2 points lower) | 93.7% | yes |
| Photo results in under 200 ms | 18 ms typical, 21 ms at the 95th percentile | yes, once the model is loaded |
| Names and contents do not wait for photos | 0.3 ms and 0.5 ms typical | yes |

**Missed:** the first photo search after a break takes 1.4 to 1.9 s, because the text model has to load. Names and contents appear at once. The launcher can load the model when it opens (`warm_up`).

## Indexing

| | Result |
|---|---|
| Speed, on a quarter of the processor | about 9 photos per second |
| Highest memory, 200 photos | 457 MB |
| Memory after the photo model is unloaded | 40 MB |

## Searching

| | Result |
|---|---|
| In the top 10 without the minimum score | 94.7% |
| In the top 10 with the minimum score of 0.09 | 93.7% |
| Comparing 100,000 made-up vectors, with the database check | 3.6 ms typical, 4.2 ms worst |
| Memory with the text model loaded | 409 MB |
| Memory after it is unloaded | 39 MB |
| `spotcast similar`, 1,000 photos | 0.5 ms typical, 2.7 ms worst |

## Known limits

- 56 of 150 texts that are not about pictures scored high enough to show a photo. Texts that look like file names or code are now left out before that, which was not measured again.
- A very common word across 100,000 files takes 110 ms in contents, and up to 177 ms with a filter. The target is 50 ms. This is for #36.
- How good the similar photos are was measured only for copies.
- An idle engine woke up once in some 10-second windows. The cause is not known.
- The engine cannot run on Windows yet (#38). Its parts are tested there.

The cut-offs are explained in decisions 12 and 13 in `docs/DECISIONS.md`.
