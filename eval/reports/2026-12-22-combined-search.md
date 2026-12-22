# Combined search: names, keywords and meaning in one list

## Set-up

- **Corpus:** 2,240 text files: the 240 XQuAD-en paragraphs and the 2,000 abstracts of the SciFact sample (`eval/make_search_set.py`). File names are made from titles.
- **Test queries (50):** 20 XQuAD-en questions, 15 SciFact claims, and 15 made by rule: 5 exact file names, 5 file names without the extension with one typing error, 5 pairs of words that only one document has. Picked with a fixed seed and committed (`eval/search_queries.json`) before anything was measured.
- **Runner:** `eval/run_search_eval.sh`, through `search::run` with all-MiniLM-L6-v2 at int8, no filters, no applications, no photos, no usage, limit 200 as in the launcher. Release build.
- **Recall@10:** the share of a query's right files among the first 10, averaged over queries. **MRR@10:** 1 / rank of the first right file, 0 if it is not in the first 10.
- **Minimum score:** 0.30, chosen on other queries (decision 16 in `docs/DECISIONS.md`).

## Results

Recall@10 (MRR@10):

| Class | Queries | Today: every word | Stricter: any word | Meaning alone | Fused |
|---|---|---|---|---|---|
| xquad | 20 | 0.000 (0.000) | 1.000 (0.975) | 0.950 (0.825) | 0.950 (0.825) |
| scifact | 15 | 0.067 (0.067) | 0.800 (0.800) | 0.933 (0.850) | 0.933 (0.850) |
| exact_name | 5 | 1.000 (1.000) | 1.000 (1.000) | 0.000 (0.000) | 1.000 (1.000) |
| typo_name | 5 | 0.200 (0.200) | 0.800 (0.800) | 0.800 (0.800) | 0.800 (0.800) |
| rare_words | 5 | 1.000 (1.000) | 1.000 (1.000) | 0.600 (0.500) | 1.000 (1.000) |
| **total** | 50 | **0.240 (0.240)** | **0.920 (0.910)** | **0.800 (0.715)** | **0.940 (0.865)** |

**Acceptance** (fused Recall@10 at least 0.85 and above today's, every exact file name first): met.

## The ranking rule was changed after the first run

At first, keyword, meaning and weak name lists all started at rank 1. A review found this wrong for ordinary one-word searches, which the 50 queries do not contain: with no meaning hits, weak name matches took turns with keyword hits, so a folder with a name like the word put unrelated files at every second place. Now the ranks of the weak names continue after the keyword hits. The test queries, the cut-off and the acceptance rule were not changed.

The 50 queries were run again. **Both runs gave the same Recall@10 and MRR@10 in every class** (fused total 0.940 and 0.865); the table above holds for both.

## One-word searches

A check made after the change, not part of acceptance: 30 words picked by seed from those in 5 to 50 documents (`eval/make_search_set.py`). A result has the word if its text has it or a longer word that starts with it, as keyword search counts. All with the text model loaded, so meaning hits are included.

| | Share of the first 10 with the word | Files with the word in the first 10 (mean) |
|---|---|---|
| Before meaning search | 0.902 | 8.83 |
| First rule (all ranks from 1) | 0.647 | 6.30 |
| New rule | 0.847 | 8.30 |

With the new rule, meaning still costs something: over the 30 words, 24 of the first-10 places went to files that the old search did not list at all, and 16 fewer files with the word were in the first 10 (0.5 per search). Nothing was tuned on this.

## Reading the numbers

- **The comparison with today is easy to win.** Today's keyword search needs every word in one section, so it finds almost nothing for a whole question or claim. "Today" was measured with the code before this change.
- **The stricter baseline is close.** It is the same list with the words joined by OR, made for this evaluation only. Its Recall@10 is 0.02 lower than the fused list, which is one query, and its MRR is 0.045 higher. On these sets the questions repeat many words of their paragraph, which favours it. So these numbers do not show that meaning search is better than a good any-word keyword search; they show that it is far better than what Spotcast had. An any-word tier for keywords is worth trying.
- **Meaning alone cannot find file names.** The 5 exact names end in `.txt`, so they are never searched by meaning. It finds 3 of 5 rare word pairs. The other lists cover both.
- **Typing errors.** Today the spelling tier finds only 1 of 5 of these long names. Meaning finds 4. The one that stays lost has its error in the first word of a short title that many files share.
- **Text that looks like code is not searched by meaning**, by the rule shared with photos: a sentence with `U.S` or `0.5` in it is skipped. 19 of the 1,455 development queries are.
- **The launcher does not move rows.** On a cold start the meaning hits are added below the rows already shown, so there they are not in fused order.

## Time per search

| | p50 | p95 |
|---|---|---|
| Before (names and keywords) | 0.9 ms | 1.3 ms |
| After, text model loaded | 2.8 to 3.1 ms | 4.2 to 4.4 ms |

First search with the model not loaded: names and contents after 5 to 8 ms, the fused list after 84 to 127 ms (model and vectors loaded, file cache warm, three runs).

Over the 50 queries, three passes, each query embedded anew. Laptop with a Ryzen 7 7435HS (16 threads). The times before were measured with the same runner on the code before the change. The load average was about 1 to 4 during the runs after it.

## Memory

The release build of `spotcastd`, its own empty data folder, the 2,240 files indexed, only the text model installed, then started again. Resident memory (`VmRSS`), one run:

| State | Memory |
|---|---|
| Idle, nothing loaded | 20 MB |
| After `warm_up` (query model loaded) | 71 MB |
| After two searches (passage vectors in memory too) | 76 MB |

Memory after the 10-minute unload was not measured.
