# Pictures found both ways (issue 33)

Measured on 2026-12-23 on a laptop with a Ryzen 7 7435HS and 15 GB of memory, on AC power, nothing else building. Release builds. Branch `33-blended-pictures` (commit 2cee00d), base `bd6550b`.

## Pass marks

| Mark | Result | Met |
|---|---|---|
| Text search (50 queries): recall and MRR tables identical to the base | identical in every table (today, stricter baseline, meaning alone, fused, one-word searches, minimum-score cut-offs) | yes |
| COCO Recall@10 falls by at most 0.3 points | 93.70% without picture text, 93.70% with it (change 0.00) | yes |
| COCO Recall@1 falls by at most 0.5 points | 64.70% and 64.70% (change 0.00) | yes |
| Fallback to the visual order | not needed (the Photos tab order equals the visual order here) | n/a |
| Search time, median and p95, engine warm | without text: median 16.2 ms, p95 20.4 ms (run 3); with text: median 16.1 to 22.0 ms, p95 20.3 to 25.3 ms over three runs | the same within run-to-run noise |

## COCO, 1,000 pictures and captions

- Without picture text: Recall@1 64.70%, @5 88.40%, @10 93.70%.
- Text of all 1,000 pictures read by PP-OCRv6 small in the engine (127 to 137 s, 0 jobs failed). A probe of ten single words (sign, stop, open, exit, bus, no, parking and others) found 31 pictures by their text, with text such as "STOP", "EXIT" and "Public Parking". So the text is in the index.
- With picture text: the same recall, and no file shown twice.
- Pictures found both ways: 0. No caption had all its words in one picture's text, so the blend had nothing to act on in this set. The 10 examples the brief asks for do not exist here.

This measurement does not show whether the blend helps. The blend is tested in unit and engine tests only (`merge.rs`, `search/tests/blend.rs`, `tests/blended_photos.rs` for the measuring itself).

## Not measured

- Engine memory: not measured.
- The nested Hyprland look and its screenshots: not done.
- Screen reader output: read in the code only, not run.
