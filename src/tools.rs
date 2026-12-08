//! Wrappers for the external tools in the image.
//!
//! All tools read the same openmw.cfg. The code exports OPENMW_CONFIG for every tool. It also gives the path
//! to a tool if the tool has a flag for it. To set the location of a tool outside the container, use environment
//! variables (PLOX_BIN, DELTA_PLUGIN_BIN, ...).

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::bail;
use crate::mlox;
use crate::util::{Context, Result, file_name, remove_tree, which};

pub const DELTA_OUTPUT: &str = "delta-merged.omwaddon";
pub const GROUNDCOVER_DELETED: &str = "deleted_groundcover.omwaddon";
pub const GROUNDCOVER_PLUGIN: &str = "groundcover.omwaddon";
pub const LIGHTS_OUTPUT: &str = "Lumenaire.omwaddon";
pub const GENERATED_CONTENT: &[&str] = &[DELTA_OUTPUT, GROUNDCOVER_DELETED, LIGHTS_OUTPUT];
/// Read by plox next to the downloaded mlox_base/mlox_user, never overwritten.
pub const PLOX_USER_RULES: &str = "mlox_my_rules.txt";

/// The program of a tool: the environment variable, if it is set, or the name in PATH.
pub fn bin(tool: &str) -> String {
    let (var, default) = match tool {
        "plox" => ("PLOX_BIN", "plox"),
        "delta" => ("DELTA_PLUGIN_BIN", "delta_plugin"),
        "gocoverify" => ("GOCOVERIFY_BIN", "gocoverify"),
        "lumenaire" => ("LUMENAIRE_BIN", "lumenaire"),
        "tes3cmd" => ("TES3CMD_BIN", "tes3cmd"),
        other => (other, other),
    };
    std::env::var(var).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| default.to_string())
}

/// Runs an external tool. Tests replace it.
pub trait Runner {
    /// Run `cmd` in `cwd` with OPENMW_CONFIG=`cfg` and RUST_LOG_STYLE=never. In a dry run, only log the command.
    fn run(&self, cmd: &[String], cfg: &Path, cwd: &Path, dry_run: bool) -> Result<()>;
}

/// Runs the tools as processes.
pub struct SystemRunner;

impl Runner for SystemRunner {
    fn run(&self, cmd: &[String], cfg: &Path, cwd: &Path, dry_run: bool) -> Result<()> {
        if which(&cmd[0]).is_none() {
            bail!("{} is not installed (do you run mwpipe inside the container?)", cmd[0]);
        }
        log::info!("$ {}", cmd.join(" "));
        if dry_run {
            return Ok(());
        }
        // Some tools (tes3cmd) find their folders from $PWD, not from the real working directory.
        let pwd = fs::canonicalize(cwd).ctx(cwd)?;
        let status = Command::new(&cmd[0])
            .args(&cmd[1..])
            .current_dir(&pwd)
            .env("PWD", &pwd)
            .env("OPENMW_CONFIG", cfg)
            // The tools that use env_logger (plox) do not write ANSI colour codes to the log.
            .env("RUST_LOG_STYLE", "never")
            .status()
            .map_err(|err| crate::util::Error::new(format!("{}: {err}", cmd[0])))?;
        if !status.success() {
            let code = status.code().map_or_else(|| "a signal".to_string(), |c| c.to_string());
            bail!("{} failed with exit code {code}", file_name(Path::new(&cmd[0])));
        }
        Ok(())
    }
}

fn strings(parts: &[&str]) -> Vec<String> {
    parts.iter().map(std::string::ToString::to_string).collect()
}

fn path(p: &Path) -> String {
    p.display().to_string()
}

/// Extra flags from an environment variable, for example LUMENAIRE_ARGS="--negative-lights preserve".
fn extra(var: &str) -> Vec<String> {
    std::env::var(var).ok().and_then(|v| shlex::split(&v)).unwrap_or_default()
}

/// Sort the load order with plox and the pinned mlox rules of `source` (ADR 0010).
pub fn plox_sort(
    runner: &dyn Runner,
    cfg: &Path,
    work_dir: &Path,
    dry_run: bool,
    rules: &[String],
    source: &dyn mlox::Source,
) -> Result<()> {
    log::info!("plox uses the mlox rules {}", source.describe());
    // plox reads the rules from ./mlox. Run it from a persistent (cache) directory.
    if !dry_run {
        let rules_dir = work_dir.join("mlox");
        fs::create_dir_all(&rules_dir).ctx(&rules_dir)?;
        source.provide(&rules_dir)?;
        let rules_file = rules_dir.join(PLOX_USER_RULES);
        if rules.is_empty() {
            let _ = fs::remove_file(&rules_file);
        } else {
            fs::write(&rules_file, rules.join("\n\n") + "\n").ctx(&rules_file)?;
        }
    }
    // --log-level warn: plox logs only warnings and errors.
    // --no-download: plox uses the pinned rules, not the newest rules of the internet
    let cmd = [bin("plox")]
        .into_iter()
        .chain(strings(&["--non-interactive", "--log-level", "warn", "--game", "openmw", "sort", "--no-download"]))
        .collect::<Vec<_>>();
    runner.run(&cmd, cfg, work_dir, dry_run)
}

