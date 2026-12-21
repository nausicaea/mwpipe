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

/// The macro with the "a" or "an" before it.
static ARTICLE_MACRO: LazyLock<Regex> = LazyLock::new(|| re(r"(?:\b([Aa][Nn]?)(\s+))?%(\w+)"));
/// The name of the player, with the commas next to it.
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

/// The key in `[macros]` for the name of the player as a form of address: next to a comma ("Greetings, %PCName.").
pub const PCNAME_ADDRESS: &str = "pcname,";

/// The key in `[macros]` for the name of the player between `before` and `after`.
fn pcname_key(before: &str, after: &str) -> &'static str {
    let blank = [' ', '\t'];
    let address = before.trim_end_matches(blank).ends_with(',') || after.trim_start_matches(blank).starts_with(',');
    if address { PCNAME_ADDRESS } else { "pcname" }
}

/// The value of a macro with the correct article before it: "A" and "outlander" -> "An outlander". The first letter
/// decides, not the sound. If the value has an article of its own ("a higher rank"), the article of the text goes.
fn with_article(article: &str, space: &str, value: &str) -> String {
    let first = value.split_whitespace().next().unwrap_or_default();
    if ["a", "an", "the"].iter().any(|own| first.eq_ignore_ascii_case(own)) {
        return value.to_string();
    }
    let vowel = match value.chars().find(|c| c.is_alphabetic()) {
        Some(letter) => "aeiou".contains(letter.to_ascii_lowercase()),
        None => return format!("{article}{space}{value}"),
    };
    let n = if vowel { "n" } else { "" };
    format!("{}{n}{space}{value}", &article[..1])
}

/// The text of a line for the TTS service, and the macros that it removed (as the text writes them, without
/// `%PCName`: a text is usually correct without the name).
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    pub text: String,
    pub removed: Vec<String>,
}

/// Prepare the text of a line for the TTS service. The text is empty if it has no letter: the line then gets no file.
/// `speaker` has the macros that the step knows from the speaker
/// (lower case, without `%`: "name", "race", "class", "faction", "rank"); they have priority over `macros`.
/// `macros` has two values for `%PCName`: `PCNAME_ADDRESS` and "pcname".
pub fn prepare_text(text: &str, speaker: &BTreeMap<String, String>, macros: &BTreeMap<String, String>) -> Prepared {
    let mut removed = Vec::new();
    let text = remove_directions(&text.replace(['@', '#'], ""));
    // without a value, the name goes with the commas next to it: "You, %PCName, are" -> "You are"
    let text = PCNAME.replace_all(&text, |caps: &Captures| {
        let key = if caps[0].contains(',') { PCNAME_ADDRESS } else { "pcname" };
        if macros.get(key).is_some_and(|v| !v.is_empty()) { caps[0].to_string() } else { " ".to_string() }
    });
    let text = ARTICLE_MACRO.replace_all(&text, |caps: &Captures| {
        let (article, space) = (caps.get(1).map_or("", |m| m.as_str()), caps.get(2).map_or("", |m| m.as_str()));
        let mut key = caps[3].to_lowercase();
        if key == "pcname" {
            let found = caps.get_match();
            key = pcname_key(&text[..found.start()], &text[found.end()..]).to_string();
        }
        let value = speaker.get(&key).filter(|v| !v.is_empty()).or_else(|| macros.get(&key));
        match value.filter(|v| !v.is_empty()) {
            Some(value) if article.is_empty() => value.clone(),
            Some(value) => with_article(article, space, value),
            None => {
                removed.push(format!("%{}", &caps[3]));
                format!("{article}{space}")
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
    #[case::pcname_between("You, %PCName, are the chieftain.", None, "You are the chieftain.")]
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

    #[rstest]
    #[case::address_end("Greetings, %PCName.", "Greetings, friend.", "Greetings.")]
    #[case::address_start("%PCName, come here.", "Friend, come here.", "Come here.")]
    #[case::address_between("You, %PCName, are here.", "You, friend, are here.", "You are here.")]
    #[case::address_case_and_spaces("Greetings , %pcname .", "Greetings, friend.", "Greetings.")]
    #[case::in_a_sentence("It is like %PCName helped me.", "It is like you helped me.", "It is like helped me.")]
    #[case::end_without_a_comma("I know %PCName.", "I know you.", "I know.")]
    #[case::comma_of_another_word("Yes, I know %PCName.", "Yes, I know you.", "Yes, I know.")]
    #[case::both("%PCName, I know %PCName!", "Friend, I know you!", "I know!")]
    fn pcname(#[case] text: &str, #[case] with_values: &str, #[case] without: &str) {
        let values = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let both = values(&[(PCNAME_ADDRESS, "friend"), ("pcname", "you")]);
        for (macros, expected) in
            [(both, with_values), (values(&[]), without), (values(&[(PCNAME_ADDRESS, ""), ("pcname", "")]), without)]
        {
            let found = prepare_text(text, &BTreeMap::new(), &macros);
            assert_eq!((found.text.as_str(), found.removed.len()), (expected, 0), "{macros:?}");
        }
    }

    #[rstest]
    #[case::only_address(PCNAME_ADDRESS, "Friend, I know!")]
    #[case::only_in_a_sentence("pcname", "I know friend!")]
    fn one_pcname_value_does_not_apply_to_the_other_form(#[case] key: &str, #[case] expected: &str) {
        let macros = BTreeMap::from([(key.to_string(), "friend".to_string())]);
        assert_eq!(prepare_text("%PCName, I know %PCName!", &BTreeMap::new(), &macros).text, expected);
    }

    #[rstest]
    #[case::vowel("Only a %X.", "outlander", "Only an outlander.")]
    #[case::vowel_capital_article("A %X!", "outlander", "An outlander!")]
    #[case::capital_vowel("Only a %X.", "Argonian", "Only an Argonian.")]
    #[case::consonant("Only an %X.", "traveler", "Only a traveler.")]
    #[case::capital_consonant("An %X!", "Nord", "A Nord!")]
    #[case::correct_an("Only an %X.", "Orc", "Only an Orc.")]
    #[case::correct_a("Only a %X.", "Nord", "Only a Nord.")]
    #[case::end_of_another_word("The sea %X.", "outlander", "The sea outlander.")]
    #[case::other_word_between("A big %X.", "outlander", "A big outlander.")]
    #[case::text_without_a_macro("A outlander and %X.", "I", "A outlander and I.")]
    #[case::value_with_an_article("Only a %X.", "a higher rank", "Only a higher rank.")]
    #[case::value_with_the("Pay a %X court.", "the", "Pay the court.")]
    #[case::no_letter("Only a %X.", "1", "Only a 1.")]
    #[case::no_value("Only a %X.", "", "Only a.")]
    fn the_article_before_a_value(#[case] text: &str, #[case] value: &str, #[case] expected: &str) {
        let values = BTreeMap::from([("x".to_string(), value.to_string())]);
        assert_eq!(prepare_text(text, &BTreeMap::new(), &values).text, expected);
        assert_eq!(prepare_text(text, &values, &BTreeMap::new()).text, expected); // a value of the speaker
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
