//! The estimate of the TTS time: a run measures the time of each text, and the step uses that rate to estimate
//! the time of the texts that are not in the cache, also in a dry run.
//!
//! The time of one text is `seconds_per_text + seconds_per_character * characters`: a model that makes the audio
//! step by step needs more time for a longer text, and each request has a fixed part. The two values come from a
//! least-squares fit of the measured texts. Then the step multiplies them by the wall time of the run divided by
//! the sum of the measured times. Thus the rate includes all servers and workers of the run.

use std::path::Path;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::util::{Align, Reports, Table};
use crate::util::{Result, load_json, save_json};

use super::cache::Job;

/// A run must measure at least this many texts to give a rate.
pub const MIN_SAMPLES: usize = 10;

/// The time of one text that the TTS service made.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    pub chars: usize,
    pub seconds: f64,
}

/// The measured rate of a run (`<state>/voices-rate.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rate {
    /// The model of voices.toml. A rate is good only for its model.
    pub model: String,
    /// The servers of the run.
    pub servers: Vec<String>,
    /// The number of measured texts.
    pub texts: usize,
    pub seconds_per_text: f64,
    pub seconds_per_character: f64,
}

impl Rate {
    /// The rate of a run: `samples` are the texts of the run, `wall` is the time of the run in seconds. None if
    /// the run has fewer than `MIN_SAMPLES` texts.
    pub fn measure(samples: &[Sample], wall: f64, model: &str, servers: Vec<String>) -> Option<Rate> {
        let busy: f64 = samples.iter().map(|s| s.seconds).sum();
        if samples.len() < MIN_SAMPLES || busy <= 0.0 || wall <= 0.0 {
            return None;
        }
        let (per_text, per_char) = fit(samples);
        let scale = wall / busy; // more workers: less wall time than the sum of the texts
        Some(Rate {
            model: model.to_string(),
            servers,
            texts: samples.len(),
            seconds_per_text: per_text * scale,
            seconds_per_character: per_char * scale,
        })
    }

    /// One rate from the rates of the groups of a run (`max_profiles`), weighted by their measured texts. None
    /// if there are no rates.
    pub fn combine(rates: &[Rate]) -> Option<Rate> {
        let first = rates.first()?;
        let texts: usize = rates.iter().map(|r| r.texts).sum();
        let mean =
            |value: fn(&Rate) -> f64| rates.iter().map(|r| value(r) * r.texts as f64).sum::<f64>() / texts as f64;
        Some(Rate {
            model: first.model.clone(),
            servers: first.servers.clone(),
            texts,
            seconds_per_text: mean(|r| r.seconds_per_text),
            seconds_per_character: mean(|r| r.seconds_per_character),
        })
    }

    /// The estimated wall time of texts with this number of characters (one text, or the sum of many texts).
    pub fn seconds(&self, texts: usize, chars: usize) -> f64 {
        self.seconds_per_text * texts as f64 + self.seconds_per_character * chars as f64
    }

    pub fn load(path: &Path) -> Result<Option<Rate>> {
        load_json(path)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        save_json(path, self)
    }

    /// The rate as text, for the report.
    pub fn describe(&self) -> String {
        format!(
            "rate: {:.2} s for each text + {:.1} s for each 100 characters ({} texts measured with {})",
            self.seconds_per_text,
            self.seconds_per_character * 100.0,
            self.texts,
            self.servers.join(", ")
        )
    }
}

/// The least-squares fit `seconds = a + b * chars`, with a >= 0 and b >= 0. If the fit is not possible or gives a
/// negative value, the time is proportional to the characters (or the same for each text, without characters).
fn fit(samples: &[Sample]) -> (f64, f64) {
    let n = samples.len() as f64;
    let chars: f64 = samples.iter().map(|s| s.chars as f64).sum();
    let seconds: f64 = samples.iter().map(|s| s.seconds).sum();
    let (mean_c, mean_s) = (chars / n, seconds / n);
    let var: f64 = samples.iter().map(|s| (s.chars as f64 - mean_c).powi(2)).sum();
    if var > 0.0 {
        let cov: f64 = samples.iter().map(|s| (s.chars as f64 - mean_c) * (s.seconds - mean_s)).sum();
        let b = cov / var;
        let a = mean_s - b * mean_c;
        if a >= 0.0 && b >= 0.0 {
            return (a, b);
        }
    }
    if chars > 0.0 { (0.0, seconds / chars) } else { (mean_s, 0.0) }
}

