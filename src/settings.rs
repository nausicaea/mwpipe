//! Runtime settings. Every path comes from a CLI flag or an environment variable. No path is hardcoded.
//!
//! Priority for each value: command-line flag, then environment variable, then the default from
//! OPENMW_DATA_DIR / OPENMW_CONFIG_DIR. The code writes the paths without changes in openmw.cfg. Because of this,
//! the container must see the paths at the same location as the host (compose.yaml mounts them 1:1).
//!
//! The OpenMW files and the mwpipe files are separate. OpenMW side (OPENMW_DATA_DIR): the base game,
//! the extracted mods (ModData/) and the generated plugins (Generated/). openmw.cfg points to these.
//! mwpipe side, in the usual locations for each user:
//!
//!   cache   downloads/ (archives), md5-cache.json, plox/ (mlox rules), scratch/    you can delete it
//!   state   current collection, install manifest, openmw.cfg backups, builds/       if you delete it, you must install again
//!   config  overrides.json, lumenaire.toml                                          you edit it; mwpipe never writes it
//!
//! Outside Docker, these are the directories for each user (XDG on Linux, ~/Library on macOS). In Docker the
//! image sets MWPIPE_{CACHE,STATE,CONFIG}_DIR to /cache, /state (named volumes) and /config (read-only
//! files from compose.yaml's `configs:`).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{BufRead, IsTerminal};
use std::path::{Path, PathBuf};

use crate::archives::{DEFAULT_LIMIT, GIB};
use crate::bail;
use crate::util::{Context, Error, Result};

pub const SECRET_FILE: &str = "/run/secrets/nexus_api_key";
/// The Docker secret with the optional key of the TTS service (voices step).
pub const TTS_SECRET_FILE: &str = "/run/secrets/tts_api_key";
const APP: &str = "mwpipe";

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn home() -> PathBuf {
    env("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

/// A path from an environment variable: None if it is not set or empty. A leading "~" is the home directory.
pub fn env_path(name: &str) -> Option<PathBuf> {
    let value = env(name)?.trim().to_string();
    if value.is_empty() {
        return None;
    }
    match value.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => Some(home().join(rest.trim_start_matches('/'))),
        _ => Some(PathBuf::from(value)),
    }
}

/// The default directories of mwpipe outside Docker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserDirs {
    pub cache: PathBuf,
    pub state: PathBuf,
    pub config: PathBuf,
}

/// The default directories: XDG on Linux, ~/Library on macOS.
pub fn default_dirs() -> UserDirs {
    default_dirs_for(cfg!(target_os = "macos"), &home(), &env)
}

fn default_dirs_for(macos: bool, home: &Path, env: &dyn Fn(&str) -> Option<String>) -> UserDirs {
    if macos {
        let support = home.join("Library/Application Support").join(APP);
        return UserDirs { cache: home.join("Library/Caches").join(APP), state: support.clone(), config: support };
    }
    let xdg = |var: &str, fallback: &str| {
        let value = env(var).unwrap_or_default();
        let base = if Path::new(&value).is_absolute() { PathBuf::from(value) } else { home.join(fallback) }; // XDG: must be absolute
        base.join(APP)
    };
    UserDirs {
        cache: xdg("XDG_CACHE_HOME", ".cache"),
        state: xdg("XDG_STATE_HOME", ".local/state"),
        config: xdg("XDG_CONFIG_HOME", ".config"),
    }
}

const PATHS: &str = "paths (override environment variables)";

/// The path options of the command line. Each one is None if the flag is not given.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct PathOptions {
    #[arg(long, value_name = "PATH", global = true, help_heading = PATHS)]
    pub data_dir: Option<PathBuf>,
    #[arg(long, value_name = "PATH", global = true, help_heading = PATHS)]
    pub openmw_cfg: Option<PathBuf>,
    #[arg(long, value_name = "PATH", global = true, help_heading = PATHS)]
    pub morrowind_data: Option<PathBuf>,
    #[arg(long, value_name = "PATH", global = true, help_heading = PATHS)]
    pub mods_dir: Option<PathBuf>,
    #[arg(long, value_name = "PATH", global = true, help_heading = PATHS)]
    pub generated_dir: Option<PathBuf>,
    #[arg(long, value_name = "PATH", global = true, help_heading = PATHS)]
    pub cache_dir: Option<PathBuf>,
    #[arg(long, value_name = "PATH", global = true, help_heading = PATHS)]
    pub state_dir: Option<PathBuf>,
    #[arg(long, value_name = "PATH", global = true, help_heading = PATHS)]
    pub config_dir: Option<PathBuf>,
    #[arg(long, value_name = "PATH", global = true, help_heading = PATHS)]
    pub downloads_dir: Option<PathBuf>,
}

