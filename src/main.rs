//! mwpipe: install a Nexus Mods collection for OpenMW, then run delta_plugin, GOCoverify and Lumenaire.
//!
//! This file is the command-line interface. For help, run `mwpipe --help` or `docker compose run --rm mwpipe --help`.
//! The doc comments of the clap types are the `--help` text. They are plain text, not Markdown.
//! The other modules are the steps and their helpers.
#![allow(rustdoc::broken_intra_doc_links, rustdoc::invalid_html_tags)]
// For `cargo clippy -- -W clippy::pedantic`. The doc comments are plain text (see above), the field names
// are the JSON keys, and the other design lints do not apply here.
#![allow(clippy::doc_markdown, clippy::struct_excessive_bools, clippy::struct_field_names)]

mod archives;
mod bsa;
mod collection;
mod downloads;
mod fomod;
mod install;
mod json;
mod mlox;
mod modlist;
mod nexus;
mod openmw_cfg;
mod pipeline;
mod publish;
mod settings;
mod tes3;
#[cfg(test)]
mod testutil;
mod textures;
mod tools;
mod util;
mod voices;

use std::fmt;
use std::io::Read;
use std::path::PathBuf;
use std::rc::Rc;

use clap::{ArgGroup, Args, Parser, Subcommand};

use crate::downloads::DownloadCache;
use crate::nexus::{Nexus, NexusClient, parse_collection_ref};
use crate::pipeline::{ClientFactory, ForgetOptions, Options, Pipeline, SortMode, Step, Workspace, default_steps};
use crate::publish::{BuildOptions, build_collection};
use crate::settings::{PathOptions, Settings, read_api_key};
use crate::tools::SystemRunner;
use crate::util::{Context, Error, Reports, Result, file_stem, init_logging};
use crate::voices::filter::Filter;

const EPILOG: &str = "These environment variables are equivalent to the path flags: OPENMW_DATA_DIR, OPENMW_CONFIG_DIR, \
    OPENMW_CONFIG, MORROWIND_DATA_FILES, MODS_DIR, DOWNLOADS_DIR, GENERATED_DIR, MWPIPE_CACHE_DIR, MWPIPE_STATE_DIR, \
    MWPIPE_CONFIG_DIR. API key: use the Docker secret nexus_api_key, NEXUS_API_KEY_FILE or NEXUS_API_KEY.";
const AUTH: &str = "Nexus authentication (do not give the key itself as an argument)";

/// A comma-separated list of steps.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Steps(Vec<Step>);

fn parse_steps(text: &str) -> std::result::Result<Steps, String> {
    let mut steps = Vec::new();
    let mut unknown = Vec::new();
    for name in text.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        match name.parse::<Step>() {
            Ok(step) => steps.push(step),
            Err(_) => unknown.push(name),
        }
    }
    unknown.sort_unstable();
    unknown.dedup();
    if !unknown.is_empty() {
        return Err(format!("unknown steps: {}", unknown.join(", ")));
    }
    Ok(Steps(steps))
}

#[derive(Debug, Parser)]
#[command(
    name = "mwpipe",
    version,
    about = "Install a Nexus Mods collection for OpenMW. Then run the post-processing tools.",
    after_help = EPILOG
)]
struct Cli {
    /// show the debug lines in the log
    #[arg(short, long, global = true)]
    verbose: bool,
    /// show the changes, but do not write them
    #[arg(long, global = true)]
    dry_run: bool,
    /// show a progress bar while the voices step makes the audio (only on a terminal)
    #[arg(long, global = true)]
    progress: bool,
    /// report each line whose text a mod changed: the info ID, the source, the old text and the new text (voices step)
    #[arg(long, global = true)]
    show_modifications: bool,
    /// write the reports as one JSON object on stdout at the end of the command, and not as tables
    #[arg(long, global = true)]
    json: bool,
    /// maximum extracted size of one archive and maximum size of one download, in GiB (default: $MWPIPE_EXTRACT_LIMIT or 10)
    #[arg(long, value_name = "GIB", global = true)]
    extract_limit: Option<f64>,

    #[command(flatten)]
    paths: PathOptions,

    #[arg(long, value_name = "PATH", global = true, help_heading = AUTH)]
    api_key_file: Option<PathBuf>,
    /// read the key from the first line of stdin
    #[arg(long, global = true, help_heading = AUTH)]
    api_key_stdin: bool,

    #[command(subcommand)]
    command: Command,
}

