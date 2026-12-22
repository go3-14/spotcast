#!/bin/sh
# Measures combined search on the 50 test queries in eval/search_queries.json. Needs the
# text model (`spotcast documents setup`) and the text sets (`eval/fetch_text_sets.py`).
# Run it alone: it prints search times. The corpus is indexed on the first run.
set -eu
cd "$(dirname "$0")/.."
[ -f eval/data/search/test.json ] || python3 eval/make_search_set.py
SPOTCAST_SEARCH_EVAL="$PWD/eval/data/search" cargo test --release --locked -p spotcast-engine --lib \
    -- --ignored --nocapture search::eval "$@"
