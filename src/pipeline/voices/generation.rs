//! The generation of the voices step: the servers that answer, and the groups of cloned voices.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;

use indexmap::IndexMap;

use crate::bail;
use crate::util::{Reports, Result};
use crate::voices::Dir;
use crate::voices::cache::{Job, cached, needs_generation, pending};
use crate::voices::cloning::{CONSENT_VAR, Cloner, Reference};
use crate::voices::config::{ORIGINAL, Server, VoiceConfig};
use crate::voices::estimate::{self, Rate};
use crate::voices::generate::{Backend, Selection, Speakers, run_jobs, select};
use crate::voices::tts::Tts;

/// The files to make, with the settings and the references that make them.
pub(super) struct Inputs {
    pub vcfg: VoiceConfig,
    /// The reference clips of the voice `original`, by reference name.
    pub references: BTreeMap<String, Reference>,
    pub jobs: IndexMap<Dir, Job>,
    /// The audio cache of the voices step.
    pub cache: PathBuf,
}

impl Inputs {
    /// Log the estimated time of the texts that are not in the cache.
    pub fn estimate(&self, reports: &mut Reports, rate: Option<&Rate>) {
        let todo: Vec<&Job> = pending(&self.jobs, &self.cache).into_values().collect();
        estimate::report(reports, rate, &self.vcfg.tts.model, &todo);
    }

    /// Make the missing audio with the servers that answer. Return the texts that failed. With more cloned
    /// voices than `max_profiles` of `[cloning]`, make the lines in groups of voices, one group after the other.
    pub fn generate(&self, services: Services) -> Result<(Vec<String>, Option<Rate>)> {
        let Services { tts, cloner, consent } = services;
        if !needs_generation(&self.jobs, &self.cache) {
            return run_jobs(&self.jobs, &self.vcfg, &self.cache, tts, &[]);
        }
        let servers = live_servers(tts, &self.vcfg)?;
        let selection = self.selection();
        let cloned = self.cloned_voices(&selection);
        if !cloned.is_empty() && !consent {
            bail!(
                "The voice '{ORIGINAL}' clones the voices of the game: mwpipe gives clips of them to your TTS \
                 service. If you have the right to do this, set {CONSENT_VAR}=yes in .env, then run the step \
                 again. Or set other voices in voices.toml."
            );
        }
        let cloned: Vec<&str> = cloned.into_iter().collect();
        let size = self.vcfg.cloning.group_size();
        if cloned.len() <= size {
            let backends = self.backends(cloner, &servers, &cloned)?;
            return run_jobs(&self.jobs, &self.vcfg, &self.cache, tts, &backends);
        }
        let groups: Vec<&[&str]> = cloned.chunks(size).collect();
        log::info!(
            "voices: {} cloned voices, more than max_profiles ({}) in [cloning]: the step makes the lines in {} \
             groups of voices",
            cloned.len(),
            self.vcfg.cloning.max_profiles,
            groups.len()
        );
        let selected: HashSet<&str> = selection.jobs().map(|job| job.key.as_str()).collect();
        let (mut failed, mut rates) = (Vec::new(), Vec::new());
        for (n, group) in groups.iter().enumerate() {
            log::info!("voices: group {} of {}: {} cloned voices", n + 1, groups.len(), group.len());
            let backends = self.backends(cloner, &servers, group)?;
            // the first group also makes the voices that are not cloned
            let jobs =
                self.jobs_with(&selected, |voice| group.contains(&voice) || (n == 0 && !cloned.contains(&voice)));
            let (group_failed, rate) = run_jobs(&jobs, &self.vcfg, &self.cache, tts, &backends)?;
            failed.extend(group_failed);
            rates.extend(rate);
        }
        Ok((failed, Rate::combine(&rates)))
    }