/// The paths and options of one run. Use `from_options` to build it from the flags and the environment.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub openmw_cfg: PathBuf,        // the openmw.cfg that OpenMW (and every tool) reads
    pub data_dir: PathBuf,          // root of everything mwpipe writes
    pub morrowind_data: PathBuf,    // vanilla "Data Files" (Morrowind.esm, Morrowind.bsa, ...)
    pub morrowind_ini: PathBuf,     // used to import fallback= values when openmw.cfg has none
    pub mods_dir: PathBuf,          // extracted mods, one directory per mod
    pub generated_dir: PathBuf,     // delta merge, groundcover, light fixes
    pub cache_dir: PathBuf,         // disposable: downloads, hashes, mlox rules, scratch space
    pub state_dir: PathBuf,         // collections, install manifest, cfg backups, builds
    pub config_dir: PathBuf,        // overrides.json, lumenaire.toml
    pub downloads_dir: PathBuf,     // archive cache (default: <cache>/downloads); drop manual downloads here
    pub overrides_file: PathBuf,    // optional per-mod tweaks, see docs/user-guide.md
    pub voice_preview_dir: PathBuf, // the files and index.html of `voices preview`
    pub dry_run: bool,
    pub extract_limit: u64, // bytes: the maximum extracted size of one archive
}

impl Settings {
    pub fn from_options(args: &PathOptions, dry_run: bool, extract_limit_gib: Option<f64>) -> Result<Settings> {
        let Some(data_dir) = args.data_dir.clone().or_else(|| env_path("OPENMW_DATA_DIR")) else {
            bail!("Set OPENMW_DATA_DIR (or --data-dir) to your OpenMW data directory.");
        };
        let cfg = match args.openmw_cfg.clone().or_else(|| env_path("OPENMW_CONFIG")) {
            Some(cfg) => cfg,
            None => match env_path("OPENMW_CONFIG_DIR") {
                Some(dir) => dir.join("openmw.cfg"),
                None => bail!("Set OPENMW_CONFIG_DIR (or --openmw-cfg) to the location of openmw.cfg."),
            },
        };
        let pick = |flag: &Option<PathBuf>, var: &str, default: PathBuf| {
            flag.clone().or_else(|| env_path(var)).unwrap_or(default)
        };
        let morrowind_data = pick(&args.morrowind_data, "MORROWIND_DATA_FILES", data_dir.join("Morrowind/Data Files"));
        let defaults = default_dirs();
        let cache_dir = pick(&args.cache_dir, "MWPIPE_CACHE_DIR", defaults.cache);
        let config_dir = pick(&args.config_dir, "MWPIPE_CONFIG_DIR", defaults.config);
        let ini_default = morrowind_data.parent().unwrap_or(Path::new("/")).join("Morrowind.ini");
        Ok(Settings {
            openmw_cfg: cfg,
            morrowind_ini: env_path("MORROWIND_INI").unwrap_or(ini_default),
            mods_dir: pick(&args.mods_dir, "MODS_DIR", data_dir.join("ModData")),
            generated_dir: pick(&args.generated_dir, "GENERATED_DIR", data_dir.join("Generated")),
            state_dir: pick(&args.state_dir, "MWPIPE_STATE_DIR", defaults.state),
            downloads_dir: pick(&args.downloads_dir, "DOWNLOADS_DIR", cache_dir.join("downloads")),
            overrides_file: env_path("MWPIPE_OVERRIDES").unwrap_or_else(|| config_dir.join("overrides.json")),
            voice_preview_dir: env_path("VOICE_PREVIEW_DIR").unwrap_or_else(|| PathBuf::from("voice-preview")),
            morrowind_data,
            cache_dir,
            config_dir,
            data_dir,
            dry_run,
            extract_limit: extract_limit(extract_limit_gib)?,
        })
    }