/// The options of the install pipeline. `run` and `build-collection --install` use them.
#[derive(Debug, Clone, Args)]
struct InstallArgs {
    /// also run tes3cmd clean on the plugins of the collection
    #[arg(long)]
    clean: bool,
    /// also report textures that meshes use and nothing provides (the textures step)
    #[arg(long)]
    check_textures: bool,
    /// deprecated: use the command 'voices' after the run
    #[arg(long, hide = true)]
    voices: bool,
    /// change *.DDS texture names to lower case
    #[arg(long)]
    lowercase_dds: bool,
    /// auto: keep the load order of the collection, and use plox only if the collection has no load order or the
    /// overrides add plugins; collection: never sort; plox: always sort (only this mode applies plox_rules)
    #[arg(long, value_enum, default_value = "auto")]
    sort: SortMode,
    /// do the Lumenaire candle conversion (this needs the Enlightened Flames textures)
    #[arg(long)]
    enlightened_flames: bool,
    /// record types that delta_plugin does not merge
    #[arg(long, default_value = "Cell,Dialogue,DialogueInfo")]
    delta_skip: String,
}

impl InstallArgs {
    /// The default steps, with the optional steps that the flags select.
    fn steps(&self) -> Vec<Step> {
        let mut steps = default_steps();
        if self.clean {
            steps.push(Step::Clean);
        }
        if self.voices {
            steps.push(Step::Voices);
        }
        if self.check_textures {
            steps.push(Step::Textures);
        }
        steps
    }