    /// The texts that a run makes now.
    pub fn selection(&self) -> Selection<'_> {
        select(&self.jobs, &self.vcfg, &self.cache)
    }

    /// The cloned voices of the texts of the selection.
    fn cloned_voices<'a>(&self, selection: &Selection<'a>) -> BTreeSet<&'a str> {
        selection.jobs().map(|job| job.voice.as_str()).filter(|voice| self.reference(voice).is_some()).collect()
    }

    /// The reference clip of a cloned voice (`original:<reference name>`).
    fn reference(&self, voice: &str) -> Option<&Reference> {
        self.references.get(voice.strip_prefix(ORIGINAL)?.strip_prefix(':')?)
    }

    /// The jobs of the voices for which `in_group` is true. Keep the files in the cache (they show the voices that
    /// work) and the texts of the selection (thus `limit` of `[lines]` is for all groups).
    fn jobs_with(&self, selected: &HashSet<&str>, in_group: impl Fn(&str) -> bool) -> IndexMap<Dir, Job> {
        self.jobs
            .iter()
            .filter(|(_, job)| in_group(&job.voice))
            .filter(|(_, job)| selected.contains(job.key.as_str()) || cached(&self.cache, job).is_file())
            .map(|(path, job)| (path.clone(), job.clone()))
            .collect()
    }

    /// The servers with the speakers of the cloned voices of a new group: give the references of the voices to each
    /// server.
    fn backends(&self, cloner: &dyn Cloner, servers: &[Server], voices: &[&str]) -> Result<Vec<Backend>> {
        cloner.new_group();
        let mut backends = Vec::new();
        for server in servers {
            let mut speakers = Speakers::new();
            for voice in voices {
                if let Some(reference) = self.reference(voice) {
                    speakers.insert(voice.to_string(), cloner.speaker(&self.vcfg, server, reference)?);
                }
            }
            backends.push(Backend { server: server.clone(), speakers });
        }
        Ok(backends)
    }
}

/// The services that make the missing files of the voices step.
#[derive(Clone, Copy)]
pub(super) struct Services<'a> {
    pub tts: &'a dyn Tts,
    pub cloner: &'a dyn Cloner,
    /// The user allows mwpipe to give clips of the game voices to the TTS service, to clone them.
    pub consent: bool,
}

/// The servers of voices.toml that answer. Stop if no server answers.
fn live_servers(tts: &dyn Tts, vcfg: &VoiceConfig) -> Result<Vec<Server>> {
    let mut live = Vec::new();
    let mut errors = Vec::new();
    for server in &vcfg.tts.servers {
        match tts.check(server) {
            Ok(()) => live.push(server.clone()),
            Err(err) => errors.push(err.to_string()),
        }
    }
    match (live.is_empty(), errors.len()) {
        (true, 1) => bail!("{}", errors[0]),
        (true, _) => bail!("No TTS server answers:\n  {}", errors.join("\n  ")),
        (false, _) => {
            for err in &errors {
                log::warn!("voices: {err}. The other servers make the lines.");
            }
            Ok(live)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voices::tts::tests::FakeTts;
    use rstest::rstest;

    #[rstest]
    #[case::all_answer(&[], Ok(&["tts", "b"][..]))]
    #[case::one_down(&["b"], Ok(&["tts"][..]))]
    #[case::only_server_down_keeps_the_message(&["tts"], Ok(&["b"][..]))]
    #[case::all_down(&["tts", "b"], Err("No TTS server answers"))]
    fn only_servers_that_answer_make_lines(
        #[case] down: &[&str],
        #[case] expected: std::result::Result<&[&str], &str>,
    ) {
        let vcfg =
            VoiceConfig::parse("[tts]\nendpoint = \"http://tts/v1\"\n[[tts.servers]]\nendpoint = \"http://b/v1\"\n")
                .unwrap();
        let tts = FakeTts { down: down.iter().map(ToString::to_string).collect(), ..FakeTts::default() };
        let (result, _) = crate::util::capture_logs(|| live_servers(&tts, &vcfg));
        match (result, expected) {
            (Ok(live), Ok(names)) => assert_eq!(live.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), names),
            (Err(err), Err(text)) => assert!(err.to_string().contains(text), "{err}"),
            (got, _) => panic!("{got:?}"),
        }
    }
}
