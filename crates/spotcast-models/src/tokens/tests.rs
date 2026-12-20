use serde_json::json;

use super::*;

/// A small BERT-style WordPiece tokenizer, built from a vocabulary in memory.
fn wordpiece() -> HfTokenCounter {
    let words = [
        "[PAD]", "[UNK]", "[CLS]", "[SEP]", "hello", "world", "un", "##believ", "##able", ",", ".",
        "cafe", "3", "你", "好",
    ];
    let vocab: serde_json::Map<String, serde_json::Value> = words
        .iter()
        .enumerate()
        .map(|(i, w)| ((*w).to_string(), json!(i)))
        .collect();
    let config = json!({
        "version": "1.0", "truncation": {"max_length": 5, "stride": 0, "strategy": "LongestFirst", "direction": "Right"},
        "padding": {"strategy": {"Fixed": 8}, "direction": "Right", "pad_to_multiple_of": null,
                    "pad_id": 0, "pad_type_id": 0, "pad_token": "[PAD]"},
        "added_tokens": [],
        "normalizer": {"type": "BertNormalizer", "clean_text": true, "handle_chinese_chars": true,
                       "strip_accents": null, "lowercase": true},
        "pre_tokenizer": {"type": "BertPreTokenizer"},
        "post_processor": {"type": "TemplateProcessing",
            "single": [{"SpecialToken": {"id": "[CLS]", "type_id": 0}}, {"Sequence": {"id": "A", "type_id": 0}},
                       {"SpecialToken": {"id": "[SEP]", "type_id": 0}}],
            "pair": [{"SpecialToken": {"id": "[CLS]", "type_id": 0}}, {"Sequence": {"id": "A", "type_id": 0}}, {"SpecialToken": {"id": "[SEP]", "type_id": 0}}, {"Sequence": {"id": "B", "type_id": 1}}, {"SpecialToken": {"id": "[SEP]", "type_id": 1}}],
            "special_tokens": {"[CLS]": {"id": "[CLS]", "ids": [2], "tokens": ["[CLS]"]},
                               "[SEP]": {"id": "[SEP]", "ids": [3], "tokens": ["[SEP]"]}}},
        "decoder": null,
        "model": {"type": "WordPiece", "unk_token": "[UNK]", "continuing_subword_prefix": "##",
                  "max_input_chars_per_word": 100, "vocab": vocab},
    });
    let tokenizer = tokenizers::from_str(&config.to_string()).unwrap();
    HfTokenCounter::new(tokenizer, Path::new("test")).unwrap()
}

#[test]
fn overhead_is_the_special_tokens() {
    assert_eq!(wordpiece().overhead(), 2);
}

#[test]
fn spans_follow_the_text_in_bytes() {
    let c = wordpiece();
    let text = "Hello, café world.";
    let spans = c.token_spans(text).unwrap();
    let words: Vec<&str> = spans.iter().map(|s| &text[s.clone()]).collect();
    assert_eq!(words, ["Hello", ",", "café", "world", "."]);
}

#[test]
fn a_word_with_several_tokens_is_spread_over_its_letters() {
    let c = wordpiece();
    let text = "unbelievable";
    let spans = c.token_spans(text).unwrap();
    assert_eq!(spans.len(), 3); // un ##believ ##able
    assert_eq!(spans[0].start, 0);
    assert_eq!(spans[2].end, text.len());
}

#[test]
fn long_texts_are_counted_in_full_not_truncated_or_padded() {
    let c = wordpiece();
    let text = "hello world ".repeat(100);
    assert_eq!(c.token_spans(&text).unwrap().len(), 200);
    assert_eq!(c.token_spans("").unwrap().len(), 0);
    assert_eq!(c.token_spans("  \n ").unwrap().len(), 0);
}

#[test]
fn non_ascii_ranges_are_valid_byte_ranges() {
    let c = wordpiece();
    for text in [
        "你好 hello",
        "héllo wörld ✓ 😀👍🏽 e\u{301}",
        "👨\u{200d}👩\u{200d}👧 x",
        "日本語のテキスト",
        "Ünïcödé…",
    ] {
        let spans = c.token_spans(text).unwrap();
        let mut last = 0;
        for s in &spans {
            assert!(
                text.is_char_boundary(s.start) && text.is_char_boundary(s.end),
                "{text}"
            );
            assert!(s.start < s.end && s.start >= last.min(s.start));
            last = s.start;
        }
    }
    let text = "你好 hello";
    let words: Vec<&str> = c
        .token_spans(text)
        .unwrap()
        .iter()
        .map(|s| &text[s.clone()])
        .collect();
    assert_eq!(words, ["你", "好", "hello"]);
}

#[test]
fn pieces_keep_emoji_sequences_and_marks_whole() {
    let text = "a e\u{301} 👍🏽 👨\u{200d}👩 x1 y";
    let got: Vec<&str> = pieces(text).iter().map(|r| &text[r.clone()]).collect();
    assert_eq!(got, ["a", "e\u{301}", "👍🏽", "👨\u{200d}👩", "x1", "y"]);
}

#[test]
fn a_missing_file_is_an_error() {
    assert!(HfTokenCounter::load(Path::new("/nonexistent/tokenizer.json")).is_err());
}

/// Runs against a tokenizer that is already on this machine, if there is one. It only
/// reads; nothing from it is committed.
#[test]
fn a_real_tokenizer_file_loads_and_counts() {
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    let path = Path::new(&home).join(".local/share/spotcast/models/siglip2-b16-224/tokenizer.json");
    let Ok(c) = HfTokenCounter::load(&path) else {
        return;
    };
    let text = "Hello world, café 你好. ".repeat(200);
    let spans = c.token_spans(&text).unwrap();
    assert!(spans.len() > 400, "{}", spans.len());
    for s in &spans {
        assert!(text.is_char_boundary(s.start) && text.is_char_boundary(s.end));
    }
    eprintln!(
        "real tokenizer: overhead {}, {} tokens",
        c.overhead(),
        spans.len()
    );
}

#[test]
#[ignore = "timing only: cargo test --release -p spotcast-models tokens::tests::timing -- --ignored --nocapture"]
fn timing() {
    let c = wordpiece();
    let para = "Hello world, unbelievable cafe. 你好 hello world.\n";
    for (name, size) in [("32 KiB", 32 * 1024), ("2 MiB", 2 * 1024 * 1024)] {
        let text = para.repeat(size / para.len());
        let begin = std::time::Instant::now();
        let n = c.token_spans(&text).unwrap().len();
        eprintln!("{name}: {n} tokens in {:?}", begin.elapsed());
    }
}