    /// The pipeline options that these flags set.
    fn options(&self) -> Options {
        Options {
            lowercase_dds: self.lowercase_dds,
            sort_mode: self.sort,
            enlightened_flames: self.enlightened_flames,
            delta_skip: self.delta_skip.split(',').filter(|s| !s.is_empty()).map(String::from).collect(),
            ..Options::default()
        }
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// complete pipeline: fetch, download, install, configure, post-process
    Run(RunArgs),
    /// run only these steps on the existing openmw.cfg: sort, delta, groundcover, lightfix
    Postprocess {
        #[arg(long, value_enum, default_value = "auto")]
        sort: SortMode,
        #[arg(long)]
        enlightened_flames: bool,
    },
    /// remove identical archives from the downloads directory (this command obeys --dry-run)
    DedupeDownloads,
    /// make Voices of Vvardenfell files for the dialogue lines that have none, with the TTS servers in voices.toml
    /// (run it after 'run': it needs the installed collection with VoV)
    Voices {
        #[command(subcommand)]
        command: Option<VoicesCommand>,
    },
    /// deprecated: use 'voices export'
    #[command(hide = true)]
    ExportVoices {
        /// the ZIP file to write, or - for stdout
        file: String,
    },
    /// deprecated: use 'voices import'
    #[command(hide = true)]
    ImportVoices {
        /// the ZIP file to read, or - for stdin
        file: String,
    },
    /// change a list of mod URLs into a Nexus collection: download the mods, sort their plugins with plox, and
    /// upload the result as a draft collection on the account of the API key
    BuildCollection(BuildArgs),
}

/// The subcommands of `voices`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
enum VoicesCommand {
    /// make the files that are not in the cache, then put the files into GeneratedVoices/ (the default). With filters,
    /// make only the files that they select, and do not change the other files
    Generate(MakeArgs),
    /// write the files of the last 'voices generate' to a ZIP file, for 'voices import' on a computer without a
    /// TTS service
    Export {
        /// the ZIP file to write, or - for stdout
        file: String,
    },
    /// put the voices of a ZIP file of 'voices export' into the cache, then put them into GeneratedVoices/ as
    /// 'voices generate' does. This command does not use a TTS service. It needs the same collection and
    /// voices.toml as the computer that made the files
    Import {
        /// the ZIP file to read, or - for stdin
        file: String,
    },
    /// set the peak of the files in the cache to -1 dBFS (as the files that 'voices generate' makes now), then
    /// copy the changed files to GeneratedVoices/ again. Use it one time for the files of mwpipe 1.19 and
    /// earlier. This command does not use a TTS service
    Normalize,
    /// make the files that the filters select (at least one filter), and write them with an index.html to the folder
    /// VOICE_PREVIEW_DIR (default: ./voice-preview). This command replaces the contents of the folder. It does not
    /// change GeneratedVoices/. The files stay in the cache for 'voices generate'. With --dry-run, it only shows
    /// the texts
    #[command(group = ArgGroup::new("filter").args(FILTERS).required(true).multiple(true))]
    Preview(MakeArgs),
    /// remove the audio of the files that the filters select from the cache, thus the next 'voices generate' makes it
    /// again. The files stay in GeneratedVoices/ until then. With --dry-run, only show the files
    #[command(group = ArgGroup::new("what").args(FILTERS).arg("unused").required(true).multiple(true))]
    Forget(ForgetArgs),
    /// remove all LocalAI voice profiles that the key of mwpipe can see on the servers of [tts] in voices.toml,
    /// also the profiles that mwpipe did not make. The next 'voices generate' makes the profiles again
    PurgeProfiles,
}

/// The names of the arguments in `FilterArgs`.
const FILTERS: [&str; 6] = ["race", "sex", "actor", "line", "plugin", "keyword"];

/// The filters of the voices commands (ADR-0026). The user can give each flag more than one time.
#[derive(Debug, Clone, Default, PartialEq, Eq, Args)]
#[command(next_help_heading = "Filters (the same flag two times: OR; different flags: AND)")]
struct FilterArgs {
    /// a race ID, for example "dark elf": the files for its speakers, also the files of single characters
    #[arg(long, value_name = "RACE_ID")]
    race: Vec<String>,
    /// m or f: the files for speakers of this sex, also the files of single characters
    #[arg(long, value_name = "SEX", value_parser = ["m", "f"], ignore_case = true)]
    sex: Vec<String>,
    /// the ID of an NPC or a creature: the files that only this character uses
    #[arg(long, value_name = "ACTOR_ID")]
    actor: Vec<String>,
    /// the info ID of a dialogue line: all files of this line
    #[arg(long, value_name = "INFO_ID")]
    line: Vec<String>,
    /// the file name of a plugin: the files of the lines that this plugin adds first
    #[arg(long, value_name = "PLUGIN")]
    plugin: Vec<String>,
    /// words in the text, for example "Hla Oad": the files of the lines with these whole words. The filter searches the
    /// text of the load order, and not [overrides], [pronunciation] or the values of text macros
    #[arg(long, value_name = "WORDS")]
    keyword: Vec<String>,
}

/// The arguments of `voices generate` and `voices preview`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Args)]
struct MakeArgs {
    /// the most texts that this run makes, after the filters (0: no limit). This overrides limit in [lines] of
    /// voices.toml (ADR-0029)
    #[arg(long, value_name = "NUMBER")]
    limit: Option<usize>,
    #[command(flatten)]
    filter: FilterArgs,
}

/// The arguments of `voices forget`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Args)]
struct ForgetArgs {
    /// remove the audio that the current voices.toml and load order do not use, and not the audio of a filter. The
    /// values in [lines] do not matter. This also removes the audio of mods that are not in the load order now
    #[arg(long, conflicts_with_all = FILTERS)]
    unused: bool,
    /// also remove the selected files from GeneratedVoices/: the game does not play them until the next 'voices generate'
    #[arg(long, conflicts_with = "unused")]
    uninstall: bool,
    /// do not ask for a confirmation (the command asks before it removes audio that other files use, and with --unused)
    #[arg(long)]
    yes: bool,
    #[command(flatten)]
    filter: FilterArgs,
}

impl FilterArgs {
    fn filter(self) -> Filter {
        Filter {
            races: self.race,
            sexes: self.sex,
            actors: self.actor,
            lines: self.line,
            plugins: self.plugin,
            keywords: self.keyword,
        }
    }
}

/// The arguments of `run`.
#[derive(Debug, Args)]
struct RunArgs {
    /// collection URL, nxm://.../collections/... link, or slug[@revision] (default: $MWPIPE_COLLECTION, or the
    /// last fetched collection)
    collection: Option<String>,
    /// comma-separated list of these steps: fetch,download,install,configure,clean,sort,delta,groundcover,lightfix,textures
    #[arg(long, value_parser = parse_steps)]
    steps: Option<Steps>,
    /// steps to omit
    #[arg(long, value_parser = parse_steps)]
    skip: Option<Steps>,
    /// install the mods that are marked optional
    #[arg(long)]
    include_optional: bool,
    /// continue if some archives are missing
    #[arg(long)]
    allow_missing: bool,
    #[command(flatten)]
    install: InstallArgs,
}

#[derive(Debug, Clone, Args)]
struct BuildArgs {
    /// file with one mod URL on each line ('#' starts a comment), or - for stdin
    modlist: String,
    /// collection name, 3 to 36 characters (default: the file name of the mod list)
    #[arg(long)]
    name: Option<String>,
    /// short summary, maximum 255 characters
    #[arg(long, default_value = "", hide_default_value = true)]
    summary: String,
    #[arg(long, default_value = "", hide_default_value = true)]
    description: String,
    /// Nexus game domain (default: the domain in the URLs)
    #[arg(long)]
    game: Option<String>,
    /// add a new revision to this collection and do not create a new collection. Give the numeric ID, the slug
    /// (qheyjt), the slug and a revision (qheyjt@1) or the collection URL. The name comes from that collection,
    /// unless you give --name
    #[arg(long = "collection", alias = "collection-id", value_name = "COLLECTION")]
    collection_id: Option<String>,
    /// build the files and write them, but do not upload them
    #[arg(long)]
    no_upload: bool,
    /// output directory for collection.json, the bundle and load-order.txt (default: <state>/builds/<name>/out)
    #[arg(long, value_name = "PATH")]
    output_dir: Option<PathBuf>,
    /// omit the mods that mwpipe cannot resolve
    #[arg(long)]
    allow_missing: bool,
    /// do not upload. Install the built collection into your setup (ModData and openmw.cfg) with the steps of 'run',
    /// to test the mod list. The install options below apply only with --install
    #[arg(long)]
    install: bool,
    #[command(flatten, next_help_heading = "install options (with --install)")]
    options: InstallArgs,
}

impl BuildArgs {
    /// The options of build_collection. `text` is the mod list.
    fn build_options(&self) -> BuildOptions {
        let mut name = self.name.clone();
        if name.as_deref().is_none_or(str::is_empty) && self.collection_id.as_deref().is_none_or(str::is_empty) {
            name = Some(if self.modlist == "-" {
                "collection".to_string()
            } else {
                file_stem(std::path::Path::new(&self.modlist))
            });
        }
        BuildOptions {
            name,
            summary: self.summary.clone(),
            description: self.description.clone(),
            game: self.game.clone(),
            collection_id: self.collection_id.clone(),
            no_upload: self.no_upload,
            output_dir: self.output_dir.clone(),
            allow_missing: self.allow_missing,
            install_steps: self
                .install
                .then(|| self.options.steps().into_iter().filter(|s| *s != Step::Fetch).collect()),
            pipeline_options: self.options.options(),
        }
    }
}

/// The deprecated forms in a command line: (old form, new form). Users run old scripts: these forms still work.
fn deprecations(command: &Command) -> Vec<(&'static str, &'static str)> {
    let voices_step = |steps: &Option<Steps>, install: &InstallArgs| {
        install.voices || steps.as_ref().is_some_and(|s| s.0.contains(&Step::Voices))
    };
    match command {
        Command::ExportVoices { .. } => vec![("export-voices", "voices export")],
        Command::ImportVoices { .. } => vec![("import-voices", "voices import")],
        Command::Run(RunArgs { steps, install, .. }) if voices_step(steps, install) => {
            vec![("run --voices / --steps voices", "voices (after run)")]
        }
        Command::BuildCollection(build) if build.install && build.options.voices => {
            vec![("build-collection --install --voices", "voices (after build-collection --install)")]
        }
        _ => Vec::new(),
    }
}

/// True if the command writes its result on stdout (`voices export -`).
fn writes_stdout(command: &Command) -> bool {
    matches!(
        command,
        Command::Voices { command: Some(VoicesCommand::Export { file }) } | Command::ExportVoices { file }
            if file == voices::transfer::STDIO
    )
}

/// Run the command. A usage error stops clap with exit code 2; an error from `run` gives exit code 1.
fn main() -> std::result::Result<(), Report> {
    let cli = Cli::parse();
    init_logging(cli.verbose);
    util::enable_progress(cli.progress);
    let mut reports = Reports::stdout(cli.json).with_modifications(cli.show_modifications);
    run(cli, &mut reports).map_err(Report)?;
    reports.finish();
    Ok(())
}

/// The error that `main` returns. The runtime shows it with `Debug`: show the `Display` text of the error instead.
struct Report(Error);

impl fmt::Debug for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", util::printable(&self.0.to_string()))
    }
}