/// The texts and characters of a set of texts.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Count {
    pub texts: usize,
    pub chars: usize,
}

impl Count {
    fn add(&mut self, job: &Job) {
        self.texts += 1;
        self.chars += job.text.chars().count();
    }
}

/// The count of the texts, in total and for each source (in the order of the texts). Each text is one job.
pub fn by_source<'a>(texts: impl IntoIterator<Item = &'a Job>) -> (Count, IndexMap<&'a str, Count>) {
    let mut total = Count::default();
    let mut sources: IndexMap<&str, Count> = IndexMap::new();
    for job in texts {
        total.add(job);
        sources.entry(job.source.as_str()).or_default().add(job);
    }
    (total, sources)
}

/// The estimate of the time (`voices.estimate` in the JSON of `--json`).
#[derive(Debug, Serialize)]
pub struct Estimate<'a> {
    pub rate: &'a Rate,
    pub hours: f64,
    pub texts: usize,
    pub characters: usize,
    /// The estimate for each source, in the order of the texts.
    pub sources: Vec<SourceEstimate<'a>>,
}

/// The estimate of the time for one source.
#[derive(Debug, Serialize)]
pub struct SourceEstimate<'a> {
    pub source: &'a str,
    pub hours: f64,
    pub texts: usize,
    pub characters: usize,
}

/// The title of the estimate for the texts that are not in the cache.
pub const NOT_CACHED: &str = "voices: estimate of the time for the texts that are not in the cache";

/// Report the estimated time of the texts `todo`, in total and for each source. Without a rate for the model, tell the
/// user how to measure one.
pub fn report(reports: &mut Reports, rate: Option<&Rate>, model: &str, todo: &[&Job], title: &str) {
    if todo.is_empty() {
        return;
    }
    let Some(rate) = rate.filter(|r| r.model == model) else {
        log::info!(
            "voices: no estimate of the time: no run measured the model {model}. To measure it, set limit in \
             [lines] (for example limit = 100) and run the step"
        );
        return;
    };
    let hours = |count: &Count| rate.seconds(count.texts, count.chars) / 3600.0;
    let (total, sources) = by_source(todo.iter().copied());
    let estimate = Estimate {
        rate,
        hours: hours(&total),
        texts: total.texts,
        characters: total.chars,
        sources: sources
            .iter()
            .map(|(source, count)| SourceEstimate {
                source,
                hours: hours(count),
                texts: count.texts,
                characters: count.chars,
            })
            .collect(),
    };
    reports.write("voices.estimate", title, &estimate, || {
        let mut table = Table::new(&[
            ("source", Align::Left),
            ("hours", Align::Right),
            ("texts", Align::Right),
            ("characters", Align::Right),
        ]);
        let row = |table: &mut Table, name: &str, hours: f64, texts: usize, chars: usize| {
            table.row([name.to_string(), format!("{hours:.1}"), texts.to_string(), chars.to_string()]);
        };
        for s in &estimate.sources {
            row(&mut table, s.source, s.hours, s.texts, s.characters);
        }
        row(&mut table, ALL_SOURCES, estimate.hours, estimate.texts, estimate.characters);
        format!("{}\n{}", rate.describe(), table.render())
    });
}

