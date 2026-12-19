//! Which search text may be looked up among photos.
//!
//! A description such as "red bus" is. A file name, a path, an option or an
//! identifier is not, and a model would still give some photos for it.

/// Characters that make a word look like a file name, path or identifier when a letter
/// or digit follows them: `setup.exe`, `src/main`, `grep_regex`, `a=b`, `.env`.
const CODE_MARKS: &[char] = &['.', '/', '\\', '_', '='];

/// True if the text may be a description of a picture.
pub fn is_description(text: &str) -> bool {
    let text = text.trim();
    text.chars().any(char::is_alphabetic)
        && text.chars().count() >= 3
        && !text.split_whitespace().any(looks_like_code)
}

fn looks_like_code(word: &str) -> bool {
    // A full stop or comma ends a sentence, so "bus." is a plain word.
    let word = word.trim_end_matches(['.', ',']);
    // An option: -v or --help.
    let option = word.strip_prefix("--").or_else(|| word.strip_prefix('-'));
    if option.is_some_and(|rest| rest.starts_with(char::is_alphabetic)) {
        return true;
    }
    let chars: Vec<char> = word.chars().collect();
    chars.iter().enumerate().any(|(i, &c)| {
        let next = chars.get(i + 1).copied();
        let before_text = next.is_some_and(char::is_alphanumeric);
        if CODE_MARKS.contains(&c) {
            return before_text;
        }
        // `::` as in `std::fs`.
        c == ':' && next == Some(':') && chars.get(i + 2).is_some_and(|n| n.is_alphanumeric())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptions_may_search_photos() {
        for text in [
            "red bus",
            "dog on a beach",
            "Red Bus",
            "  sunset over the sea  ",
            "a t-shirt",
            "t-shirt",
            "the dog's bone",
            "bus.",
            "a red bus, a blue car.",
            "birthday 2019",
            "cat",
            "über uns",
            "海边的日落",
            "a - b photo",
            "-5 degrees",
            "x = y",
            "what? no way!",
        ] {
            assert!(is_description(text), "{text:?}");
        }
    }

    #[test]
    fn text_without_letters_or_too_short_does_not() {
        for text in [
            "",
            " ",
            "a",
            "ab",
            "  ab ",
            "123",
            "2019-05-01",
            "!!!",
            "...",
            "42 17",
        ] {
            assert!(!is_description(text), "{text:?}");
        }
    }

    #[test]
    fn file_names_paths_options_and_identifiers_do_not() {
        for text in [
            "setup.exe",
            "report.pdf",
            "IMG_1234",
            "src/main",
            "src/main.rs",
            "/etc/hosts",
            "~/docs/a b",
            "C:\\Users\\me",
            "grep_regex",
            "snake_case",
            ".env",
            ".gitignore",
            "--help",
            "-v",
            "--no-photos",
            "git commit -m",
            "red bus setup.exe",
            "a=b",
            "KEY=value",
            "std::fs",
            "foo::bar",
            "Cargo.toml",
            "v1.2.3",
            "it was 3 p.m. today",
        ] {
            assert!(!is_description(text), "{text:?}");
        }
    }

    #[test]
    fn a_stop_or_comma_at_the_end_of_a_word_is_fine() {
        assert!(is_description("red bus."));
        assert!(is_description("red, green"));
        assert!(is_description("red bus,"));
        // But a dot between letters is not.
        assert!(!is_description("red.bus"));
    }
}
