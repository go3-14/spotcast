# Text models: MiniLM-L6 at int8 is the choice

## The question

Which small text model should Spotcast use to embed passages and queries for text search: all-MiniLM-L6-v2,
bge-small-en-v1.5 or multilingual-e5-small? And at which precision, full or int8?

## The answer

Use all-MiniLM-L6-v2 at int8. The rule was fixed before measuring (see below). Multilingual-e5-small was
within 2 points of the best English score, but its int8 peak memory was 614 MiB, above the 400 MiB limit, so
the rule picks the fastest of the equal models.

## The rule

Set before any number was measured.

1. Only int8 is considered, unless int8 loses more than 2 points of English score against full precision of the
   same model. English score = mean nDCG@10 over SciFact, NFCorpus and XQuAD-en.
2. Best = the highest English score. Models within 2 points of it are equal.
3. Among the equals, multilingual-e5-small wins if it does at least 20 passages per second at 4 threads and its
   peak memory is under 400 MiB.
4. Otherwise, the fastest of the equals wins.

Speed is the best throughput over batch sizes 1, 4, 8 and 16. Peak memory is the process high-water mark (VmHWM,
in MiB) after a timing run that loads the model and embeds passages.

## Method

- Models: `Xenova` ONNX conversions, pinned to commits in `crates/spotcast-models/src/catalog.rs`. Full precision
  is `model.onnx`, int8 is `model_int8.onnx` (dynamic quantisation).
- Prefixes: MiniLM none; bge-small adds "Represent this sentence for searching relevant passages: " to queries
  only; e5 adds "query: " and "passage: ". Pooling: mean for MiniLM and e5, first token for bge.
- Passages: title and text joined with a space, cut at 256 content tokens for every model. The cut keeps whole words.
- Data (`eval/fetch_text_sets.py`): SciFact and NFCorpus test splits, a fixed sample of at most 300 queries and
  2,000 documents (seed 20261222). XQuAD (English, German, Spanish, Hindi, Chinese): every question is a query,
  every paragraph (240 per language) is a document.
- Metrics: nDCG@10 with linear gains, Recall@10. The English interval is a 95% percentile bootstrap over queries,
  2,000 resamples, fixed seed.
- Timing: 4 threads, 64 SciFact passages, median of 3 runs per batch size. Query latency over the first 200
  SciFact queries.
- Load: each timing run started when the 1-minute load average was under 3 (the 5- and 15-minute averages were
  3.3 to 4.1 during the runs, because other builds were running). The timings are therefore noisy. Quality
  numbers are not affected by load.

## Quality

| Model | Precision | SciFact | NFCorpus | XQuAD-en | English mean (95% interval) | de | es | hi | zh |
|---|---|---|---|---|---|---|---|---|---|
| MiniLM-L6 | full | 0.7479 | 0.3571 | 0.9418 | 0.6822 (0.6602 to 0.7037) | 0.6765 | 0.6030 | 0.0456 | 0.2517 |
| MiniLM-L6 | int8 | 0.7489 | 0.3569 | 0.9374 | **0.6811** (0.6596 to 0.7021) | 0.6700 | 0.6040 | 0.0474 | 0.2466 |
| bge-small | full | 0.7766 | 0.3756 | 0.9489 | 0.7004 (0.6785 to 0.7216) | 0.7109 | 0.7762 | 0.0966 | 0.3441 |
| bge-small | int8 | 0.7609 | 0.3682 | 0.9530 | **0.6940** (0.6722 to 0.7161) | 0.6800 | 0.7558 | 0.0890 | 0.2753 |
| e5-small | full | 0.7433 | 0.3425 | 0.9662 | 0.6840 (0.6620 to 0.7053) | 0.9495 | 0.9546 | 0.9509 | 0.9444 |
| e5-small | int8 | 0.7318 | 0.3376 | 0.9587 | **0.6760** (0.6542 to 0.6974) | 0.9401 | 0.9502 | 0.9375 | 0.9391 |

Recall@10 (English mean): MiniLM 0.6908 int8, bge-small 0.6918 int8, e5-small 0.6792 int8.

Int8 against full precision of the same model, English mean: MiniLM -0.0011, bge-small -0.0064, e5-small -0.0080.
All are within 2 points, so int8 is the candidate for each model.

## Speed and memory (4 threads, int8 unless stated)

