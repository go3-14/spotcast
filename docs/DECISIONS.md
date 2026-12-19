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

**Costs:** one `unsafe` call, the only one in the workspace, with a safety note. It needs the `libc` crate on that target only. Failure is ignored, which costs memory but no correctness.
