//! The rules for the spoken text that are true only for English. All other files of the voices step have no words and
//! no grammar of a language (ADR-0018).

/// The replacements for the text macros of the dialogue. "" removes the macro. `%PCName` has no
/// default: the step removes it if voices.toml gives no value for "%PCName," or "%PCName".
pub const DEFAULT_MACROS: &[(&str, &str)] = &[
    ("pcrace", "outlander"),
    ("pcclass", "traveler"),
    ("pcrank", "friend"),
    ("pcnextrank", "a higher rank"), // "you will never be %PCNextRank"
    ("nextpcrank", ""),              // "You are now a %NextPCRank in the Imperial Cult": no word fits
    ("pccrimelevel", ""),
    ("name", ""),
    ("race", ""),
    ("class", ""),
    ("faction", ""),
    ("rank", ""),
    ("cell", "here"),
];

/// The words that need a comma after them: "Ah, it is you."
const INTERJECTIONS: &[&str] = &[
    "ah",
    "aha",
    "alas",
    "aye",
    "bah",
    "eh",
    "farewell",
    "goodbye",
    "greetings",
    "ha",
    "hah",
    "hello",
    "hey",
    "hi",
    "hm",
    "hmm",
    "hmmph",
    "hmph",
    "indeed",
    "nay",
    "no",
    "now",
    "oh",
    "ok",
    "okay",
    "please",
    "so",
    "sorry",
    "well",
    "yeah",
    "yes",
];

/// The words that start a subordinate clause, which needs a comma after it: "If you go, you will die."
const CONJUNCTIONS: &[&str] = &[
    "after", "although", "as", "because", "before", "if", "once", "since", "though", "unless", "until", "when", "while",
];

/// The step removes a name between two commas. Return true if one comma must stay after `before` (the text before the
/// first comma): "Ah, %PCName, it is you." -> "Ah, it is you.", but "You, %PCName, are" -> "You are".
pub fn keeps_comma(before: &str) -> bool {
    let sentence = before.rsplit(['.', '!', '?', ';', ':']).next().unwrap_or_default().to_lowercase();
    let words: Vec<&str> =
        sentence.split(|c: char| !c.is_alphanumeric() && c != '\'').filter(|w| !w.is_empty()).collect();
    let interjection = !words.is_empty() && words.iter().all(|w| INTERJECTIONS.contains(w));
    // a clause has a subject and a verb: "If you, %PCName, go" is not a full clause
    interjection || (words.len() >= 3 && CONJUNCTIONS.contains(&words[0]))
}

/// Correct the "a" or "an" at the end of `text` for the value that comes after it: "A " and "outlander" -> "An ". If
/// the value has an article of its own ("a higher rank"), the article of the text goes.
pub fn correct_article(text: &mut String, value: &str) {
    let end = text.trim_end().len();
    let word = text[..end].chars().rev().take_while(|c| c.is_alphanumeric() || *c == '_').map(char::len_utf8);
    let start = end - word.sum::<usize>();
    if end == text.len() || !["a", "an"].iter().any(|a| text[start..end].eq_ignore_ascii_case(a)) {
        return;
    }
    let first = value.split_whitespace().next().unwrap_or_default();
    if ["a", "an", "the"].iter().any(|own| first.eq_ignore_ascii_case(own)) {
        text.truncate(start);
    } else if let Some(vowel) = starts_with_vowel_sound(value) {
        text.replace_range(start + 1..end, if vowel { "n" } else { "" });
    }
}

/// Return true if the first word starts with the sound of a vowel. None if there is no letter. The first letter
/// decides, except for the usual words whose sound is different.
fn starts_with_vowel_sound(value: &str) -> Option<bool> {
    /// "a unique", "a European"
    const CONSONANT: &[&str] =
        &["eu", "ewe", "unicorn", "unif", "union", "unique", "unit", "univers", "use", "usu", "uten", "util"];
    /// "an honest"
    const SILENT_H: &[&str] = &["heir", "honest", "honor", "honour", "hour"];
    let word: String =
        value.chars().skip_while(|c| !c.is_alphabetic()).take_while(|c| c.is_alphabetic()).collect::<String>();
    let word = word.to_lowercase();
    let starts = |list: &[&str]| list.iter().any(|start| word.starts_with(start));
    let consonant = starts(CONSONANT) || word == "one" || word == "once";
    Some(starts(SILENT_H) || ("aeiou".contains(word.chars().next()?) && !consonant))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case::interjection("Ah", true)]
    #[case::two_interjections("Oh, yes", true)]
    #[case::second_sentence("You are here. Well", true)]
    #[case::interjection_in_a_sentence("You know, yes", false)]
    #[case::subject("You", false)]
    #[case::thanks("Thank you", false)]
    #[case::welcome("Welcome", false)] // "Welcome, %PCName, to Balmora."
    #[case::clause("If you go", true)]
    #[case::clause_without_a_verb("If you", false)]
    #[case::question_word("When", false)]
    #[case::clause_in_the_sentence_before("If you go, you die. You", false)]
    #[case::nothing("", false)]
    fn the_comma_after_a_removed_name(#[case] before: &str, #[case] expected: bool) {
        assert_eq!(keeps_comma(before), expected);
    }

    #[rstest]
    #[case::vowel("Only a ", "outlander", "Only an ")]
    #[case::vowel_capital_article("A ", "outlander", "An ")]
    #[case::capital_vowel("Only a ", "Argonian", "Only an ")]
    #[case::consonant("Only an ", "traveler", "Only a ")]
    #[case::capital_consonant("An ", "Nord", "A ")]
    #[case::correct_an("Only an ", "Orc", "Only an ")]
    #[case::correct_a("Only a ", "Nord", "Only a ")]
    #[case::vowel_letter_consonant_sound("Only an ", "Usurper", "Only a ")]
    #[case::one("Only an ", "one-eyed man", "Only a ")]
    #[case::starts_as_one("Only a ", "onerous man", "Only an ")]
    #[case::starts_as_uni("Only a ", "uninvited man", "Only an ")]
    #[case::silent_h("Only a ", "honest man", "Only an ")]
    #[case::h("Only an ", "Hireling", "Only a ")]
    #[case::end_of_another_word("The sea ", "outlander", "The sea ")]
    #[case::letter_with_accent("Voil\u{e0}a ", "outlander", "Voil\u{e0}a ")]
    #[case::other_word_between("A big ", "outlander", "A big ")]
    #[case::no_space("Only a", "outlander", "Only a")]
    #[case::value_with_an_article("Only a ", "a higher rank", "Only ")]
    #[case::value_with_the("Pay a ", "the", "Pay ")]
    #[case::no_letter("Only a ", "1", "Only a ")]
    #[case::no_text("", "outlander", "")]
    fn the_article_before_a_value(#[case] text: &str, #[case] value: &str, #[case] expected: &str) {
        let mut text = text.to_string();
        correct_article(&mut text, value);
        assert_eq!(text, expected);
    }
}
