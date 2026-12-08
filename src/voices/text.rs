//! The text that the TTS service gets: no hyperlink markup and no text macros.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::{Captures, Regex};

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

pub static MACRO: LazyLock<Regex> = LazyLock::new(|| re(r"%(\w+)"));
/// "Ah, %PCName, it is you" -> "Ah, it is you".
static PCNAME_BETWEEN: LazyLock<Regex> = LazyLock::new(|| re(r"(?i),[ \t]*%pcname\b[ \t]*,"));
static PCNAME: LazyLock<Regex> = LazyLock::new(|| re(r"(?i),?[ \t]*%pcname\b[ \t]*,?"));
static SPACE_BEFORE_PUNCT: LazyLock<Regex> = LazyLock::new(|| re(r"\s+([,.!?;:])"));
static COMMA_BEFORE_END: LazyLock<Regex> = LazyLock::new(|| re(r"[,;:]([.!?])"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| re(r"\s{2,}"));
static SENTENCE_START: LazyLock<Regex> = LazyLock::new(|| re(r"(^|[.!?]\s+)([a-z])"));

/// Prepare the text of a line for the TTS service. `name` is the name of the speaker, if the step knows it.
pub fn prepare_text(text: &str, name: Option<&str>, macros: &BTreeMap<String, String>) -> String {
    let text = text.replace(['@', '#'], "");
    let text = PCNAME_BETWEEN.replace_all(&text, ",");
    let text = PCNAME.replace_all(&text, " ");
    let text = MACRO.replace_all(&text, |caps: &Captures| {
        let key = caps[1].to_lowercase();
        match name.filter(|n| key == "name" && !n.is_empty()) {
            Some(name) => name.to_string(),
            None => macros.get(&key).cloned().unwrap_or_default(),
        }
    });
    let text = SPACE_BEFORE_PUNCT.replace_all(&text, "$1");
    let text = COMMA_BEFORE_END.replace_all(&text, "$1");
    let text = SPACES.replace_all(&text, " ");
    let text = text.trim().trim_start_matches([',', ';', ':', '.', '!', '?', ' ']);
    SENTENCE_START.replace_all(text, |caps: &Captures| format!("{}{}", &caps[1], caps[2].to_uppercase())).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voices::config::DEFAULT_MACROS;
    use rstest::rstest;

    #[rstest]
    #[case::markup("Have you heard of the @Sixth House#?", None, "Have you heard of the Sixth House?")]
    #[case::pcname_between("Ah, %PCName, it is you.", None, "Ah, it is you.")]
    #[case::pcname_end("Welcome, %PCName.", None, "Welcome.")]
    #[case::pcname_start("%PCName! there you are.", None, "There you are.")]
    #[case::pcname_case("Greetings, %pcname.", None, "Greetings.")]
    #[case::race("Another %PCRace, I see.", None, "Another outlander, I see.")]
    #[case::removed("Go, %PCCrimeLevel.", None, "Go.")]
    #[case::name("I am %Name.", Some("Fargoth"), "I am Fargoth.")]
    #[case::no_name("I am %Name.", None, "I am.")]
    #[case::cell("Welcome to %Cell.", None, "Welcome to here.")]
    #[case::unknown("A %Foo b.", None, "A b.")]
    #[case::spaces("  Hello   there .  ", None, "Hello there.")]
    #[case::capitals("yes. no! maybe? fine.", None, "Yes. No! Maybe? Fine.")]
    fn prepare(#[case] text: &str, #[case] name: Option<&str>, #[case] expected: &str) {
        let macros = DEFAULT_MACROS.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        assert_eq!(prepare_text(text, name, &macros), expected);
    }
}