    /// The output of the voices step: the last data= directory, with the highest priority.
    pub fn voices_dir(&self) -> PathBuf {
        self.data_dir.join("GeneratedVoices")
    }

    /// The audio cache of the voices step.
    pub fn voices_cache(&self) -> PathBuf {
        self.cache_dir.join("voices")
    }

    /// The configuration of the voices step.
    pub fn voices_config(&self) -> PathBuf {
        self.config_dir.join("voices.toml")
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        for path in [&self.mods_dir, &self.generated_dir, &self.cache_dir, &self.state_dir, &self.downloads_dir] {
            fs::create_dir_all(path).ctx(path)?;
        }
        Ok(())
    }
}

/// The extraction limit in bytes, from --extract-limit or MWPIPE_EXTRACT_LIMIT (both in GiB). Default 10 GiB.
pub fn extract_limit(gib: Option<f64>) -> Result<u64> {
    extract_limit_from(gib, env("MWPIPE_EXTRACT_LIMIT").as_deref())
}

#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss)] // gib is > 0
fn extract_limit_from(gib: Option<f64>, env_text: Option<&str>) -> Result<u64> {
    let gib = match gib {
        Some(gib) => gib,
        None => match env_text.map(str::trim).filter(|t| !t.is_empty()) {
            None => DEFAULT_LIMIT as f64 / GIB as f64,
            Some(text) => text
                .parse()
                .map_err(|_| Error::new(format!("MWPIPE_EXTRACT_LIMIT must be a number of GiB, not {text:?}.")))?,
        },
    };
    if gib.is_nan() || gib <= 0.0 {
        bail!("The extraction limit must be more than 0 GiB.");
    }
    Ok((gib * GIB as f64) as u64)
}

/// Read the Nexus API key. The key does not appear on a command line.
///
/// Order: --api-key-file / NEXUS_API_KEY_FILE, Docker secret, NEXUS_API_KEY, stdin, prompt.
pub fn read_api_key(key_file: Option<&Path>, from_stdin: bool) -> Result<String> {
    let stdin = std::io::stdin();
    let tty = stdin.is_terminal();
    read_api_key_from(key_file, &env, Path::new(SECRET_FILE), from_stdin, &mut stdin.lock(), tty)
}

fn read_api_key_from(
    key_file: Option<&Path>,
    env: &dyn Fn(&str) -> Option<String>,
    secret_file: &Path,
    from_stdin: bool,
    stdin: &mut dyn BufRead,
    tty: bool,
) -> Result<String> {
    let files = [key_file.map(Path::to_path_buf), env_file(env, "NEXUS_API_KEY_FILE"), Some(secret_file.to_path_buf())];
    if let Some(key) = key_from(&files, env, "NEXUS_API_KEY")? {
        return check_key(&key);
    }
    if from_stdin {
        let mut line = String::new();
        stdin.read_line(&mut line)?;
        return check_key(line.trim());
    }
    if tty {
        let key = rpassword::prompt_password("Nexus Mods API key: ")?;
        return check_key(key.trim());
    }
    bail!(
        "No Nexus API key. Supply a key with a Docker secret, NEXUS_API_KEY_FILE, NEXUS_API_KEY \
         or --api-key-stdin. Alternatively, run interactively (docker compose run -it)."
    )
}

