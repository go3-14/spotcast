# Decisions

One short entry per major decision. Newer entries replace older ones rather than editing them.

## 1. Photo search comes first

**Decision:** prove photo search by description before building the engine or the launcher.

**Why:** it is the least certain part and the main reason for Spotcast to exist. If quality is poor, it is better to learn that early.

## 2. Linux first, then Windows

**Decision:** finish Linux, then add Windows. Windows builds run in CI from the start.

**Why:** Linux is what the project can be tested on day to day. Building on Windows throughout keeps the code portable.

## 3. SQLite is the only source of truth

**Decision:** files, passages, vectors and jobs all live in one SQLite database. Anything held in memory can be rebuilt from it.

**Why:** separate search indexes can drift apart after a crash. One transaction cannot.

## 4. Keyword search uses SQLite FTS5

**Decision:** use FTS5 rather than tantivy.

**Why:** it updates in the same transaction as the file data. Revisit if it misses the 50 ms target.

## 5. Vectors are scanned directly

**Decision:** store vectors as int8 and compare against all of them, with no approximate index such as HNSW.

**Why:** 100,000 vectors of 384 numbers take about 38 MB. A direct scan is exact and has nothing to rebuild. Revisit if a scan takes more than 30 ms.

## 6. Models run through ONNX Runtime on the CPU

**Decision:** use the `ort` crate, pinned to an exact version, without GPU support for now.

**Why:** it works on ordinary hardware and on both target systems. The version is pinned because `ort` 2 is still a release candidate.

## 7. Photo model: to be decided by measurement

**Candidates:** CLIP ViT-B/32 (MIT) and SigLIP2 B/16 (Apache 2.0).

**Rule set in advance:** SigLIP2 is chosen only if its recall@10 beats CLIP by at least 5 points, because its int8 text model is far larger (283 MB against 64 MB).

**Ruled out:** MobileCLIP2, because its weights use Apple's own licence rather than a standard open-source one.

## 8. The launcher uses Tauri and React

**Decision:** Tauri 2 with React and TypeScript, kept separate from the engine.

**Why:** one interface covers Linux and Windows. Because it is only a client, it can be replaced without touching search.

## 9. MIT licence

**Decision:** release Spotcast under the MIT licence.

**Why:** it is simple and compatible with the candidate photo models.

## 10. Photo model: SigLIP2 with full-precision photos and int8 text

**Decision:** use SigLIP2 B/16 by default, with full-precision photo weights and int8 text weights. CLIP stays available as an option. This settles decision 7. The measurements are in [the photo model report](../eval/reports/2026-12-18-photo-models.md).

**Why:** on 1,000 captioned COCO photos, SigLIP2 with full photos and int8 text finds the captioned photo in the top 10 for 94.9% of queries (95% interval 93.5% to 96.2%). The best CLIP setting reaches 87.3%. The gain of 7.6 points is above the 5 points set in advance. Int8 photos cost SigLIP2 about 22 points, so photos stay at full precision. Int8 text costs it almost nothing, so text uses int8.

**Costs:**