/// The name of the row with the totals in the tables of the sources.
pub const ALL_SOURCES: &str = "(all sources)";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::capture_reports;
    use crate::util::capture_logs;
    use rstest::rstest;

    fn samples(pairs: &[(usize, f64)]) -> Vec<Sample> {
        pairs
            .iter()
            .cycle()
            .take(MIN_SAMPLES.max(pairs.len()))
            .map(|&(chars, seconds)| Sample { chars, seconds })
            .collect()
    }

    #[rstest]
    #[case::fixed_and_length(&[(10, 2.0), (20, 3.0), (40, 5.0)], (1.0, 0.1))]
    #[case::only_length(&[(10, 1.0), (30, 3.0)], (0.0, 0.1))]
    #[case::same_length(&[(10, 2.0), (10, 4.0)], (0.0, 0.3))]
    #[case::shorter_is_slower(&[(10, 4.0), (30, 2.0)], (0.0, 0.15))]
    #[case::no_characters(&[(0, 2.0), (0, 4.0)], (3.0, 0.0))]
    fn the_fit_has_no_negative_values(#[case] pairs: &[(usize, f64)], #[case] expected: (f64, f64)) {
        let (a, b) = fit(&samples(pairs));
        assert!((a - expected.0).abs() < 1e-9 && (b - expected.1).abs() < 1e-9, "{a} {b}");
    }

    #[rstest]
    #[case::one_worker(1.0, 1.0)]
    #[case::two_workers(0.5, 0.5)]
    fn the_rate_includes_the_parallel_workers(#[case] wall_share: f64, #[case] factor: f64) {
        let list = samples(&[(10, 2.0), (20, 3.0)]);
        let busy: f64 = list.iter().map(|s| s.seconds).sum();
        let rate = Rate::measure(&list, busy * wall_share, "m", vec!["s".into()]).unwrap();
        assert!((rate.seconds_per_text - factor).abs() < 1e-9);
        assert!((rate.seconds_per_character - 0.1 * factor).abs() < 1e-9);
        assert!((rate.seconds(2, 30) - 5.0 * factor).abs() < 1e-9);
    }

    #[test]
    fn few_samples_give_no_rate() {
        let list = vec![Sample { chars: 10, seconds: 1.0 }; MIN_SAMPLES - 1];
        assert_eq!(Rate::measure(&list, 9.0, "m", Vec::new()), None);
    }

    fn job(source: &str, text: &str) -> Job {
        Job { path: vec![text.into()], voice: "v".into(), text: text.into(), key: text.into(), source: source.into() }
    }

    fn rate() -> Rate {
        Rate {
            model: "m".into(),
            servers: vec!["pod".into()],
            texts: 10,
            seconds_per_text: 1800.0,
            seconds_per_character: 0.0,
        }
    }

    #[test]
    fn the_report_gives_the_hours_for_each_source() {
        let rate = rate();
        let jobs =
            [job("Morrowind.esm", "a"), job("A_very_long_name_of_a_plugin.esp", "bb"), job("Morrowind.esm", "ccc")];
        let todo: Vec<&Job> = jobs.iter().collect();
        let ((_, out), logs) =
            capture_logs(|| capture_reports(false, |r| report(r, Some(&rate), "m", &todo, NOT_CACHED)));
        assert_eq!(
            out,
            "voices: estimate of the time for the texts that are not in the cache\n\
             rate: 1800.00 s for each text + 0.0 s for each 100 characters (10 texts measured with pod)\n\
             source                            hours  texts  characters\n\
             Morrowind.esm                       1.0      2           4\n\
             A_very_long_name_of_a_plugin.esp    0.5      1           2\n\
             (all sources)                       1.5      3           6\n\n"
        );
        assert!(logs.iter().all(|(_, l)| !l.contains("Morrowind.esm") && !l.contains("rate:")), "{logs:?}");

        let ((_, out), logs) =
            capture_logs(|| capture_reports(false, |r| report(r, Some(&rate), "other", &todo, NOT_CACHED)));
        assert!(out.is_empty());
        assert!(logs.iter().any(|(_, l)| l.contains("no estimate of the time")), "{logs:?}");
    }

    #[test]
    fn the_json_of_the_report_has_the_rate_and_the_sources() {
        let rate = rate();
        let jobs = [job("Morrowind.esm", "a"), job("Mod.esp", "bb")];
        let todo: Vec<&Job> = jobs.iter().collect();
        let (_, out) = capture_reports(true, |r| report(r, Some(&rate), "m", &todo, NOT_CACHED));
        let value: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            value["voices"]["estimate"],
            serde_json::json!({
                "rate": {"model": "m", "servers": ["pod"], "texts": 10, "seconds_per_text": 1800.0, "seconds_per_character": 0.0},
                "hours": 1.0,
                "texts": 2,
                "characters": 3,
                "sources": [
                    {"source": "Morrowind.esm", "hours": 0.5, "texts": 1, "characters": 1},
                    {"source": "Mod.esp", "hours": 0.5, "texts": 1, "characters": 2},
                ],
            })
        );
    }
}
