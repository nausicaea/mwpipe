//! The text that the TTS service gets: no hyperlink markup, no stage directions and no text macros.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::{Captures, Regex};

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

pub static MACRO: LazyLock<Regex> = LazyLock::new(|| re(r"%(\w+)"));
/// Return true if the text has the macro `key` (lower case, without `%`).
pub fn has_macro(text: &str, key: &str) -> bool {
    MACRO.captures_iter(text).any(|c| c[1].eq_ignore_ascii_case(key))
}

/// "Ah, %PCName, it is you" -> "Ah, it is you".
static PCNAME_BETWEEN: LazyLock<Regex> = LazyLock::new(|| re(r"(?i),[ \t]*%pcname\b[ \t]*,"));
static PCNAME: LazyLock<Regex> = LazyLock::new(|| re(r"(?i),?[ \t]*%pcname\b[ \t]*,?"));
static SPACE_BEFORE_PUNCT: LazyLock<Regex> = LazyLock::new(|| re(r"\s+([,.!?;:])"));
static COMMA_BEFORE_END: LazyLock<Regex> = LazyLock::new(|| re(r"[,;:]([.!?])"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| re(r"\s{2,}"));
static SENTENCE_START: LazyLock<Regex> = LazyLock::new(|| re(r"(^|[.!?]\s+)([a-z])"));

/// Remove each balanced span of `(...)`, `[...]`, `*...*`, `<...>` and `{...}` with its text ("[Chuckles.] Come in." ->
/// " Come in."). A character without its partner stays.
fn remove_directions(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut open: Vec<(char, usize)> = Vec::new(); // the character that closes the span, the start of the span in `out`
    for c in text.chars() {
        // also close the spans inside that have no partner: "(a [b)" is one span
        if let Some(i) = open.iter().rposition(|(close, _)| *close == c) {
            out.truncate(open[i].1);
            open.truncate(i);
            continue;
        }
        let close = match c {
            '(' => Some(')'),
            '[' => Some(']'),
            '<' => Some('>'),
            '{' => Some('}'),
            '*' => Some('*'),
            _ => None,
        };
        open.extend(close.map(|close| (close, out.len())));
        out.push(c);
    }
    out
}

/// The text of a line for the TTS service, and the macros that it removed (as the text writes them, without
/// `%PCName`, which is always removed).
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    pub text: String,
    pub removed: Vec<String>,
}

/// Prepare the text of a line for the TTS service. The text is empty if it has no letter: the line then gets no file.
/// `speaker` has the macros that the step knows from the speaker
/// (lower case, without `%`: "name", "race", "class", "faction", "rank"); they have priority over `macros`.
pub fn prepare_text(text: &str, speaker: &BTreeMap<String, String>, macros: &BTreeMap<String, String>) -> Prepared {
    let mut removed = Vec::new();
    let text = remove_directions(&text.replace(['@', '#'], ""));
    let text = PCNAME_BETWEEN.replace_all(&text, ",");
    let text = PCNAME.replace_all(&text, " ");
    let text = MACRO.replace_all(&text, |caps: &Captures| {
        let key = caps[1].to_lowercase();
        let value = speaker.get(&key).filter(|v| !v.is_empty()).or_else(|| macros.get(&key));
        match value.filter(|v| !v.is_empty()) {
            Some(value) => value.clone(),
            None => {
                removed.push(caps[0].to_string());
                String::new()
            }
        }
    });
    let text = SPACE_BEFORE_PUNCT.replace_all(&text, "$1");
    let text = COMMA_BEFORE_END.replace_all(&text, "$1");
    let text = SPACES.replace_all(&text, " ");
    let text = text.trim().trim_start_matches([',', ';', ':', '.', '!', '?', ' ']);
    let text = SENTENCE_START.replace_all(text, |caps: &Captures| format!("{}{}", &caps[1], caps[2].to_uppercase()));
    let text = if text.contains(char::is_alphabetic) { text.into_owned() } else { String::new() };
    Prepared { text, removed }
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
    #[case::next_rank("You will never be %PCNextRank.", None, "You will never be a higher rank.")]
    #[case::promotion("You are now a %NextPCRank.", None, "You are now a.")]
    #[case::name("I am %Name.", Some(("name", "Fargoth")), "I am Fargoth.")]
    #[case::no_name("I am %Name.", None, "I am.")]
    #[case::faction("Expelled from the %Faction.", Some(("faction", "Fighters Guild")), "Expelled from the Fighters Guild.")]
    #[case::speaker_first("A fine %Cell.", Some(("cell", "Balmora")), "A fine Balmora.")]
    #[case::cell("Welcome to %Cell.", None, "Welcome to here.")]
    #[case::unknown("A %Foo b.", None, "A b.")]
    #[case::spaces("  Hello   there .  ", None, "Hello there.")]
    #[case::capitals("yes. no! maybe? fine.", None, "Yes. No! Maybe? Fine.")]
    fn prepare(#[case] text: &str, #[case] speaker: Option<(&str, &str)>, #[case] expected: &str) {
        let macros = DEFAULT_MACROS.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let speaker = speaker.into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        assert_eq!(prepare_text(text, &speaker, &macros).text, expected);
    }

    #[rstest]
    #[case::round("Go (he waves) now.", "Go now.")]
    #[case::square("[Chuckles.] Come in.", "Come in.")]
    #[case::stars("I am *hic* fine.", "I am fine.")]
    #[case::angle("Well <sighs>, no.", "Well, no.")]
    #[case::curly("Well {sighs}. no.", "Well. No.")]
    #[case::two_spans("*hic* One *hic* two.", "One two.")]
    #[case::nested("Yes [he (the [old] man) nods] sir.", "Yes sir.")]
    #[case::stars_in_brackets("Yes [he *nods*] sir.", "Yes sir.")]
    #[case::unbalanced_inside("Yes [he (nods] sir.", "Yes sir.")]
    #[case::crossed("Yes [he (nods] sir) now.", "Yes sir) now.")]
    #[case::not_closed("Yes [he nods.", "Yes [he nods.")]
    #[case::not_open("Yes he nods].", "Yes he nods].")]
    #[case::one_star("Yes* sir.", "Yes* sir.")]
    #[case::balanced_after_unbalanced("Yes (sir [nods] now.", "Yes (sir now.")]
    #[case::empty_span("Yes ** sir.", "Yes sir.")]
    #[case::link_in_a_span("[The @slave# nods.] Yes.", "Yes.")]
    #[case::macro_in_a_span("Yes [%Foo nods].", "Yes.")]
    #[case::only_a_direction("[The slave does not talk.]", "")]
    #[case::no_letter("[Nods.] ... 12!", "")]
    #[case::no_letter_without_a_direction("- 12 -", "")]
    #[case::letter_with_accent("É!", "É!")]
    fn stage_directions(#[case] text: &str, #[case] expected: &str) {
        let found = prepare_text(text, &BTreeMap::new(), &BTreeMap::new());
        assert_eq!((found.text.as_str(), found.removed), (expected, Vec::<String>::new()));
    }

    #[test]
    fn removed_macros_are_reported_as_written() {
        let macros = DEFAULT_MACROS.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let found = prepare_text("Hi, %PCName. You left the %Faction, %Name.", &BTreeMap::new(), &macros);
        assert_eq!(
            (found.text.as_str(), found.removed),
            ("Hi. You left the.", vec!["%Faction".into(), "%Name".into()])
        );
    }
}
