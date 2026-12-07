use super::plugins::tests::{cat, stat, tes3};
use super::steps::{groundcover_enabled, spec_hash};
use super::*;
use crate::openmw_cfg::quote;
use crate::testutil::dir;
use crate::testutil::{FakeClient, make_zip, pipeline, settings, strings, touch, write_json};
use crate::tools;
use crate::tools::tests::FnRunner;
use crate::util::{hex, path_str, py_json};
use rstest::rstest;
use serde_json::Value;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use tempfile::TempDir;

#[test]
fn slugified_name() {
    assert_eq!(collection_dir_name("I Heart Vanilla: Director's Cut"), "i-heart-vanilla-director-s-cut");
    assert_eq!(collection_dir_name("!!!"), "collection");
}

#[test]
fn spec_hash_is_the_same_as_in_python() {
    // hashlib.sha256(json.dumps({"md5": "abc", "choices": None, "hashes": None, "data": ["00 Core"]},
    // sort_keys=True).encode()).hexdigest()[:16]
    let mut module = Mod::new(0, "x");
    module.overrides.data = Some(vec!["00 Core".to_string()]);
    let text = py_json(&json!({"md5": "abc", "choices": null, "hashes": null, "data": ["00 Core"]}));
    assert_eq!(text, r#"{"choices": null, "data": ["00 Core"], "hashes": null, "md5": "abc"}"#);
    assert_eq!(spec_hash(&module, "abc"), hex(&Sha256::digest(text.as_bytes()))[..16]);
}

#[rstest]
#[case::enabled(Some("[General]\nenabled = true\n[Groundcover]\nEnabled = TRUE\n"), true)]
#[case::disabled(Some("[Groundcover]\nenabled = false\n"), false)]
#[case::other_section_only(Some("[General]\nenabled = true\n"), false)]
#[case::no_file(None, false)]
fn groundcover_setting(dir: TempDir, #[case] text: Option<&str>, #[case] expected: bool) {
    let cfg = dir.path().join("settings.cfg");
    if let Some(text) = text {
        touch(&cfg, text.as_bytes());
    }
    assert_eq!(groundcover_enabled(&cfg), expected);
}

fn noop() -> Rc<dyn Runner> {
    Rc::new(FnRunner::new(|_: &[String], _: &Path, _: &Path| Ok(())))
}

#[rstest]
fn strip_generated_removes_only_generated_plugins(dir: TempDir) {
    let pipe = pipeline(dir.path(), Options::default());
    let cfg = OpenMWConfig {
        content: strings(&["Morrowind.esm", &tools::DELTA_OUTPUT.to_uppercase(), tools::LIGHTS_OUTPUT, "Mod.esp"]),
        groundcover: strings(&[tools::GROUNDCOVER_PLUGIN, "Mine.esp"]),
        ..Default::default()
    };
    pipe.save_cfg(&cfg).unwrap();
    pipe.strip_generated().unwrap();
    let result = pipe.load_cfg().unwrap();
    assert_eq!(result.content, ["Morrowind.esm", "Mod.esp"]);
    assert_eq!(result.groundcover, ["Mine.esp"]);
    assert!(result.data.contains(&pipe.settings.generated_dir));
}

#[rstest]
fn clean_skips_lua_plugins_and_files_outside_moddata(dir: TempDir) {
    let runner = Rc::new(FnRunner::new(|_: &[String], _: &Path, _: &Path| Ok(())));
    let pipe = pipeline(dir.path(), Options::default()).with_runner(runner.clone());
    let module = pipe.settings.mods_dir.join("coll/mod");
    touch(&module.join("Plain.esp"), &tes3(&[]));
    touch(&module.join("Lua.esp"), &cat(&[tes3(&[]), b"LUAL".to_vec()]));
    touch(&module.join("Big.esm"), &tes3(&[]));
    let outside = touch(&dir.path().join("base/Base.esp"), &tes3(&[]));
    let cfg = OpenMWConfig {
        data: vec![module.clone(), outside.parent().unwrap().to_path_buf()],
        content: strings(&["Plain.esp", "Lua.esp", "Big.esm", "Base.esp", "Unknown.esp"]),
        ..Default::default()
    };
    pipe.save_cfg(&cfg).unwrap();
    let (result, logs) = crate::util::capture_logs(|| pipe.clean());
    result.unwrap();
    let cleaned: Vec<String> = runner.calls.borrow().iter().map(|c| c.last().unwrap().clone()).collect();
    assert_eq!(cleaned, ["Plain.esp"]);
    assert!(logs.iter().any(|(_, l)| l.contains("not cleaning Lua.esp")));
    assert!(logs.iter().any(|(_, l)| l.contains("cleaned 0 of 1")));
    assert!(logs.iter().any(|(level, l)| *level == log::Level::Warn && l.contains("is deprecated")));
}

#[rstest]
fn register_requires_existing_generated_files(dir: TempDir) {
    let pipe = pipeline(dir.path(), Options::default());
    assert!(pipe.register(&["Missing.omwaddon"], &[]).is_err());
    touch(&pipe.settings.generated_dir.join("Made.omwaddon"), b"x");
    pipe.register(&["Made.omwaddon"], &[]).unwrap();
    assert_eq!(pipe.load_cfg().unwrap().content, ["Made.omwaddon"]);
}

#[rstest]
fn register_in_dry_run_skips_the_file_check(dir: TempDir) {
    let mut s = settings(dir.path());
    s.dry_run = true;
    let pipe = Pipeline::new(s, Options::default()).unwrap();
    let (result, logs) = crate::util::capture_logs(|| pipe.register(&["Missing.omwaddon"], &[]));
    result.unwrap();
    assert!(!logs.is_empty());
    assert!(!pipe.settings.openmw_cfg.exists());
}

/// In Docker, a game folder that is not mounted looks empty. Do not write an openmw.cfg without the masters.
#[rstest]
fn configure_stops_without_morrowind_esm(dir: TempDir) {
    let pipe = pipeline(dir.path(), Options::default());
    let err = pipe.configure().unwrap_err();
    assert!(err.to_string().contains("Morrowind.esm is not in"), "{err}");
    assert!(!pipe.settings.openmw_cfg.exists());
    touch(&pipe.settings.morrowind_data.join("MORROWIND.ESM"), b"x"); // the check ignores the case of the name
    pipe.check_morrowind_data().unwrap();
}

#[rstest]
fn run_checks_the_installation_first(dir: TempDir) {
    let mut pipe = pipeline(dir.path(), Options::default());
    // configure needs Morrowind.esm: stop before the long steps start (download would fail: no collection)
    let err = pipe.run(&[Step::Download, Step::Configure], None).unwrap_err();
    assert!(err.to_string().contains("Morrowind.esm is not in"), "{err}");
    // without configure, it is only a warning
    let (result, logs) = crate::util::capture_logs(|| pipe.run(&[Step::Download], None));
    assert!(result.unwrap_err().to_string().contains("No collection is fetched yet"));
    assert!(logs[0].1.contains("Morrowind.esm is not in"));

    touch(&pipe.settings.morrowind_data.join("Morrowind.esm"), b"x");
    touch(&pipe.settings.morrowind_data.join("Morrowind.bsa"), b"x");
    let (result, logs) = crate::util::capture_logs(|| pipe.check_installation(&[Step::Configure]));
    result.unwrap();
    let text: Vec<&str> = logs.iter().map(|(_, l)| l.as_str()).collect();
    let text = text.join("\n");
    assert!(text.contains("Tribunal.esm, Bloodmoon.esm, Tribunal.bsa, Bloodmoon.bsa"), "{text}");
    assert!(text.contains("Morrowind.ini is not at"));
}

#[rstest]
fn full_offline(dir: TempDir) {
    let s = settings(dir.path());
    s.ensure_dirs().unwrap();
    for name in ["Morrowind.esm", "Tribunal.esm", "Morrowind.bsa"] {
        touch(&s.morrowind_data.join(name), b"x");
    }
    touch(
        &s.morrowind_data.parent().unwrap().join("Morrowind.ini"),
        b"[General]\nWerewolf FOV=100\n[FontColor]\ncolor_normal=202,165,96\n[LightAttenuation]\nUseConstant=1\n",
    );
    // Like the global openmw.cfg of OpenMW: some fallback= values, but none from Morrowind.ini.
    touch(&s.openmw_cfg, b"encoding=win1252\nfallback=LightAttenuation_UseConstant,0\n");
    touch(&s.openmw_cfg.parent().unwrap().join("settings.cfg"), b"[Groundcover]\nenabled = true\n");
    let archive = make_zip(
        &s.downloads_dir.join("ModA.zip"),
        &[
            ("ModA/Data Files/ModA.esp", "a"),
            ("ModA/Data Files/ModA.bsa", "b"),
            ("ModA/Data Files/scripts.omwscripts", "c"),
        ],
    );
    let coll_dir = s.state_dir.join("collections/test-1");
    write_json(
        &coll_dir.join("collection.json"),
        &json!({
            "info": {"name": "Test"},
            "mods": [{"name": "Mod A", "source": {"type": "nexus", "modId": 1, "fileId": 2, "md5": md5sum(&archive).unwrap()}}],
            "loadOrder": [{"id": "morrowind.esm", "name": "Morrowind.esm", "enabled": true},
                          {"id": "moda.esp", "name": "ModA.esp", "enabled": true},
                          {"id": "scripts.omwscripts", "name": "scripts.omwscripts", "enabled": false}],
        }),
    );
    write_json(
        &s.state_dir.join("current.json"),
        &json!({"slug": "test", "game": "morrowind", "revision": 1, "name": "Test", "dir": path_str(&coll_dir)}),
    );

    let mut pipe = Pipeline::new(s.clone(), Options::default()).unwrap();
    crate::util::capture_logs(|| pipe.run(&[Step::Download, Step::Install, Step::Configure], None)).0.unwrap();
    let cfg = OpenMWConfig::load(&s.openmw_cfg).unwrap();
    // the collection lists scripts.omwscripts as disabled, so it is not appended like other Lua plugins
    assert_eq!(cfg.content, ["Morrowind.esm", "Tribunal.esm", "ModA.esp"]);
    assert_eq!(cfg.archives, ["Morrowind.bsa", "ModA.bsa"]);
    assert_eq!(cfg.data[0], s.morrowind_data);
    assert!(cfg.data.iter().any(|d| d.starts_with(s.mods_dir.join("test"))), "mods go under the name slug");
    assert_eq!(cfg.data.last().unwrap(), &s.generated_dir);
    // The missing Morrowind.ini values are added. The values in openmw.cfg stay.
    let expected: BTreeMap<String, String> = [
        ("LightAttenuation_UseConstant", "0"),
        ("General_Werewolf_FOV", "100"),
        ("FontColor_color_normal", "202,165,96"),
    ]
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .into();
    assert_eq!(cfg.fallbacks(), expected);

    // Post-processing with fake tools that create the expected outputs.
    let generated = s.generated_dir.clone();
    let runner = Rc::new(FnRunner::new(move |cmd: &[String], cfg_path: &Path, _: &Path| {
        let outputs: &[&str] = match file_name(Path::new(&cmd[0])).as_str() {
            "delta_plugin" => &[tools::DELTA_OUTPUT],
            "gocoverify" => &[tools::GROUNDCOVER_DELETED, tools::GROUNDCOVER_PLUGIN],
            "lumenaire" => &[tools::LIGHTS_OUTPUT],
            "plox" => {
                // simulate plox: rewrite content lines in a new order
                let text = fs::read_to_string(cfg_path).unwrap();
                let (content, rest): (Vec<&str>, Vec<&str>) = text.lines().partition(|l| l.starts_with("content="));
                let lines: Vec<&str> = rest.into_iter().chain(content.into_iter().rev()).collect();
                fs::write(cfg_path, lines.join("\n") + "\n").unwrap();
                &[]
            }
            _ => &[],
        };
        for out in outputs {
            touch(&generated.join(out), b"x");
        }
        Ok(())
    }));
    let post = Step::POSTPROCESS;
    let mut pipe = Pipeline::new(s.clone(), Options::default()).unwrap().with_runner(runner.clone());
    crate::util::capture_logs(|| {
        pipe.run(&post, None).unwrap();
        pipe.run(&post, None).unwrap(); // idempotent re-run
    });
    assert!(!runner.names().contains(&"plox".to_string())); // the collection's load order is trusted by default
    assert_eq!(runner.names().iter().filter(|n| *n == "lumenaire").count(), 2);
    assert!(!s.config_dir.join("lumenaire.toml").exists(), "config is never written");
    let cfg = OpenMWConfig::load(&s.openmw_cfg).unwrap();
    let generated_names = [tools::DELTA_OUTPUT, tools::GROUNDCOVER_DELETED, tools::LIGHTS_OUTPUT];
    assert_eq!(cfg.content, [&["Morrowind.esm", "Tribunal.esm", "ModA.esp"][..], &generated_names].concat());
    assert_eq!(cfg.groundcover, [tools::GROUNDCOVER_PLUGIN]);

    // --sort plox: plox runs (here it reverses the order) and generated plugins stay last.
    let opts = Options { sort_mode: SortMode::Plox, ..Options::default() };
    let mut pipe = Pipeline::new(s.clone(), opts).unwrap().with_runner(runner.clone());
    crate::util::capture_logs(|| pipe.run(&post, None)).0.unwrap();
    assert!(runner.names().contains(&"plox".to_string()));
    let cfg = OpenMWConfig::load(&s.openmw_cfg).unwrap();
    assert_eq!(cfg.content[0], "ModA.esp");
    assert_eq!(cfg.content[cfg.content.len() - 3..], generated_names);
}

fn collection_with_order(s: &Settings, order: &[&str]) {
    let load_order: Vec<Value> =
        order.iter().map(|n| json!({"id": n.to_lowercase(), "name": n, "enabled": true})).collect();
    write_json(
        &s.state_dir.join("collections/c/collection.json"),
        &json!({"info": {"name": "C"}, "mods": [], "loadOrder": load_order}),
    );
    write_json(
        &s.state_dir.join("current.json"),
        &json!({"slug": "c", "game": "morrowind", "revision": 1, "name": "C", "dir": "collections/c"}),
    );
}

#[rstest]
fn sort_rules_apply_only_with_sort_plox(dir: TempDir) {
    let s = settings(dir.path());
    s.ensure_dirs().unwrap();
    write_json(&s.overrides_file, &json!({"plox_rules": ["[Order]\na.esm\nb.esm"]}));
    collection_with_order(&s, &["a.esm"]);
    let runner = Rc::new(FnRunner::new(|_: &[String], _: &Path, _: &Path| Ok(())));
    let pipe = Pipeline::new(s.clone(), Options::default()).unwrap().with_runner(runner.clone());
    pipe.save_cfg(&pipe.load_cfg().unwrap()).unwrap();
    let (result, logs) = crate::util::capture_logs(|| pipe.sort()); // auto: the collection's order is trusted
    result.unwrap();
    assert!(runner.calls.borrow().is_empty());
    assert!(logs.iter().any(|(_, l)| l.contains("plox_rules ignored")));
    let opts = Options { sort_mode: SortMode::Plox, ..Options::default() };
    crate::util::capture_logs(|| Pipeline::new(s.clone(), opts).unwrap().with_runner(runner.clone()).sort()).0.unwrap();
    assert_eq!(runner.calls.borrow().len(), 1);
    let rules = fs::read_to_string(s.cache_dir.join("plox/mlox").join(tools::PLOX_USER_RULES)).unwrap();
    assert_eq!(rules, "[Order]\na.esm\nb.esm\n");
}

#[rstest]
fn groundcover_tool_gets_no_userdata_token(dir: TempDir) {
    let s = settings(dir.path());
    s.ensure_dirs().unwrap();
    touch(&s.openmw_cfg, b"data-local=\"?userdata?data\"\ndata=\"?userdata?data\"\n");
    let seen = Rc::new(RefCell::new(Vec::new()));
    let (seen2, generated) = (seen.clone(), s.generated_dir.clone());
    let runner = Rc::new(FnRunner::new(move |_: &[String], cfg_path: &Path, _: &Path| {
        seen2.borrow_mut().push(fs::read_to_string(cfg_path).unwrap());
        for out in [tools::GROUNDCOVER_DELETED, tools::GROUNDCOVER_PLUGIN] {
            touch(&generated.join(out), b"x");
        }
        Ok(())
    }));
    let mut pipe = Pipeline::new(s.clone(), Options::default()).unwrap().with_runner(runner);
    crate::util::capture_logs(|| pipe.run(&[Step::Groundcover], None)).0.unwrap();
    let first = seen.borrow()[0].clone();
    assert!(!first.contains("?userdata?"));
    assert!(first.contains(&format!("data-local={}", quote(&path_str(&s.data_dir.join("data"))))));
}

#[rstest]
fn collection_order_before_base_master_is_kept(dir: TempDir) {
    let s = settings(dir.path());
    for name in ["Morrowind.esm", "Tribunal.esm", "Bloodmoon.esm"] {
        touch(&s.morrowind_data.join(name), b"x");
    }
    let module = s.mods_dir.join("c/001 Seafloor");
    touch(&module.join("Distant_Seafloor_2.00.esm"), b"x");
    let order = ["Morrowind.esm", "Tribunal.esm", "Distant_Seafloor_2.00.esm", "Bloodmoon.esm"];
    collection_with_order(&s, &order);
    s.ensure_dirs().unwrap();
    write_json(&s.state_dir.join("manifest.json"), &json!({"_order": [path_str(&module)]}));
    let pipe = Pipeline::new(s.clone(), Options::default()).unwrap();
    crate::util::capture_logs(|| pipe.configure()).0.unwrap();
    assert_eq!(OpenMWConfig::load(&s.openmw_cfg).unwrap().content, order);
}

#[rstest]
fn groundcover_plugins_are_detected_and_moved_to_groundcover(dir: TempDir) {
    let s = settings(dir.path());
    touch(&s.morrowind_data.join("Morrowind.esm"), &tes3(&[]));
    let grass = cat(&[tes3(&[]), stat("g", "grass\\g.nif")]);
    let module = s.mods_dir.join("c/001 Grass");
    touch(&module.join("Rem_AC.esp"), &grass);
    touch(&module.join("Rem_Off.esp"), &grass);
    touch(&module.join("Quest.esp"), &tes3(&["Morrowind.esm"]));
    touch(&s.morrowind_data.join("Manual.esp"), &grass); // not from a mod: unchanged
    write_json(&s.config_dir.join("overrides.json"), &json!({"disable": ["Rem_Off.esp"]}));
    s.ensure_dirs().unwrap();
    write_json(&s.state_dir.join("manifest.json"), &json!({"_order": [path_str(&module)]}));
    crate::util::capture_logs(|| Pipeline::new(s.clone(), Options::default()).unwrap().configure()).0.unwrap();
    let cfg = OpenMWConfig::load(&s.openmw_cfg).unwrap();
    assert_eq!(cfg.groundcover, ["Rem_AC.esp"]);
    assert!(!cfg.content.contains(&"Rem_AC.esp".to_string()));
    assert!(!cfg.content.contains(&"Rem_Off.esp".to_string()));
    assert!(cfg.content.contains(&"Manual.esp".to_string()));
}

#[rstest]
fn textures_step_reports_and_writes_list(dir: TempDir) {
    let s = settings(dir.path());
    s.ensure_dirs().unwrap();
    let module = s.mods_dir.join("coll/000 Facelift");
    touch(&module.join("meshes/b/hair.nif"), &crate::textures::tests::nif(&["bh\\bh_fp_hair.tga"]));
    let mut cfg = OpenMWConfig::load(&s.openmw_cfg).unwrap();
    cfg.data = vec![s.morrowind_data.clone(), module, s.generated_dir.clone()];
    cfg.save(&s.openmw_cfg, Some(&s.state_dir.join("backups"))).unwrap();
    let (result, logs) = crate::util::capture_logs(|| Pipeline::new(s.clone(), Options::default()).unwrap().textures());
    result.unwrap();
    assert!(logs.iter().any(|(_, l)| l.contains("000 Facelift: 1 missing")));
    let listing = fs::read_to_string(s.state_dir.join("missing-textures.txt")).unwrap();
    assert!(listing.contains("bh/bh_fp_hair\t000 Facelift\tb/hair.nif"));
}

#[rstest]
fn edited_revision_is_picked_up(dir: TempDir) {
    let s = settings(dir.path());
    s.ensure_dirs().unwrap();
    let client = Rc::new(FakeClient::default());
    let mods = Rc::new(RefCell::new(vec!["A"]));
    let mods2 = mods.clone();
    *client.download_fn.borrow_mut() = Some(Box::new(move |_url: &str, dest: &Path| {
        // Nexus rewrites revision 1 in place
        let names: Vec<Value> = mods2.borrow().iter().map(|n| json!({"name": n})).collect();
        let text = json!({"info": {"name": "C"}, "mods": names}).to_string();
        make_zip(dest, &[("collection.json", text.as_str())]);
    }));
    let reference = CollectionRef { game: "morrowind".into(), slug: "abc123".into(), revision: Some(1) };
    let factory_client = client.clone();
    let mut pipe = Pipeline::new(s.clone(), Options::default())
        .unwrap()
        .with_client(Box::new(move || Ok(factory_client.clone() as Rc<dyn Nexus>)));
    crate::util::capture_logs(|| pipe.fetch(&reference)).0.unwrap();
    assert_eq!(pipe.collection().unwrap().mods.len(), 1);
    mods.borrow_mut().push("Facelift");
    let (result, logs) = crate::util::capture_logs(|| pipe.fetch(&reference));
    result.unwrap();
    let names: Vec<String> = pipe.collection().unwrap().mods.into_iter().map(|m| m.name).collect();
    assert_eq!(names, ["A", "Facelift"]);
    assert!(logs.iter().any(|(_, l)| l.contains("changed upstream")));
}

#[rstest]
fn bundled_file_expression_cannot_leave_the_bundle(dir: TempDir) {
    let s = settings(dir.path());
    s.ensure_dirs().unwrap();
    touch(&s.state_dir.join("secret.txt"), b"secret");
    let coll = s.state_dir.join("collections/c-1");
    fs::create_dir_all(coll.join("bundled")).unwrap();
    write_json(
        &coll.join("collection.json"),
        &json!({"mods": [{"name": "Evil", "source": {"type": "bundle", "fileExpression": "../../../secret"}}]}),
    );
    write_json(
        &s.state_dir.join("current.json"),
        &json!({"slug": "c", "game": "morrowind", "revision": 1, "name": "C", "dir": "collections/c-1"}),
    );
    let err = Pipeline::new(s.clone(), Options::default()).unwrap().download().unwrap_err();
    assert!(err.to_string().contains("path separator"), "{err}");
    assert_eq!(fs::read_dir(&s.downloads_dir).unwrap().count(), 0);
}

#[rstest]
fn lumenaire_settings_prefer_the_user_file(dir: TempDir) {
    let pipe = pipeline(dir.path(), Options::default());
    let defaults = pipe.lumenaire_settings().unwrap();
    assert_eq!(fs::read_to_string(&defaults).unwrap(), LUMENAIRE_DEFAULTS);
    assert!(!defaults.starts_with(&pipe.settings.config_dir), "config is never written");
    let mine = touch(&pipe.settings.config_dir.join("lumenaire.toml"), b"# mine");
    assert_eq!(pipe.lumenaire_settings().unwrap(), mine);
    let runner = noop();
    let pipe = pipe.with_runner(runner);
    touch(&pipe.settings.generated_dir.join(tools::LIGHTS_OUTPUT), b"x");
    crate::util::capture_logs(|| pipe.lightfix()).0.unwrap();
}

#[test]
fn shipped_config_matches_bundled_defaults() {
    // ./config/lumenaire.toml (mounted by compose.yaml) is a copy of the built-in defaults.
    // ./config/overrides.json is user-edited, so only its shape is checked.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("config");
    assert_eq!(fs::read_to_string(root.join("lumenaire.toml")).unwrap(), LUMENAIRE_DEFAULTS);
    assert!(
        serde_json::from_str::<Value>(&fs::read_to_string(root.join("overrides.json")).unwrap()).unwrap().is_object()
    );
}

#[rstest]
fn dedupe_downloads(dir: TempDir) {
    let mut pipe = pipeline(dir.path(), Options::default());
    let d = &pipe.settings.downloads_dir.clone();
    touch(&d.join("Mod-1-0.7z"), b"same");
    touch(&d.join("5-50-Mod-1-0.7z"), b"same");
    touch(&d.join("other.7z"), b"different");
    let merged = crate::util::capture_logs(|| pipe.dedupe_downloads(None)).0.unwrap();
    let names: Vec<(String, String)> = merged.iter().map(|d| (file_name(&d.removed), file_name(&d.kept))).collect();
    assert_eq!(names, [("5-50-Mod-1-0.7z".to_string(), "Mod-1-0.7z".to_string())]);
    assert_eq!(crate::testutil::names_in(d), ["Mod-1-0.7z", "other.7z"]);
}

#[rstest]
fn dedupe_dry_run_keeps_everything(dir: TempDir) {
    let mut s = settings(dir.path());
    s.dry_run = true;
    s.ensure_dirs().unwrap();
    touch(&s.downloads_dir.join("a.7z"), b"same");
    touch(&s.downloads_dir.join("bb.7z"), b"same");
    crate::util::capture_logs(|| Pipeline::new(s.clone(), Options::default()).unwrap().dedupe_downloads(None))
        .0
        .unwrap();
    assert_eq!(fs::read_dir(&s.downloads_dir).unwrap().count(), 2);
}

#[rstest]
fn fresh_download_identical_to_existing_is_merged(dir: TempDir) {
    let mut pipe = pipeline(dir.path(), Options::default());
    let d = pipe.settings.downloads_dir.clone();
    touch(&d.join("Mod-1.7z"), b"same");
    touch(&d.join("Mod-1-copy.7z"), b"same");
    let kept = crate::util::capture_logs(|| pipe.dedupe_downloads(Some(&d.join("Mod-1-copy.7z")))).0.unwrap();
    assert_eq!(kept.iter().map(|d| file_name(&d.kept)).collect::<Vec<_>>(), ["Mod-1.7z"]);
    assert!(!d.join("Mod-1-copy.7z").exists());
}

#[rstest]
fn md5_cache_keeps_its_format(dir: TempDir) {
    let mut pipe = pipeline(dir.path(), Options::default());
    let archive = touch(&pipe.settings.downloads_dir.join("a.7z"), b"abc");
    let md5 = pipe.md5(&archive).unwrap();
    let cache: Value = serde_json::from_str(&fs::read_to_string(&pipe.md5_cache_file).unwrap()).unwrap();
    let entry = cache["a.7z"].as_array().unwrap();
    assert_eq!((entry.len(), &entry[0], &entry[2]), (3, &serde_json::json!(3), &serde_json::json!(md5)));
    assert!(entry[1].is_f64());
}

#[rstest]
fn dedupe_downloads_updates_the_md5_index(dir: TempDir) {
    let mut pipe = pipeline(dir.path(), Options::default());
    let d = pipe.settings.downloads_dir.clone();
    touch(&d.join("a.7z"), b"same");
    touch(&d.join("b-copy.7z"), b"same"); // the index keeps the last file of a hash: this one
    let md5 = pipe.md5(&d.join("a.7z")).unwrap();
    assert_eq!(pipe.archives().unwrap()[&md5], d.join("b-copy.7z"));
    crate::util::capture_logs(|| pipe.dedupe_downloads(None)).0.unwrap();
    assert_eq!(pipe.archives().unwrap()[&md5], d.join("a.7z"));
}