/// The path in an environment variable such as NEXUS_API_KEY_FILE. None if it is not set or empty.
fn env_file(env: &dyn Fn(&str) -> Option<String>, var: &str) -> Option<PathBuf> {
    env(var).map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// The first key in the files that exist (in this order), else the key in the environment variable `var`.
/// An empty file or value gives no key.
fn key_from(files: &[Option<PathBuf>], env: &dyn Fn(&str) -> Option<String>, var: &str) -> Result<Option<String>> {
    for path in files.iter().flatten().filter(|p| p.is_file()) {
        let key = fs::read_to_string(path).ctx(path)?.trim().to_string();
        if !key.is_empty() {
            return Ok(Some(key));
        }
    }
    Ok(env(var).map(|k| k.trim().to_string()).filter(|k| !k.is_empty()))
}

/// The keys of the TTS servers (voices step). `Debug` does not show them.
#[derive(Default, PartialEq, Eq)]
pub struct TtsKeys {
    /// The key without a name: the key of the first server (`[tts]` in voices.toml).
    pub first: Option<String>,
    /// Server name -> key (lines `name=key`).
    pub named: BTreeMap<String, String>,
}

impl std::fmt::Debug for TtsKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&String> = self.named.keys().collect();
        write!(f, "TtsKeys {{ first: {}, named: {names:?} }}", self.first.is_some())
    }
}

impl TtsKeys {
    /// Parse the text of a key file: one key (the key of the first server), or lines `name=key`, or both. Empty
    /// lines and lines that start with `#` are not keys.
    fn parse(text: &str) -> Result<TtsKeys> {
        let mut keys = TtsKeys::default();
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let (name, key) = match line.split_once('=') {
                Some((name, key)) => (Some(name.trim()), key.trim()),
                None => (None, line),
            };
            if key.is_empty() || key.chars().any(char::is_whitespace) {
                bail!("A TTS API key is empty or has whitespace.");
            }
            let old = match name {
                Some("") => bail!("A line 'name=key' of the TTS API keys has no name."),
                Some(name) => keys.named.insert(name.to_string(), key.to_string()),
                None => keys.first.replace(key.to_string()),
            };
            if old.is_some() {
                bail!("The TTS API keys have two keys for one server. Write each server on one line.");
            }
        }
        Ok(keys)
    }

    /// The key of each server: server name -> key. The first name is the first server. A server without a
    /// key gets none. Log the names that are not servers: the key goes to no server.
    pub fn for_servers(&self, names: &[String]) -> HashMap<String, String> {
        let mut keys: HashMap<String, String> =
            self.named.iter().filter(|(n, _)| names.contains(n)).map(|(n, k)| (n.clone(), k.clone())).collect();
        if let (Some(first), Some(key)) = (names.first(), &self.first) {
            keys.entry(first.clone()).or_insert_with(|| key.clone());
        }
        for name in self.named.keys().filter(|n| !names.contains(n)) {
            log::warn!("voices: the TTS API keys have a key for {name}, but voices.toml has no server with that name");
        }
        keys
    }
}

/// Read the optional keys of the TTS servers (voices step). The keys do not appear on a command line.
///
/// Order: TTS_API_KEY_FILE, Docker secret, TTS_API_KEY. No key is not an error: many servers need none.
pub fn read_tts_keys() -> Result<TtsKeys> {
    read_tts_keys_from(&env, Path::new(TTS_SECRET_FILE))
}

fn read_tts_keys_from(env: &dyn Fn(&str) -> Option<String>, secret_file: &Path) -> Result<TtsKeys> {
    let files = [env_file(env, "TTS_API_KEY_FILE"), Some(secret_file.to_path_buf())];
    match key_from(&files, env, "TTS_API_KEY")? {
        Some(text) => TtsKeys::parse(&text),
        None => Ok(TtsKeys::default()),
    }
}