| Model | Precision | Load ms | RSS after load MiB | Peak MiB | Passages/s at batch 1 / 4 / 8 / 16 | Best | Query p50 / p95 ms |
|---|---|---|---|---|---|---|---|
| MiniLM-L6 | int8 | 103 | 67 | 202 | 89.3 / 64.3 / 60.1 / 57.5 | 89.3 | 1.5 / 2.3 |
| bge-small | int8 | 130 | 87 | 300 | 41.2 / 31.4 / 29.6 / 29.0 | 41.2 | 4.2 / 5.9 |
| e5-small | int8 | 639 | 416 | 614 | 38.5 / 30.6 / 29.7 / 28.7 | 38.5 | 4.1 / 6.0 |
| MiniLM-L6 | full | 173 | 164 | 292 | 58.3 / 45.8 / 43.1 / 39.8 | 58.3 | 2.8 / 4.0 |
| bge-small | full | 266 | 219 | 347 | 29.3 / 23.0 / 21.7 / 19.9 | 29.3 | 6.5 / 9.1 |
| e5-small | full | 1179 | 776 | 1094 | 28.4 / 22.8 / 21.6 / 19.7 | 28.4 | 6.4 / 8.8 |

## Batch effect of int8

Each of the first 64 SciFact passages was embedded alone, then in batches of 16 with mixed lengths. Cosine between
the two vectors:

| Model | Precision | Lowest | Mean |
|---|---|---|---|
| MiniLM-L6 | int8 | 0.9931 | 0.9957 |
| bge-small | int8 | 0.9962 | 0.9979 |
| e5-small | int8 | 0.9969 | 0.9981 |
| all three | full | 0.99999 or higher | 1.0000 |

So int8 vectors depend on batch composition. The effect is small but not zero, which matters for ranking close scores.

## Result

- English score: bge-small int8 is the best at 0.6940.
- Equal within 2 points: MiniLM-L6 int8 (0.6811), e5-small int8 (0.6760), bge-small int8.
- multilingual-e5-small passes the speed test (38.5 passages per second) but fails the memory test (614 MiB peak against
  400 MiB), so the rule does not pick it.
- Fastest of the equals: MiniLM-L6 int8 at 89.3 passages per second.

**Choice: all-MiniLM-L6-v2 at int8.**

The rule is applied as written and it is not clearly wrong. The cost is that MiniLM is English only: on the Hindi and
Chinese sets it scores 0.05 and 0.25, against 0.95 and 0.94 for e5. Spotcast's product choice depends on whether other
languages matter. Spotcast accepts this for now: documents in other languages are still found by their words.

## In the engine

Measured in a release build with the real all-MiniLM-L6-v2 model (int8), in one process running the text and embed jobs of the queue. The folder was 300 scientific abstracts (title and text) sampled from the SciFact set with a fixed seed. The time is the queue only, not the scan, and it includes one model load.

| Measure | Value |
|---|---|
| Text files | 300 |
| Passages | 574 |
| Queue time | 5.5 s |
| Files per second | 54.3 |
| Passages per second | 103.9 |
| Peak RSS during the queue | 79 MB |
| RSS after the model is unloaded | 37 MB |

The peak is the high-water mark of the test process, not of the `spotcastd` daemon, so the daemon's own peak was not measured.

## Caveats

- The sets are public. They are not a person's own files, and the sample of 2,000 documents is smaller than the full
  corpora. Scores on a sampled corpus are higher than full-corpus scores would be, so these numbers are not comparable with
  published full-corpus results.
- Long documents are cut. 1,449 of 2,000 SciFact passages and 1,568 of 2,000 NFCorpus passages were cut at 256 tokens, so
  the English scores here understate what a full-length passage would give.
- The timings are noisy: the 5- and 15-minute load averages were 3.3 to 4.1 during the runs.
- The e5 tokenizer was not checked against an independent tokenizer, because none is installed and installing one was
  not allowed. Its scores are high in all five languages (chance is about 0.004), which argues against a broken
  tokenizer, but this is not proof.
- The `unigram` feature of the tokenizers crate is on only so that this benchmark can run e5. It adds the crate
  `dary_heap`, and can be removed if e5 is dropped from the comparison.

## How to reproduce

    python3 eval/fetch_text_sets.py
    eval/run_text_benchmark.sh

The script downloads the models on first use, runs quality per set, timing per model and precision (waiting for a quiet
machine), and prints the summary. Results are written to `eval/data/text/results/`, which is not in version control.
