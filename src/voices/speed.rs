//! The speed correction for lines with CMU symbols (ADR-0030). audio.cpp calculates the length of the audio of OmniVoice
//! from the characters of the text. The symbols have more characters than the word, thus the speech becomes too slow.

use std::sync::LazyLock;

use regex::{Captures, Regex};

/// The CMU symbols of one word: "[T EY1 B AH0 L]".
static SYMBOLS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[[A-Z]{1,2}[0-2]?(?: [A-Z]{1,2}[0-2]?)*\]").expect("valid pattern"));

/// The frames of audio in one second (OmniVoice).
const FRAMES: f64 = 25.0;
/// audio.cpp makes a line with fewer frames than this longer (`low_threshold` of its `RuleDurationEstimator`).
const SHORT: f64 = 50.0;

/// The length of a text in letters, as audio.cpp 0.9.9 counts it. It is correct for the Latin, Greek and Cyrillic alphabets.
fn letters(text: &str) -> f64 {
    text.chars()
        .map(|c| match c {
            c if c.is_alphabetic() => 1.0,
            c if c.is_numeric() => 3.5,
            c if c.is_whitespace() => 0.2,
            _ => 0.5,
        })
        .sum()
}

/// The frames of audio for each letter of a reference clip, with its length in seconds and its words.
pub fn frames_per_letter(seconds: f32, words: &str) -> Option<f64> {
    let letters = letters(words);
    (letters > 0.0 && seconds > 0.0).then(|| f64::from(seconds) * FRAMES / letters)
}

/// The number of frames that audio.cpp calculates for a text.
fn frames(text: &str, frames_per_letter: f64) -> f64 {
    let frames = letters(text) * frames_per_letter;
    if frames < SHORT { SHORT * (frames / SHORT).cbrt() } else { frames }
}

/// The value of `speed` that gives a line with CMU symbols the length of a line with one letter for each sound. `None` if
/// the text has no symbols.
pub fn correction(text: &str, frames_per_letter: f64) -> Option<f64> {
    if !SYMBOLS.is_match(text) {
        return None;
    }
    let plain = SYMBOLS.replace_all(text, |word: &Captures| "x".repeat(word[0].split(' ').count()));
    let speed = frames(text, frames_per_letter) / frames(&plain, frames_per_letter);
    Some((speed * 1000.0).round() / 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case::one_entry("You must speak with the [T EY1 B AH0 L] before sunset.", 3.0, Some(1.285))] // 48.7 / 37.9 letters
    #[case::two_words("Go to [HH L AA1] [UW1 AA0 D].", 10.0, Some(2.559))] // 28.4 / 11.1
    #[case::short_line("[V IH1 V EH0 K].", 3.0, Some(1.436))] // the cube root of 16.3 / 5.5
    #[case::without_digits("Go to [HH AY].", 100.0, Some(1.464))] // 10.1 / 6.9
    #[case::plain_text("You must speak with the table.", 3.0, None)]
    #[case::tag_of_omnivoice("Oh. [laughter]", 3.0, None)]
    fn the_correction_for_the_symbols(#[case] text: &str, #[case] frames: f64, #[case] expected: Option<f64>) {
        let found = correction(text, frames);
        assert_eq!(found.is_some(), expected.is_some());
        assert!((found.unwrap_or_default() - expected.unwrap_or_default()).abs() < 0.002, "{found:?} {expected:?}");
    }

    #[rstest]
    #[case::words(2.0, "Hail, 5 men.", Some(50.0 / 11.9))]
    #[case::no_words(2.0, "", None)]
    #[case::no_audio(0.0, "Hail.", None)]
    fn the_frames_of_a_clip(#[case] seconds: f32, #[case] words: &str, #[case] expected: Option<f64>) {
        assert_eq!(frames_per_letter(seconds, words), expected);
    }
}