fn run(cli: Cli, reports: &mut Reports) -> Result<()> {
    for (old, new) in deprecations(&cli.command) {
        log::warn!("'{old}' is deprecated. Use '{new}'. A later version of mwpipe removes the old form.");
    }
    let settings = Settings::from_options(&cli.paths, cli.dry_run, cli.extract_limit)?;
    if let Command::BuildCollection(build) = &cli.command
        && build.modlist == "-"
        && cli.api_key_stdin
    {
        bail!("--api-key-stdin and a mod list on stdin both read stdin. Use a key file.");
    }
    if cli.json && writes_stdout(&cli.command) {
        bail!("--json and an export to stdout (-) both write stdout. Export to a file, or do not use --json.");
    }
    let client = client_factory(&cli, settings.extract_limit)?;

    match cli.command {
        Command::Postprocess { sort, enlightened_flames } => {
            let opts = Options { sort_mode: sort, enlightened_flames, ..Options::default() };
            Pipeline::new(settings, opts)?.run(&Step::POSTPROCESS, None, reports)
        }
        Command::DedupeDownloads => {
            let dry_run = settings.dry_run;
            let merged = DownloadCache::new(&settings).dedupe(None)?;
            log::info!("{} duplicate(s) {}", merged.len(), if dry_run { "found" } else { "removed" });
            Ok(())
        }
        Command::Voices { command: command @ (None | Some(VoicesCommand::Generate(_))) } => {
            let MakeArgs { limit, filter } = match command {
                Some(VoicesCommand::Generate(args)) => args,
                _ => MakeArgs::default(),
            };
            let options = Options { voices_filter: filter.filter(), voices_limit: limit, ..Options::default() };
            Pipeline::new(settings, options)?.run(&[Step::Voices], None, reports)
        }
        Command::Voices { command: Some(VoicesCommand::Export { file }) } | Command::ExportVoices { file } => {
            Workspace::new(settings, Options::default())?.export_voices(&file)
        }
        Command::Voices { command: Some(VoicesCommand::Import { file }) } | Command::ImportVoices { file } => {
            Workspace::new(settings, Options::default())?.import_voices(reports, &file)
        }
        Command::Voices { command: Some(VoicesCommand::Preview(args)) } => {
            let options = Options { voices_limit: args.limit, ..Options::default() };
            Workspace::new(settings, options)?.preview_voices(reports, &args.filter.filter())
        }
        Command::Voices { command: Some(VoicesCommand::Forget(args)) } => {
            let ForgetArgs { unused, uninstall, yes, filter } = args;
            let options = ForgetOptions { filter: filter.filter(), unused, uninstall, yes };
            Workspace::new(settings, Options::default())?.forget_voices(reports, &options)
        }
        Command::Voices { command: Some(VoicesCommand::PurgeProfiles) } => {
            Workspace::new(settings, Options::default())?.purge_voice_profiles()
        }
        Command::Voices { command: Some(VoicesCommand::Normalize) } => {
            Workspace::new(settings, Options::default())?.normalize_voices()
        }
        Command::BuildCollection(build) => cmd_build_collection(&settings, client()?, reports, &build),
        Command::Run(args) => cmd_run(settings, client, reports, args),
    }
}

