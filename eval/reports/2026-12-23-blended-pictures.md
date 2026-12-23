# Pictures found both ways (issue 33)

Measured on 2026-12-23 on a laptop with a Ryzen 7 7435HS and 15 GB of memory, on AC power, nothing else building, release builds. The base is `bd6550b`. The pictures are 1,000 from COCO val2017, with their text read by PP-OCRv6 small in the engine.

## Result

| Check | Result |
|---|---|
| Text search, 50 queries, against the base | the same in every table |
| 1,000 captions, Recall@1 and Recall@10, without and with picture text | 64.70% and 93.70% both times |
| Files shown twice in one reply | 0 |
| Files shown per short query, before and after the fix below | 15.0 and 1.4 |
| Time of a search, warm, with picture text, four runs | median 15.9 to 22.0 ms, 95th percentile 20.3 to 25.3 ms |
| The same without picture text | median 16.2 ms, 95th percentile 20.4 ms |

**The captions do not test the blend.** Keyword search needs every word of the query, and no caption has all its words in one picture's text: no picture was found both ways. Meaning search was off in the first caption runs, because its model was missing, and on in the last one.

## Short queries

Every word of three or more letters, and every pair of neighbouring words, that is in the captions of 5 to 100 of the pictures, without stop words (`eval/make_caption_words.py`): 943 queries. The right answers are the pictures with that word or pair in any of their captions. Only queries with a picture found both ways are scored.

"Results first" shows the results that look like the query, then the other photos. "By looks" sorts all of them by how well they look.

| | Results first | By looks |
|---|---|---|
| **Before the fix, 195 queries** | | |
| Precision at 5 | 0.427 | 0.430 |
| Precision at 10 | 0.372 | 0.373 |
| Mean reciprocal rank | 0.572 | 0.619 |
| Wrong first, where the other order was right | 35 | 16 |
| **After the fix, 90 queries** | | |
| Precision at 5 | 0.391 | 0.393 |
| Precision at 10 | 0.339 | 0.334 |
| Mean reciprocal rank | 0.558 | 0.589 |
| Wrong first, where the other order was right | 14 | 8 |

Results first met the first pass marks (precision at 5 and at 10 at most 1.0 point lower), but these did not look at the first place. The rule for the second measurement was stricter: keep it only if all three are no lower. It failed, so the Photos tab is ordered by looks.

## Very short text matched anything by meaning

A search for "airplane" listed pictures whose text is "A" or "8037 8037" as "Similar meaning". The defect came with text in pictures (#31, pull request #62). Files found by meaning only, over the 943 queries, by the words of three or more letters in their text:

| Words | Files shown | Right |
|---|---|---|
| 0 | 8,055 | 2% |
| 1 | 4,342 | 2% |
| 2 | 790 | 4% |
| 3 | 195 | 6% |
| 4 | 129 | 13% |
| 5 | 121 | 12% |
| 6 or more | 313 | 5% |

Chance is 1.4%. Text from pictures and scanned pages now needs three such words for meaning search. Keyword search is not changed.

## Limits

- Even with three words or more, most matches by meaning are wrong here. COCO pictures are photos with a few words on signs. Screenshots and documents have more text, and were not measured in this way.
- The captions are not a full list of what is in a picture, so some answers counted as wrong are right.
- The launcher was looked at in a nested session with COCO pictures. That the selection stays on a chosen picture when the last reply moves it is covered by reducer tests only.
- Engine memory was not measured.