pub fn delta_merge(runner: &dyn Runner, cfg: &Path, out_dir: &Path, skip: &[String], dry_run: bool) -> Result<()> {
    let mut cmd = vec![bin("delta"), "-c".into(), path(cfg), "merge".into()];
    for record in skip {
        cmd.extend(["--skip".to_string(), record.clone()]);
    }
    cmd.push(path(&out_dir.join(DELTA_OUTPUT)));
    runner.run(&cmd, cfg, out_dir, dry_run)
}

/// Change static grass to OpenMW groundcover. Write both plugins and a meshes/ folder to out_dir.
pub fn gocoverify(runner: &dyn Runner, cfg: &Path, out_dir: &Path, dry_run: bool) -> Result<()> {
    let mut cmd = vec![bin("gocoverify"), "--openmw-config".into(), path(cfg), "--output-dir".into(), path(out_dir)];
    cmd.extend(extra("GOCOVERIFY_ARGS"));
    runner.run(&cmd, cfg, out_dir, dry_run)
}

/// Light fixes (Go port of waza_lightfixes). Write Lumenaire.omwaddon (and Meshes/ with -ef).
pub fn lumenaire(
    runner: &dyn Runner,
    cfg: &Path,
    out_dir: &Path,
    settings: &Path,
    enlightened_flames: bool,
    dry_run: bool,
) -> Result<()> {
    let mut cmd = vec![
        bin("lumenaire"),
        "--config".into(),
        path(settings),
        "--openmw-config".into(),
        path(cfg),
        "--output-dir".into(),
        path(out_dir),
    ];
    if enlightened_flames {
        cmd.push("--enlightened-flames".into());
    }
    cmd.extend(extra("LUMENAIRE_ARGS"));
    runner.run(&cmd, cfg, out_dir, dry_run)
}

/// Clean the plugins in place with `tes3cmd clean`. The originals go to `backup_dir`.
///
/// tes3cmd finds masters only in a "Data Files" folder next to a Morrowind.ini. Because of this, the code
/// makes a fake Morrowind install from symlinks in `workspace` (which also keeps its cache).
/// Return the plugins that changed.
pub fn tes3cmd_clean(
    runner: &dyn Runner,
    plugins: &[PathBuf],
    all_plugins: &[PathBuf],
    workspace: &Path,
    backup_dir: &Path,
    dry_run: bool,
) -> Result<Vec<PathBuf>> {
    let data_files = workspace.join("Data Files");
    remove_tree(&data_files)?;
    fs::create_dir_all(&data_files).ctx(&data_files)?;
    fs::write(workspace.join("Morrowind.ini"), "[Game Files]\n").ctx(workspace)?;
    for plugin in all_plugins {
        let link = data_files.join(plugin.file_name().unwrap_or_default());
        let _ = fs::remove_file(&link);
        symlink(plugin, &link).ctx(&link)?;
    }
    let mut changed = Vec::new();
    for plugin in plugins {
        let name = file_name(plugin);
        if name.contains(['*', '?']) {
            // tes3cmd expands such a name with Perl's glob, which can select other plugins
            log::warn!("not cleaning {name}: tes3cmd reads '*' and '?' in a plugin name as a pattern");
            continue;
        }
        let work = data_files.join(&name);
        let _ = fs::remove_file(&work);
        fs::copy(plugin, &work).ctx(plugin)?;
        // "--": a plugin name that starts with "-" is a file, not an option
        let cmd = [bin("tes3cmd"), "clean".into(), "--overwrite".into(), "--".into(), name];
        runner.run(&cmd, workspace, &data_files, dry_run)?;
        if !dry_run && fs::read(&work).ctx(&work)? != fs::read(plugin).ctx(plugin)? {
            fs::create_dir_all(backup_dir).ctx(backup_dir)?;
            fs::copy(plugin, backup_dir.join(plugin.file_name().unwrap_or_default())).ctx(plugin)?;
            fs::copy(&work, plugin).ctx(plugin)?;
            changed.push(plugin.clone());
        }
        fs::remove_file(&work).ctx(&work)?;
        symlink(plugin, &work).ctx(&work)?;
    }
    remove_tree(&data_files)?;
    Ok(changed)
}