/// The Nexus client, made only when a step needs it. The API key comes from stdin (read now) or from the key
/// file.
fn client_factory(cli: &Cli, download_limit: u64) -> Result<ClientFactory> {
    let stdin_key = if cli.api_key_stdin { Some(read_api_key(None, true)?) } else { None };
    let key_file = cli.api_key_file.clone();
    Ok(Box::new(move || -> Result<Rc<dyn Nexus>> {
        let key = match &stdin_key {
            Some(key) => key.clone(),
            None => read_api_key(key_file.as_deref(), false)?,
        };
        let nexus = NexusClient::new(&key).with_download_limit(download_limit);
        let user = nexus.user()?;
        log::info!("Nexus account: {}", user.name.as_deref().unwrap_or("(no name)"));
        Ok(Rc::new(nexus))
    }))
}

/// `build-collection`: read the mod list (`-`: stdin) and make the collection.
fn cmd_build_collection(
    settings: &Settings,
    client: Rc<dyn Nexus>,
    reports: &mut Reports,
    build: &BuildArgs,
) -> Result<()> {
    let text = if build.modlist == "-" {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        text
    } else {
        let path = PathBuf::from(&build.modlist);
        std::fs::read_to_string(&path).ctx(&path)?
    };
    let result = build_collection(settings, client, Rc::new(SystemRunner), reports, &text, &build.build_options())?;
    // through Value: its objects sort their keys
    let result = serde_json::to_value(&result).unwrap_or_default();
    log::info!("{}", serde_json::to_string_pretty(&result).unwrap_or_default());
    Ok(())
}