fn check_key(key: &str) -> Result<String> {
    if key.is_empty() || key.chars().any(char::is_whitespace) {
        bail!("The Nexus API key is empty or has whitespace.");
    }
    Ok(key.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::dir;
    use crate::testutil::{settings, touch};
    use rstest::rstest;
    use std::collections::HashMap;
    use tempfile::TempDir;

    #[test]
    fn linux_defaults_follow_xdg() {
        let vars = HashMap::from([
            ("XDG_CACHE_HOME", "/xdg/cache"),
            ("XDG_STATE_HOME", "relative/ignored"),
            ("XDG_CONFIG_HOME", ""),
        ]);
        let env = |name: &str| vars.get(name).map(ToString::to_string);
        assert_eq!(
            default_dirs_for(false, Path::new("/home/u"), &env),
            UserDirs {
                cache: PathBuf::from("/xdg/cache/mwpipe"),
                state: PathBuf::from("/home/u/.local/state/mwpipe"),
                config: PathBuf::from("/home/u/.config/mwpipe"),
            }
        );
    }

    #[test]
    fn macos_defaults() {
        let dirs = default_dirs_for(true, Path::new("/Users/u"), &|_| None);
        assert_eq!(dirs.cache, PathBuf::from("/Users/u/Library/Caches/mwpipe"));
        assert_eq!(dirs.state, dirs.config);
        assert_eq!(dirs.state, PathBuf::from("/Users/u/Library/Application Support/mwpipe"));
    }

    #[rstest]
    fn openmw_and_mwpipe_files_are_separate(dir: TempDir) {
        let s = settings(dir.path());
        let t = dir.path();
        assert_eq!(s.downloads_dir, t.join("cache/downloads"));
        assert_eq!(s.overrides_file, t.join("config/overrides.json"));
        assert_eq!((s.mods_dir.clone(), s.generated_dir.clone()), (t.join("data/ModData"), t.join("data/Generated")));
        for path in [&s.downloads_dir, &s.state_dir, &s.config_dir, &s.cache_dir] {
            assert!(!path.starts_with(&s.data_dir));
        }
    }

    #[rstest]
    #[case::default(None, Some(""), 10 << 30)]
    #[case::flag(Some(0.5), None, 1 << 29)]
    #[case::environment(None, Some("25"), 25 << 30)]
    #[case::flag_has_priority(Some(2.0), Some("25"), 2 << 30)]
    fn limit_from_flag_and_environment(#[case] flag: Option<f64>, #[case] env: Option<&str>, #[case] expected: u64) {
        assert_eq!(extract_limit_from(flag, env).unwrap(), expected);
    }

    #[rstest]
    fn bad_limit_in_environment(#[values("lots", "0", "-1", "NaN")] bad: &str) {
        assert!(extract_limit_from(None, Some(bad)).is_err());
    }

    fn key(
        key_file: Option<&Path>,
        vars: &[(&str, String)],
        secret: &Path,
        stdin: &str,
        from_stdin: bool,
        tty: bool,
    ) -> Result<String> {
        let vars: HashMap<String, String> = vars.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        let env = move |name: &str| vars.get(name).cloned();
        read_api_key_from(key_file, &env, secret, from_stdin, &mut stdin.as_bytes(), tty)
    }

    /// The key sources of one case. A text is the content of the source.
    #[derive(Default)]
    struct Sources {
        file: Option<&'static str>,
        env_file: Option<&'static str>,
        secret: Option<&'static str>,
        env: Option<&'static str>,
        stdin: Option<&'static str>,
    }

    #[rstest]
    #[case::file_is_first(Sources { file: Some("a\n"), env_file: Some("b"), secret: Some("c"), env: Some("d"), ..Sources::default() }, Ok("a"))]
    #[case::env_file_is_second(Sources { env_file: Some("b"), secret: Some("c"), env: Some("d"), ..Sources::default() }, Ok("b"))]
    #[case::secret_is_third(Sources { secret: Some("c"), env: Some("d"), ..Sources::default() }, Ok("c"))]
    #[case::env_is_fourth(Sources { env: Some("d"), ..Sources::default() }, Ok("d"))]
    #[case::empty_file_is_ignored(Sources { file: Some("\n"), env: Some("d"), ..Sources::default() }, Ok("d"))]
    #[case::first_line_of_stdin(Sources { stdin: Some("e\nsecond line\n"), ..Sources::default() }, Ok("e"))]
    #[case::two_words(Sources { file: Some("two words"), ..Sources::default() }, Err("is empty or has whitespace"))]
    #[case::no_source(Sources::default(), Err("No Nexus API key"))]
    fn key_sources_in_order(dir: TempDir, #[case] sources: Sources, #[case] expected: std::result::Result<&str, &str>) {
        let write = |name: &str, text: Option<&str>| text.map(|t| touch(&dir.path().join(name), t.as_bytes()));
        let file = write("file", sources.file);
        let env_file = write("env-file", sources.env_file);
        let secret = write("secret", sources.secret).unwrap_or_else(|| dir.path().join("no-secret"));
        let vars: Vec<(&str, String)> = [
            sources.env.map(|key| ("NEXUS_API_KEY", key.to_string())),
            env_file.map(|path| ("NEXUS_API_KEY_FILE", path.display().to_string())),
        ]
        .into_iter()
        .flatten()
        .collect();
        let stdin = sources.stdin.unwrap_or_default();
        match (key(file.as_deref(), &vars, &secret, stdin, sources.stdin.is_some(), false), expected) {
            (Ok(key), Ok(expected)) => assert_eq!(key, expected),
            (Err(err), Err(message)) => assert!(err.to_string().contains(message), "{err}"),
            (other, _) => panic!("unexpected result {other:?}"),
        }
    }

    #[rstest]
    #[case::none(&[], false, None)]
    #[case::env(&[("TTS_API_KEY", " from-env ")], false, Some("from-env"))]
    #[case::secret(&[("TTS_API_KEY", "from-env")], true, Some("from-secret"))]
    #[case::env_file(&[("TTS_API_KEY_FILE", "envfile")], true, Some("from-env-file"))]
    #[case::empty_env_file(&[("TTS_API_KEY_FILE", "empty"), ("TTS_API_KEY", "from-env")], false, Some("from-env"))]
    fn tts_key_sources_in_order(
        dir: TempDir,
        #[case] vars: &[(&str, &str)],
        #[case] secret: bool,
        #[case] expected: Option<&str>,
    ) {
        let t = dir.path();
        touch(&t.join("envfile"), b"from-env-file\n");
        touch(&t.join("empty"), b"\n");
        let secret = if secret { touch(&t.join("secret"), b"from-secret") } else { t.join("no-secret") };
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| {
                (k.to_string(), if k.ends_with("_FILE") { t.join(v).display().to_string() } else { v.to_string() })
            })
            .collect();
        let env = move |name: &str| vars.get(name).cloned();
        assert_eq!(read_tts_keys_from(&env, &secret).unwrap().first.as_deref(), expected);
    }

    #[rstest]
    fn tts_key_with_whitespace_is_an_error(dir: TempDir) {
        let secret = touch(&dir.path().join("secret"), b"two words");
        assert!(read_tts_keys_from(&|_: &str| None, &secret).is_err());
    }

    #[rstest]
    #[case::one_key("k1\n", Some("k1"), &[])]
    #[case::named("# servers\nlocal = k1\n\nfederated=k2\n", None, &[("local", "k1"), ("federated", "k2")])]
    #[case::both("k1\nfederated=k2", Some("k1"), &[("federated", "k2")])]
    fn tts_key_file_lines(#[case] text: &str, #[case] first: Option<&str>, #[case] named: &[(&str, &str)]) {
        let keys = TtsKeys::parse(text).unwrap();
        assert_eq!(keys.first.as_deref(), first);
        let named: BTreeMap<String, String> = named.iter().map(|(n, k)| (n.to_string(), k.to_string())).collect();
        assert_eq!(keys.named, named);
    }

    #[rstest]
    #[case::two_first("k1\nk2")]
    #[case::two_named("a=k1\na=k2")]
    #[case::no_name("=k1")]
    #[case::no_key("a=")]
    #[case::space("a=k 1")]
    fn invalid_tts_key_files(#[case] text: &str) {
        assert!(TtsKeys::parse(text).is_err());
    }

    #[test]
    fn tts_keys_go_only_to_their_servers() {
        let keys = TtsKeys::parse("k1\nfederated=k2\nold=k3").unwrap();
        let names = ["localhost".to_string(), "federated".to_string(), "third".to_string()];
        let (map, logs) = crate::util::capture_logs(|| keys.for_servers(&names));
        let expected = HashMap::from([("localhost".to_string(), "k1".to_string()), ("federated".into(), "k2".into())]);
        assert_eq!(map, expected);
        let logs: String = logs.into_iter().map(|(_, line)| line).collect();
        assert!(logs.contains("old") && !logs.contains("k3"), "{logs}");
        assert!(!format!("{keys:?}").contains("k1"));
        // a named key of the first server is stronger than the key without a name
        let keys = TtsKeys::parse("k1\nlocalhost=k0").unwrap();
        assert_eq!(keys.for_servers(&names[..1])["localhost"], "k0");
    }
}