- Speed: indexing takes about 5 times as long per photo as CLIP at each model's fastest batch size (68 ms against 14 ms). Batch size is 2 for SigLIP2 and 16 for CLIP. A 1,000-photo index took 68 s.
- Memory: the text model takes about 433 MiB once loaded. The idle-memory target of 300 MB is missed until the model is unloaded when idle (issue #16).
- Model files: 371.8 MB for the full photo model and 283.4 MB for the int8 text model, which is 655 MB. The tokenizer adds 34.4 MB, so the total is about 690 MB. Sizes come from `crates/spotcast-models/src/catalog.rs`.

## 11. Freed memory goes back to the system, on glibc

**Decision:** on Linux with glibc, `spotcastd` sets the malloc mmap threshold to 128 KiB at startup, before any thread starts (`spotcast_platform::memory::return_freed_memory_to_system`). Other systems are left alone.

**Why:** glibc raises its mmap threshold each time a large block is freed. After the first model load, the model's weight buffers were served from the heap and stayed there after unloading, so the engine kept about 500 MB it no longer used. Fixing the threshold makes large blocks use `mmap` again, which returns them on free.

**Numbers**, real SigLIP2 model, 200 public COCO photos, release build:

- Before: peak 706 MB, 531 MB after unloading, 9.19 photos per second.
- After: peak 457 MB, 40 MB after unloading, 9.11 photos per second.

The real-model test asserts under 150 MB after unloading on Linux with glibc.

**Small blocks:** loading the tokenizer makes many small allocations, which the threshold does not cover. After the text model was unloaded, 217 MB stayed. So after either model is unloaded, the engine also calls `malloc_trim` (`trim_heap`), which brings that down to about 40 MB, the same as before loading.

**Costs:** two `unsafe` calls, the only ones in the workspace, each with a safety note. It needs the `libc` crate on that target only. Failure is ignored, which costs memory but no correctness.

**Rejected, 2026-12-23:** a 4 MiB mmap threshold with a 64 MiB trim threshold was measured and rejected, because the OCR reader ran in 31 s instead of 44 s for 20 pictures, but photo search peaked at 846 MiB instead of 612 MiB, and the photo model and the OCR reader kept 26 to 39 MB more after unloading (the measurements are in [the OCR report](../eval/reports/2026-12-22-ocr.md#speed-in-the-engine-measured-after-the-choice)).

## 12. Photos need a score of 0.09

**Decision:** a photo is shown only if its cosine score for the query is at least 0.09 (`MIN_PHOTO_SCORE` in the engine's `search.rs`), and at most 24 photos are shown. Text that is clearly not a description (a file name, a path, an option, an identifier, no letters, under 3 characters) does not search photos at all.

**Why:** SigLIP2 gives a score for any text, so without a cut-off every search would show 24 photos. The scores were measured with the real models (full photos, int8 text) on the 1,000 public COCO photos with their captions, 62 short descriptions that occur in COCO, 150 texts that are not about pictures, and 40 descriptions of things that are not in COCO.

| Cut-off | Correct caption photos kept (of 1,000) | Short descriptions with a photo (of 62) | Non-picture texts with a photo (of 150) | Photos shown for a non-picture text | Photos shown for a not-in-COCO text |
|---|---|---|---|---|---|
| 0.00 | 1000 | 62 | 150 | 24.00 | 24.00 |
| 0.08 | 991 | 62 | 118 | 6.45 | 1.40 |
| 0.09 | 980 | 62 | 56 | 1.75 | 0.47 |
| 0.10 | 960 | 60 | 26 | 0.42 | 0.10 |
| 0.12 | 866 | 51 | 2 | 0.05 | 0.00 |

At 0.09, 98% of the correct photos and every short description are kept, and the photos shown for non-picture text fall from 24 to fewer than 2 on average. The text rule above removes most of the remaining ones, because file names and identifiers were the highest-scoring non-picture texts.

**Costs:** about 2% of the correct photos for long captions score under 0.09 and are not shown. 56 of 150 non-picture texts, mostly plain words and phrases, can still show a photo. The scores were measured with unrounded vectors. Stored 8-bit vectors move a score by at most 0.005.

## 13. Similar photos need a score of 0.70

**Decision:** `spotcast similar` shows photos whose stored vector has a cosine of at least 0.70 with the starting photo (`MIN_SIMILAR_SCORE` in the engine's `similar.rs`), at most 24.

**Why:** without a cut-off every photo gets 24 results, however unrelated. Measured with the real model on 1,000 public COCO photos, plus 20 half-size and 20 cropped copies:

| Cut-off | Photos with any result (of 1,000) | Photos shown on average |
|---|---|---|
| none | 1000 | 24.00 |
| 0.60 | 999 | 23.39 |
| 0.65 | 989 | 20.31 |
| 0.70 | 939 | 13.27 |
| 0.75 | 755 | 7.09 |
| 0.80 | 491 | 3.24 |

The lowest score of a resized or cropped copy was 0.88, so copies are far above the cut-off.

**Costs:** the counts say how many photos are shown, not how good they are. That was not measured, so the value may change once people have used it.

## 14. PDF text is read by a child process

**Decision:** pdfium, the C++ library that reads PDFs, runs only in a child process. The engine starts its own program as `spotcastd --read-pdf LIBRARY` for each PDF, sends the path on stdin, reads one JSON line per page, and kills the child after 120 seconds or when it prints too much. The library is the pinned build `chromium/8179` of bblanchon/pdfium-binaries, downloaded only by `spotcast documents setup` and checked by size and SHA-256 before use. The Rust side uses `pdfium-render` 0.9.8 with its safe API, so this crate has no `unsafe` of its own.

**Why:** a PDF can be hostile, and a memory error in C++ code would stop the whole engine, taking every other search and index job with it. In a child a crash or a hang costs one file. Reading a 200-page text PDF takes about 0.3 s in the child (debug build, measured on the development laptop), and only that child loads the library.

**Costs:** each PDF starts a process, so many small PDFs cost more than one large one. The library is about 8 MB, and the download about 4 MB. A hyphenated word split over a line end is joined even when the hyphen was real (a compound such as "well-known" becomes "wellknown" if split there). Peak memory of the child was about 18 MB for that 200-page file. Scanned pages are only listed, not read: OCR is a later issue.

## 15. Text search model: all-MiniLM-L6-v2 at int8

**Decision:** embed passages and queries with all-MiniLM-L6-v2 at int8 (`model_int8.onnx`, 23 MB, plus a 0.7 MB tokenizer). The choice follows a rule fixed before measuring: int8 unless it loses more than 2 points of English score; models within 2 points of the best are equal; multilingual-e5-small wins among equals only if it does at least 20 passages per second and peaks under 400 MiB, otherwise the fastest equal model wins. The measurements are in [the text model report](../eval/reports/2026-12-22-text-models.md).

**Why:** on the three English sets (SciFact, NFCorpus, XQuAD-en, sampled from the public data) the English score was 0.681 for MiniLM int8, 0.694 for bge-small int8 and 0.676 for e5-small int8. All three are within 2 points, so they are equal. multilingual-e5-small passes the speed test (38.5 passages per second at 4 threads) but peaks at 614 MiB, above the 400 MiB limit. MiniLM int8 is the fastest of the equals at 89 passages per second, with a peak of 202 MiB.

**Costs:** MiniLM is English only. On the Hindi and Chinese XQuAD sets it scores 0.05 and 0.25, against about 0.94 for e5. Passages are cut at 256 tokens, which cuts most long SciFact and NFCorpus abstracts. Int8 vectors depend a little on batch composition (lowest cosine 0.993 against the same passage embedded alone). Timings were measured on a loaded laptop, so they are noisy. The e5 scores would matter if other languages became a requirement, and the rule would need to be revisited then.

## 16. One list by rank fusion, and passages need a score of 0.30

**Decision:** good name matches (exact, start, word start, contains) stay on top. Keyword hits, meaning hits and weak name matches are fused by reciprocal rank fusion, score = sum of 1/(60 + rank). Keyword and meaning ranks start at 1; the ranks of the weak names continue after the keyword hits. A passage counts for meaning search only if its cosine score is at least 0.30 (`MIN_MEANING_SCORE`), and at most 20 files are found by meaning.

**Why ranks:** a bm25 score, a fuzzy name score and a cosine score cannot be compared, and ranks can. The constant 60 is the common one; with it, a file that two lists agree on beats the first file of one list. Good name matches are not fused, so that typing a file's name always gives that file first.

**Why weak names follow keywords:** at first every list started at rank 1. This was changed after the first run on the test queries, because it is wrong for ordinary one-word searches, which those queries do not contain: a folder called `invoices` full of other files took every second place among the files that have the word "invoice". On 30 one-word searches (words in 5 to 50 documents) the share of the first 10 results with the word was 0.90 before meaning search, 0.65 with the first rule and 0.85 with this one. Both rules give the same results on the 50 test queries.

**Why 0.30:** the model gives a score for any text. The rule was fixed before measuring: the highest cut-off, in steps of 0.05, that keeps at least 95% of the correct hits that were in the top 10 without one. It was measured on 1,455 XQuAD-en and SciFact questions that are not among the test queries (19 of them are never searched by meaning), and 50 texts that have nothing to do with the documents (`eval/unrelated_queries.txt`).

| Cut-off | Correct hits kept (of 1,415) | Unrelated texts with a file (of 50) | Files shown for an unrelated text |
|---|---|---|---|
| 0.00 | 100% | 50 | 20.00 |
| 0.20 | 99.9% | 46 | 5.74 |
| 0.25 | 99.4% | 27 | 1.38 |
| 0.30 | 98.1% | 10 | 0.30 |
| 0.35 | 94.98% | 3 | 0.06 |
| 0.40 | 91.4% | 1 | 0.02 |

**Costs:** for a one-word search, files found only by meaning take some places of files that have the word (24 of 300 first places in that check). 0.35 misses the 95% rule by one hit and would show fewer unrelated files. At 0.30, 10 of 50 unrelated texts still show a file. It is labelled "Similar meaning", but it can stand among keyword hits. The measurement is on short English articles and abstracts; a person's own files may score differently. On the 50 test queries the fused list has Recall@10 0.94, against 0.24 for names and keywords that need every word, and 0.92 for a keyword search that needs any word. The last has the higher mean reciprocal rank (0.91 against 0.87): see [the report](../eval/reports/2026-12-22-combined-search.md).


## 17. Text in pictures: PP-OCRv6 small, read with ONNX Runtime

**Decision:** read text in screenshots, scans and photos with PP-OCRv6 small (`ppocrv6-small/v1`): a text detector and a recogniser from PaddlePaddle's ONNX exports, 31 MB in all, run through ONNX Runtime with 4 threads. The runner is in `crates/spotcast-models`, with no new crates. ONNX Runtime's CPU memory arena is off for these sessions. The choice follows a rule fixed before measuring: both ONNX models qualify under a 500 MiB peak and a 3 s screenshot median; small wins unless tiny is within 3 points; Tesseract must beat the chosen model by more than 5 points. The measurements are in [the OCR report](../eval/reports/2026-12-22-ocr.md).

**Why:** on rendered screenshots, scans and TextOCR photos, small scored 0.866 (mean F1), tiny 0.829 and Tesseract 5 0.666. Small is 3.7 points above tiny, more than the 3-point margin. Tesseract is 20 points below small and would need a second set of native libraries built and shipped on Windows. Small's peak is 487 MiB, under the limit; its screenshot median is 1.4 s.

**Costs:** the peak of 487 MiB is 13 MiB under the limit, so a larger picture or a different machine could push it over. In the engine the reader is slower than in the benchmark, because of the 128 KiB mmap threshold of decision 11: 56 s against 31 s for 15 screens, with the arena off. Keeping the arena on and shrinking it after each run was faster (about 31 s) but peaked above 500 MiB on the scans, so the arena stays off. (2026-12-23, see [the OCR report](../eval/reports/2026-12-22-ocr.md#speed-in-the-engine-measured-after-the-choice).) Without the arena the resident size stays between 79 and 149 MiB over 200 pictures of varied size, but with the arena it grew to 459 MiB on screenshots, which is why it is off. Photo text is hard for every engine: the photo F1 is 0.60 at best, and the photo ground truth includes illegible annotations. The sets are rendered and English only, and the timings were measured on a loaded laptop. Lines wider than 3200 px after scaling are squeezed, not split, and this was not measured.

## 18. A picture found both ways is one result, ranked by both

**Decision:** a picture found by its text (name, contents or meaning) that also looks like the query is in the results, once, with its look as `score` and its other reasons in `also`. Its visual rank is a fourth list in the rank fusion (only for pictures another list found). A picture that only looks like the query stays a photo, and no picture is both a result and a photo. Good name matches keep their places.

**Why:** a picture that matched two ways was shown twice. Ranking it by both ways puts it where the user will look first, and no other result moves.

**The Photos tab is ordered by looks alone.** At first it showed the results that look like the query, then the other photos. On short queries that put wrong pictures first more often than it helped, so the rule fixed before the last measurement (keep it only if precision at 5, precision at 10 and mean reciprocal rank are all no lower) failed:

| 90 short queries with a picture found both ways | Results first | By looks |
|---|---|---|
| Precision at 5 | 0.391 | 0.393 |
| Precision at 10 | 0.339 | 0.334 |
| Mean reciprocal rank | 0.558 | 0.589 |

**Text in pictures needs three words for meaning search.** Text such as "A" or "8037 8037" matched any query by meaning. This came with text in pictures (#31, pull request #62) and was found here. Over 943 short queries on 1,000 COCO pictures, files whose text has 0 or 1 words of three or more letters were right 2% of the time, with 2 words 4%, 3 words 6% and 4 words 13%; chance is 1.4%. Such text now gets passages only from three words up, and migration 0008 cuts existing ones again. A search showed 15.0 files on average before and 1.4 after. Keyword search is not changed: "STOP" is found by its word.

The 50 text queries give the same tables as before the blend. See [the report](../eval/reports/2026-12-23-blended-pictures.md).

**Costs:** with three words, a match by meaning is still wrong most of the time. A picture with one or two words is not found by a synonym of them. `also` is only filled when the picture also looks like the query. Other two-way pictures (for example a picture found by its name and its text, without the look) carry no `also`.

## 19. A damaged database is made again, and checked only after an unclean end

**Decision.** A marker file says whether the last run ended cleanly. Only after one that did not is the database checked. A damaged database is replaced by a new one that keeps the folders, settings and usage that can still be read; the index is built again by the normal scan. The damaged file is removed once the new one is in use, since it holds the text of the user's files; it is kept only while chosen folders are lost.

**Why.** The index can be made again from the files; the chosen folders, settings and usage cannot. Before this, a damaged database stopped the engine from starting for ever. Checking at every start would slow the common one down for a rare fault.

**Costs.** Damage that happens while the engine is not running, after a clean stop, is found only when SQLite meets it. Recovering parts of a damaged index was not attempted: building it again is simpler and cannot keep wrong results, at the price of reading every file again. If the list of tables itself is destroyed, the chosen folders are lost and `status` says so.

## 20. Hostile files are refused by limits, and no reader blocks

**Decision:** every reader of a file has a limit on its time, memory and unpacked size (the table in "Broken and hostile files" in `docs/ENGINE.md`). A file over a limit is refused, and its old text is removed, as for a damaged file. Named pipes, sockets and devices are never read: the file is opened without blocking, and the opened file must be regular. A PDF child makes itself not dumpable and caps its own address space at 1 GiB before it loads the library, so that a crash writes no core dump of the file's contents. The picture reader refuses a JPEG whose scans times pixels is over 8 x 10^9, and a progressive JPEG over 100 megapixels.

**Why:** a file can be made to take forever (a named pipe opened for reading waits for a writer), to fill memory (a stream that unpacks to gigabytes, a picture that claims 16,000 pixels a side), or to take minutes (a progressive JPEG with thousands of scans). Measured on the development laptop, a progressive 200 megapixel JPEG peaked at 1.2 GB, so these limits sit between ordinary photos and those files. A 200 megapixel baseline JPEG still works and peaks at 0.63 GB. A progressive 4 megapixel JPEG with 300 scans decoded in 0.13 s.

**Costs:** a progressive JPEG over 100 megapixels is not decoded, so its pictures are not searched. A picture over 256 MB of file, or over 640 MB decoded with its 8-bit copy, is refused; a 16-bit picture is refused when its copy would not fit (about 74 megapixels for RGB16). A quarter-turned picture whose copy would not fit is decoded at half size, so its text and search are made from fewer pixels; the stored size is still the original's. The PDF memory cap and the core-dump rule are Linux-only until #38. Picture decoding still runs inside the engine, so a decoder that panics is caught but a decoder that crashes takes the engine down. Picture decode errors still carry the file's path in their text, though the engine does not show them.

## 21. The index can have a size limit, and held work waits without being lost

**Decision:** the user may set `max_index_mb`, at least 100 MB, with no limit by default. Size is the space in use, (`page_count` - `freelist_count`) * `page_size`, not the file length, because the file does not shrink when rows go. At the limit, every job that adds data is held: it stays queued, is counted as blocked and never as failed, and no time left is given. Names still go in, and nothing is deleted to make room. Held work resumes when the limit is raised or removed, or when the size is under 95 % of the limit. The size is checked before a batch is claimed, not inside it, so one batch may pass the limit by its own size.

**Why:** a user with a small disk needs a bound on the index that does not cost the names. Deleting rows to get under the limit would throw away work the user asked for, and a file that keeps the limit reached for ever would hold the index full after the rows are gone. The 95 % step keeps the work from switching on and off at every file. Checking the size costs three pragmas, so it is done once a batch, where a batch is already much more work.

## 22. Linux packages: an AppImage and an AUR package, tested in clean containers

**Decision:** Linux gets two packages. The AppImage is one file for most distributions. `packaging/appimage/build.sh` builds it on Ubuntu 24.04, so it runs on older systems too. The AUR package builds from the source archive of the release tag. `.github/workflows/release.yml` builds both and tests them: a new user with an empty home runs `packaging/smoke.sh`. A tag makes a draft release only. A person publishes it.

**Why:** a file built on Ubuntu 24.04 needs an older glibc than one built on Arch, so it runs on more systems. A clean container shows what a user will see: no build tools, no files left by the build.

**How the AppImage runs:** `AppRun` picks the program by the first word, or by the name of the link, and starts it with `exec`. It changes no environment variable. The AppImage ships no libraries: the launcher uses the system's WebKitGTK, and `AppRun` says so when it is missing. Programs that Spotcast starts from inside an AppImage lose the variables that the AppImage runtime sets. A service runs the AppImage file itself, never the temporary folder that the AppImage unpacks to.

**Costs:** the AppImage does not contain WebKitGTK, GTK or libsoup, so the launcher needs them on the system. Ubuntu 22.04 and Debian 12 are too old for the AppImage, which needs glibc 2.39. The AppImage needs glibc 2.39 or newer. CI can test the engine and the command line in a container, but not the launcher window: that needs a desktop, and is checked by hand. Tools are pinned by version and checksum, so each update needs a new check.