/// `run`: the steps of the arguments, without the skipped steps. Without a collection, use the collection that
/// the last run fetched.
fn cmd_run(settings: Settings, client: ClientFactory, reports: &mut Reports, args: RunArgs) -> Result<()> {
    let RunArgs { collection, steps, skip, include_optional, allow_missing, install } = args;
    let skip = skip.map(|s| s.0).unwrap_or_default();
    let mut steps: Vec<Step> = steps.map(|s| s.0).filter(|s| !s.is_empty()).unwrap_or_else(|| install.steps());
    steps.retain(|s| !skip.contains(s));
    let collection = collection.or_else(|| std::env::var("MWPIPE_COLLECTION").ok()).filter(|c| !c.is_empty());
    let reference = collection.map(|c| parse_collection_ref(&c, "morrowind")).transpose()?;
    if reference.is_none() {
        steps.retain(|s| *s != Step::Fetch); // use the collection fetched the last time
    }
    let opts = Options { include_optional, allow_missing, ..install.options() };
    Pipeline::new(settings, opts)?.with_client(client).run(&steps, reference.as_ref(), reports)?;
    log::info!("done");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    fn parse(args: &[&str]) -> std::result::Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("mwpipe").chain(args.iter().copied()))
    }

    #[test]
    fn steps_are_split_and_checked() {
        assert_eq!(parse_steps("fetch, download,,sort").unwrap().0, [Step::Fetch, Step::Download, Step::Sort]);
        let err = parse_steps("fetch,other,bogus").unwrap_err();
        assert!(err.contains("bogus, other"), "{err}");
    }

    #[rstest]
    #[case::unknown_step(&["run", "--steps", "bogus"])]
    #[case::missing_command(&[])]
    fn parser_rejects(#[case] args: &[&str]) {
        assert_eq!(parse(args).unwrap_err().exit_code(), 2);
    }

    #[test]
    fn parser_defaults() {
        let cli = parse(&["run"]).unwrap();
        assert!(!cli.dry_run);
        let Command::Run(RunArgs { skip, install, steps, .. }) = cli.command else { panic!("not run") };
        assert_eq!((install.sort, skip, steps), (SortMode::Auto, None, None));
        assert_eq!(install.options().delta_skip, ["Cell", "Dialogue", "DialogueInfo"]);
        assert_eq!(parse(&["--extract-limit", "3", "postprocess"]).unwrap().extract_limit, Some(3.0));
        // global options go before or after the command
        assert!(parse(&["postprocess", "--dry-run"]).unwrap().dry_run);
    }

    #[rstest]
    #[case::before(&["-v", "--dry-run", "--progress", "--json", "build-collection", "list.txt", "--install", "--voices"])]
    #[case::after(&["build-collection", "list.txt", "--install", "--voices", "-v", "--dry-run", "--progress", "--json"])]
    #[case::run(&["run", "--voices", "--verbose", "--dry-run", "--progress", "--json", "--show-modifications"])]
    #[case::voices(&["--show-modifications", "voices", "-v", "--dry-run", "--progress", "--json"])]
    fn global_options_go_before_or_after_the_command(#[case] args: &[&str]) {
        let cli = parse(args).unwrap();
        assert!(cli.verbose && cli.dry_run && cli.progress && cli.json);
        assert_eq!(cli.show_modifications, args.contains(&"--show-modifications"));
    }

    #[rstest]
    #[case::export_stdout(&["voices", "export", "-"], true)]
    #[case::old_export_stdout(&["export-voices", "-"], true)]
    #[case::export_file(&["voices", "export", "voices.zip"], false)]
    #[case::voices(&["voices"], false)]
    fn an_export_to_stdout_writes_stdout(#[case] args: &[&str], #[case] expected: bool) {
        assert_eq!(writes_stdout(&parse(args).unwrap().command), expected);
    }

    #[test]
    fn build_collection_install_passes_the_run_steps() {
        let build = |args: &[&str]| match parse(args).unwrap().command {
            Command::BuildCollection(build) => build.build_options(),
            _ => panic!("not build-collection"),
        };
        let first = build(&["build-collection", "list.txt", "--install", "--clean", "--sort", "plox"]);
        let expected: Vec<Step> =
            default_steps().into_iter().filter(|s| *s != Step::Fetch).chain([Step::Clean]).collect();
        assert_eq!(first.install_steps, Some(expected));
        assert_eq!(first.pipeline_options.sort_mode, SortMode::Plox);
        assert_eq!(first.name.as_deref(), Some("list"));
        let second = build(&["build-collection", "list.txt", "--collection-id", "42"]);
        assert_eq!((second.install_steps, second.name, second.collection_id.as_deref()), (None, None, Some("42")));
        assert_eq!(build(&["build-collection", "-"]).name.as_deref(), Some("collection"));
    }

    #[rstest]
    #[case::export(&["voices", "export", "-"], "-")]
    #[case::import(&["--dry-run", "voices", "import", "voices.zip"], "voices.zip")]
    #[case::old_export(&["export-voices", "-"], "-")]
    #[case::old_import(&["--dry-run", "import-voices", "voices.zip"], "voices.zip")]
    fn voices_transfer_commands_take_a_file(#[case] args: &[&str], #[case] expected: &str) {
        match parse(args).unwrap().command {
            Command::Voices { command: Some(VoicesCommand::Export { file } | VoicesCommand::Import { file }) }
            | Command::ExportVoices { file }
            | Command::ImportVoices { file } => assert_eq!(file, expected),
            _ => panic!("not a voices command"),
        }
        assert_eq!(parse(&args[..args.len() - 1]).unwrap_err().exit_code(), 2);
    }

    #[rstest]
    #[case::alone(&["voices"], None)]
    #[case::generate(&["voices", "generate", "--progress"], Some(VoicesCommand::Generate(MakeArgs::default())))]
    #[case::purge(&["--dry-run", "voices", "purge-profiles"], Some(VoicesCommand::PurgeProfiles))]
    #[case::normalize(&["--dry-run", "voices", "normalize"], Some(VoicesCommand::Normalize))]
    fn voices_generates_by_default(#[case] args: &[&str], #[case] expected: Option<VoicesCommand>) {
        let Command::Voices { command } = parse(args).unwrap().command else { panic!("not voices") };
        assert_eq!(command, expected);
    }

    /// `--limit` of `voices generate` and `voices preview`. None: a usage error.
    #[rstest]
    #[case::none(&["generate"], Some(None))]
    #[case::generate(&["generate", "--limit", "5"], Some(Some(5)))]
    #[case::no_limit(&["generate", "--limit", "0"], Some(Some(0)))]
    #[case::preview(&["preview", "--line", "1", "--limit", "5"], Some(Some(5)))]
    #[case::the_limit_is_not_a_filter(&["preview", "--limit", "5"], None)]
    #[case::negative(&["generate", "--limit=-1"], None)]
    #[case::forget_has_none(&["forget", "--line", "1", "--limit", "5"], None)]
    fn voices_commands_take_a_limit(#[case] args: &[&str], #[case] expected: Option<Option<usize>>) {
        let limit = match parse(&[&["voices"], args].concat()) {
            Ok(Cli { command: Command::Voices { command: Some(command) }, .. }) => match command {
                VoicesCommand::Generate(args) | VoicesCommand::Preview(args) => Some(args.limit),
                _ => panic!("no limit"),
            },
            Ok(_) => panic!("not a voices command"),
            Err(err) => {
                assert_eq!(err.exit_code(), 2);
                None
            }
        };
        assert_eq!(limit, expected);
    }

    /// The filters of `voices generate`, `voices preview` and `voices forget`. None: a usage error.
    #[rstest]
    #[case::line(&["preview", "--line", "123"], Some(&[("--line", "123")][..]))]
    #[case::two_lines(&["preview", "--line", "1", "--line", "2"], Some(&[("--line", "1"), ("--line", "2")][..]))]
    #[case::two_flags(&["preview", "--line", "1", "--actor", "a"], Some(&[("--line", "1"), ("--actor", "a")][..]))]
    #[case::preview_needs_a_filter(&["preview"], None)]
    #[case::generate_needs_none(&["generate"], Some(&[][..]))]
    #[case::race_and_sex(&["generate", "--race", "dark elf", "--sex", "M"], Some(&[("--race", "dark elf"), ("--sex", "M")][..]))]
    #[case::plugin(&["generate", "--plugin", "Mod.esp"], Some(&[("--plugin", "Mod.esp")][..]))]
    #[case::keyword(&["preview", "--keyword", "Hla Oad"], Some(&[("--keyword", "Hla Oad")][..]))]
    #[case::forget_unused_without_a_keyword(&["forget", "--unused", "--keyword", "a"], None)]
    #[case::forget(&["forget", "--actor", "a", "--uninstall", "--yes"], Some(&[("--actor", "a")][..]))]
    #[case::forget_unused(&["forget", "--unused", "--yes"], Some(&[][..]))]
    #[case::forget_needs_a_filter(&["forget", "--uninstall"], None)]
    #[case::forget_unused_without_a_filter(&["forget", "--unused", "--line", "1"], None)]
    #[case::forget_unused_without_uninstall(&["forget", "--unused", "--uninstall"], None)]
    #[case::unknown_sex(&["generate", "--sex", "x"], None)]
    #[case::export_has_none(&["export", "--line", "1", "-"], None)]
    fn voices_commands_take_filters(#[case] args: &[&str], #[case] expected: Option<&[(&str, &str)]>) {
        let filter = match parse(&[&["voices"], args].concat()) {
            Ok(Cli { command: Command::Voices { command: Some(command) }, .. }) => match command {
                VoicesCommand::Generate(args) | VoicesCommand::Preview(args) => Some(args.filter.filter()),
                VoicesCommand::Forget(args) => Some(args.filter.filter()),
                _ => panic!("no filters"),
            },
            Ok(_) => panic!("not a voices command"),
            Err(err) => {
                assert_eq!(err.exit_code(), 2);
                None
            }
        };
        assert_eq!(filter, expected.map(crate::voices::filter::tests::filter));
    }

    #[rstest]
    #[case::voices(&["voices"], &[])]
    #[case::run(&["run"], &[])]
    #[case::run_flag(&["run", "--voices"], &["run --voices / --steps voices"])]
    #[case::run_steps(&["run", "--steps", "sort,voices"], &["run --voices / --steps voices"])]
    #[case::build_install(&["build-collection", "l.txt", "--install", "--voices"], &["build-collection --install --voices"])]
    #[case::build_no_install(&["build-collection", "l.txt", "--voices"], &[])]
    #[case::export(&["export-voices", "-"], &["export-voices"])]
    #[case::import(&["import-voices", "-"], &["import-voices"])]
    fn old_voices_forms_are_deprecated(#[case] args: &[&str], #[case] expected: &[&str]) {
        let old: Vec<&str> = deprecations(&parse(args).unwrap().command).into_iter().map(|(old, _)| old).collect();
        assert_eq!(old, expected);
    }

    #[test]
    fn help_shows_only_the_new_voices_forms() {
        use clap::CommandFactory;
        let mut cli = Cli::command();
        let help = cli.render_long_help().to_string();
        assert!(help.contains("voices") && !help.contains("export-voices") && !help.contains("import-voices"));
        let run = cli.find_subcommand_mut("run").unwrap().render_long_help().to_string();
        assert!(!run.contains("--voices") && !run.contains("lightfix,voices"), "{run}");
    }

    /// A long help text (a `long_about`, or a doc comment with more than one paragraph) makes clap show the long
    /// layout for `--help`, with blank lines. All commands use the short layout.
    #[test]
    fn help_has_no_long_texts() {
        fn check(cmd: &clap::Command, path: &str) {
            assert!(cmd.get_long_about().is_none(), "long_about in '{path}'");
            for arg in cmd.get_arguments() {
                assert!(arg.get_long_help().is_none(), "long help of --{} in '{path}'", arg.get_id());
            }
            for sub in cmd.get_subcommands() {
                check(sub, &format!("{path} {}", sub.get_name()));
            }
        }
        use clap::CommandFactory;
        check(&Cli::command(), "mwpipe");
    }

    #[test]
    fn stdin_cannot_carry_key_and_mod_list() {
        let dir = crate::testutil::tmp();
        let (data, cfg) = (dir.path().join("data"), dir.path().join("openmw.cfg"));
        let args = [
            "mwpipe",
            "--data-dir",
            data.to_str().unwrap(),
            "--openmw-cfg",
            cfg.to_str().unwrap(),
            "--api-key-stdin",
            "build-collection",
            "-",
        ];
        let err = run(Cli::try_parse_from(args).unwrap(), &mut crate::testutil::no_reports()).unwrap_err();
        assert!(err.to_string().contains("both read stdin"), "{err}");
    }
}