/// Encode audio (any format that ffmpeg reads) as a voice file of Morrowind: MP3, mono, CBR, 44 100 Hz.
///
/// Write a temporary file next to `target`, then rename it. Thus a stopped run leaves no damaged file.
pub fn encode_mp3(audio: &[u8], target: &Path, bitrate: &str) -> Result<()> {
    let program = bin("ffmpeg");
    if which(&program).is_none() {
        bail!("{program} is not installed (do you run mwpipe inside the container?)");
    }
    let dir = target.parent().unwrap_or(Path::new("."));
    let input = tempfile::NamedTempFile::new_in(dir).ctx(dir)?;
    fs::write(input.path(), audio).ctx(input.path())?;
    let tmp = target.with_extension("tmp.mp3");
    let output = Command::new(&program)
        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(input.path())
        .args(["-ac", "1", "-ar", "44100", "-codec:a", "libmp3lame", "-b:a", bitrate])
        .arg(&tmp)
        .output()
        .map_err(|err| crate::util::Error::new(format!("{program}: {err}")))?;
    if !output.status.success() {
        let _ = fs::remove_file(&tmp);
        let text = String::from_utf8_lossy(&output.stderr).trim().to_string();
        match text.is_empty() {
            true => bail!("ffmpeg failed with exit code {:?}", output.status.code()),
            false => bail!("ffmpeg: {text}"),
        }
    }
    fs::rename(&tmp, target).ctx(target)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::testutil::dir;
    use crate::testutil::touch;
    use rstest::rstest;
    use std::cell::RefCell;
    use tempfile::TempDir;

    /// A `Runner` that calls a closure and records each command.
    pub struct FnRunner<F: Fn(&[String], &Path, &Path) -> Result<()>> {
        pub f: F,
        pub calls: RefCell<Vec<Vec<String>>>,
    }

    impl<F: Fn(&[String], &Path, &Path) -> Result<()>> FnRunner<F> {
        pub fn new(f: F) -> Self {
            FnRunner { f, calls: RefCell::new(Vec::new()) }
        }

        pub fn names(&self) -> Vec<String> {
            self.calls.borrow().iter().map(|c| file_name(Path::new(&c[0]))).collect()
        }
    }

    impl<F: Fn(&[String], &Path, &Path) -> Result<()>> Runner for FnRunner<F> {
        fn run(&self, cmd: &[String], cfg: &Path, cwd: &Path, _dry_run: bool) -> Result<()> {
            self.calls.borrow_mut().push(cmd.to_vec());
            (self.f)(cmd, cfg, cwd)
        }
    }

    #[rstest]
    fn changed_plugin_is_backed_up_and_replaced(dir: TempDir) {
        let t = dir.path();
        let changed = touch(&t.join("mods/Changed.esp"), b"old");
        let same = touch(&t.join("mods/Same.esp"), b"same");
        let master = touch(&t.join("mods/Master.esm"), b"m");
        let runner = FnRunner::new(|cmd: &[String], _: &Path, cwd: &Path| {
            if cmd.last().unwrap() == "Changed.esp" {
                fs::write(cwd.join("Changed.esp"), "cleaned").unwrap();
            }
            Ok(())
        });
        let all = [changed.clone(), same.clone(), master];
        let result =
            tes3cmd_clean(&runner, &[changed.clone(), same.clone()], &all, &t.join("ws"), &t.join("backup"), false)
                .unwrap();
        assert_eq!(result, vec![changed.clone()]);
        assert_eq!(fs::read(&changed).unwrap(), b"cleaned");
        assert_eq!(fs::read(t.join("backup/Changed.esp")).unwrap(), b"old");
        assert!(!t.join("backup/Same.esp").exists());
        assert_eq!(fs::read(&same).unwrap(), b"same");
        assert_eq!(runner.calls.borrow().len(), 2);
        assert!(!t.join("ws/Data Files").exists());
        assert!(t.join("ws/Morrowind.ini").exists());
    }

    #[rstest]
    #[case::option_like("--output-dir=evil.esp", true)]
    #[case::dash("-x.esp", true)]
    #[case::glob_star("*.esp", false)]
    #[case::glob_question("A?.esp", false)]
    fn plugin_names_are_not_options_or_patterns(#[case] name: &str, #[case] cleaned: bool, dir: TempDir) {
        let t = dir.path();
        let plugin = touch(&t.join("mods").join(name), b"old");
        let runner = FnRunner::new(|_: &[String], _: &Path, _: &Path| Ok(()));
        let plugins = std::slice::from_ref(&plugin);
        let (result, logs) =
            crate::util::capture_logs(|| tes3cmd_clean(&runner, plugins, plugins, &t.join("ws"), &t.join("b"), false));
        result.unwrap();
        let calls = runner.calls.borrow();
        if cleaned {
            assert_eq!(calls[0][1..], ["clean", "--overwrite", "--", name]);
        } else {
            assert!(calls.is_empty());
            assert!(logs.iter().any(|(level, line)| *level == log::Level::Warn && line.contains(name)));
        }
    }

    #[rstest]
    fn system_runner_sets_pwd_to_the_working_directory(dir: TempDir) {
        let cwd = dir.path().join("work");
        fs::create_dir(&cwd).unwrap();
        let cmd: Vec<String> = ["sh", "-c", r#"printf %s "$PWD" > pwd.txt"#].map(String::from).to_vec();
        SystemRunner.run(&cmd, Path::new("openmw.cfg"), &cwd, false).unwrap();
        let pwd = fs::read_to_string(cwd.join("pwd.txt")).unwrap();
        assert_eq!(Path::new(&pwd), fs::canonicalize(&cwd).unwrap());
    }

    #[rstest]
    fn system_runner_disables_log_colours(dir: TempDir) {
        let cmd: Vec<String> = ["sh", "-c", r#"printf %s "$RUST_LOG_STYLE" > style.txt"#].map(String::from).to_vec();
        SystemRunner.run(&cmd, Path::new("openmw.cfg"), dir.path(), false).unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("style.txt")).unwrap(), "never");
    }

    #[rstest]
    fn dry_run_changes_nothing(dir: TempDir) {
        let t = dir.path();
        let plugin = touch(&t.join("mods/A.esp"), b"old");
        let runner = FnRunner::new(|_: &[String], _: &Path, _: &Path| Ok(()));
        let result = tes3cmd_clean(
            &runner,
            std::slice::from_ref(&plugin),
            std::slice::from_ref(&plugin),
            &t.join("ws"),
            &t.join("backup"),
            true,
        )
        .unwrap();
        assert_eq!(result, [] as [PathBuf; 0]);
        assert_eq!(fs::read(&plugin).unwrap(), b"old");
        assert!(!t.join("backup").exists());
    }

    #[rstest]
    fn rules_file_written_and_removed(dir: TempDir) {
        let runner = FnRunner::new(|_: &[String], _: &Path, _: &Path| Ok(()));
        let work = dir.path().join("work");
        let cfg = dir.path().join("openmw.cfg");
        let source = crate::mlox::tests::NoRules;
        plox_sort(&runner, &cfg, &work, false, &["[Order]\na.esm\nb.esm".to_string()], &source).unwrap();
        let rules = work.join("mlox").join(PLOX_USER_RULES);
        assert_eq!(fs::read_to_string(&rules).unwrap(), "[Order]\na.esm\nb.esm\n");
        plox_sort(&runner, &cfg, &work, false, &[], &source).unwrap();
        assert!(!rules.exists());
        let expected = ["--non-interactive", "--log-level", "warn", "--game", "openmw", "sort", "--no-download"];
        assert_eq!(runner.calls.borrow()[0][1..], expected.map(String::from));
    }

    /// A WAV file: 0.1 s of stereo silence at 24 000 Hz, as a TTS service can send it.
    fn wav() -> Vec<u8> {
        let data = vec![0u8; 2400 * 4];
        let mut out = b"RIFF".to_vec();
        out.extend((36 + data.len() as u32).to_le_bytes());
        out.extend(b"WAVEfmt ");
        for value in [16u32, 0x0002_0001, 24000, 96000, 0x0010_0004] {
            out.extend(value.to_le_bytes());
        }
        out.extend(b"data");
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
        out
    }

    #[rstest]
    fn encode_mp3_writes_the_file_or_nothing(dir: TempDir) {
        if which(&bin("ffmpeg")).is_none() {
            return; // the container has ffmpeg; a development computer possibly not
        }
        let target = dir.path().join("x.mp3");
        encode_mp3(&wav(), &target, "64k").unwrap();
        let data = fs::read(&target).unwrap();
        assert!(data.starts_with(b"ID3") || data.starts_with(&[0xff, 0xfb]) || data.starts_with(&[0xff, 0xf3]));
        assert!(encode_mp3(b"not audio", &dir.path().join("y.mp3"), "64k").is_err());
        let mut names: Vec<String> = fs::read_dir(dir.path()).unwrap().map(|e| file_name(&e.unwrap().path())).collect();
        names.sort();
        assert_eq!(names, ["x.mp3"]);
    }
}
