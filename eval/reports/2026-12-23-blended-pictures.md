# Pictures found both ways (issue 33)

Measured on 2026-12-23 on a laptop with a Ryzen 7 7435HS and 15 GB of memory, on AC power, nothing else building. Release builds. Branch `33-blended-pictures`, base `bd6550b`.

## Pass marks

| Mark | Result | Met |
|---|---|---|
| Text search (50 queries): recall and MRR tables identical to the base | identical in every table | yes |
| Caption run, COCO Recall@10 falls by at most 0.3 points | 93.70% without picture text, 93.70% with (change 0.00). This run found no picture both ways, so it does not test the blend | yes, but not a test of the blend |
| Caption run, COCO Recall@1 falls by at most 0.5 points | 64.70% and 64.70% | yes, same caveat |
| Word and pair queries: Photos tab precision@5 at most 1.0 point below the visual order | tab 42.67%, visual 42.97% (0.30 points below) | yes |
| Word and pair queries: precision@10 at most 1.0 point below | tab 37.18%, visual 37.28% (0.10 points below) | yes |
| Search time, warm, median and p95 | without text 16.2 ms and 20.4 ms; with text 15.9 to 22.0 ms median, 20.3 to 25.3 ms p95 over four runs | same within run-to-run noise |

## Word and pair queries (the blend is exercised here)

Queries: every word of 3 or more letters, and every pair of neighbouring words, in the captions of 5 to 100 of the 1,000 COCO pictures, without stop words (`eval/make_caption_words.py`). 943 queries, under the cap of 1,500, so none were dropped. Right answers: the pictures with that word or pair in any of their captions.

- 195 of the 943 queries have at least one picture found both ways. Only these are scored. They have 300 picture hits in total.
- Precision@5: Photos tab 0.4267, visual order 0.4297.
- Precision@10: Photos tab 0.3718, visual order 0.3728.
- MRR: Photos tab 0.5721, visual order 0.6186. This is worse for the tab order, by 4.6 points. The pass marks do not cover MRR, so the tab order was kept as the brief says. The reason is that a picture found by its text often has a lower place among the right answers than the visual order gives it.
- First place: 35 queries had a wrong picture first in the tab order and a right one first in the visual order; 16 the other way round.
- Ten examples: five good (`000000452122.jpg` "airplane" with text "IABs ANA"; `000000495054.jpg` "airplane" with "virgin atlantic"; `000000462629.jpg` "appliances" with "WHIRLPOOL"; `000000575500.jpg` "banana" with "Camama"; `000000499031.jpg` "bananas" with "CHIQUITA") and five bad (`000000334483.jpg` "adults" with "UIMEN"; `000000335328.jpg` "adults" with "A"; `000000323202.jpg` "after" with "ate"; `000000270244.jpg` "animal" with "Y"; `000000579893.jpg` "area" with "Village"). Most bad examples are short or noisy OCR text matched to a common word.

Meaning search: in the earlier runs the all-minilm-l6-v2 folder was not in the links folder, so meaning search was off. In this run it was linked and its status was `ready`, with 0 waiting. This run covers both the caption run and the word run.

## Caption run (1,000 captions)

- Without picture text: Recall@1 64.70%, @5 88.40%, @10 93.70%.
- With the text of all 1,000 pictures read by PP-OCRv6 small (about 125 s, no failed jobs): the same recall, and no picture found both ways. Single words do find pictures by their text (the earlier probe found 31 pictures for ten words), so the text is indexed. The captions are long and need every word in one picture's text, so they do not exercise the blend.

## Not measured

- Engine memory.
- Memory and timing of the nested launcher (not part of the pass marks).

## Nested Hyprland check (COCO pictures only)

Nested Hyprland 0.56 in its own runtime folder (`/tmp/ovx`), `WAYLAND_DISPLAY=/run/user/1000/wayland-1`, own engine data folder and sockets, not the real desktop. The engine indexed the 1,000 COCO pictures and read their text.

Screenshots (git-ignored, under the worktree):
- All view, "airplane": `eval/data/ui/all.png`. The picture found both ways (`000000452122.jpg`, "Similar meaning, looks like it") is listed once in Files.
- Files view with a preview: `eval/data/ui/files.png` (the picture found both ways, labelled, with its look).
- Photos view grid, and the selection after Right, Right, Down: `eval/data/ui/photos-grid.png` and `eval/data/ui/photos-selected.png`.
- Files view, "stop", with the preview of a picture found by its text (label and marked snippet "STOP"): `eval/data/ui/stop-files-1.png` and `eval/data/ui/stop-files-2.png`.

Keyboard: after one Down press the selection moved to the next row, so the arrow keys continue from the selected row. I did not confirm that selection stays on the same picture when the final reply reorders the list: the screenshots do not show the row selected before the reorder. The vitest case covers that behaviour; the nested run does not confirm it.

Not done: the screenshot of the All view with "bananas" shows the CHIQUITA picture labelled by meaning and look only, because its text does not contain the word. Backspace did not reach the box in this nested session, so the query was reset with Escape and `spotcast toggle`.
