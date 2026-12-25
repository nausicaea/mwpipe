use super::openmw::groundcover_enabled;
use super::plugins::tests::{cat, stat};
use super::steps::spec_hash;
use super::*;
use crate::bsa::tests::bsa;
use crate::openmw_cfg::quote;
use crate::testutil::{
    FakeClient, FnRunner, dir, make_zip, names_in, no_reports, pipeline, reverse_plugins, settings, strings, tes3,
    touch, write_collection, write_json,
};
use crate::tools;
use crate::util::{file_name, md5sum};
use rstest::rstest;
use serde_json::Value;
use serde_json::json;
use std::cell::RefCell;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

#[rstest]
#[case::punctuation("I Heart Vanilla: Director's Cut", "i-heart-vanilla-director-s-cut")]
#[case::nothing_left("!!!", "collection")]
fn slugified_name(#[case] name: &str, #[case] expected: &str) {
    assert_eq!(collection_dir_name(name), expected);
}

/// A module with FOMOD choices and data folders, for the spec hash.
fn spec_module(choices: Value, data: Option<&[&str]>) -> Mod {
    let mut module = Mod::new(0, "x");
    module.recorded = (choices, Value::Null);
    module.overrides.data = data.map(strings);
    module
}

#[rstest]
#[case::other_archive("def", json!(null), Some(&["00 Core"][..]))]
#[case::other_choices("abc", json!({"options": []}), Some(&["00 Core"][..]))]
#[case::other_data("abc", json!(null), Some(&["01 Extra"][..]))]
#[case::no_data("abc", json!(null), None)]
fn spec_hash_changes_with_each_input(#[case] md5: &str, #[case] choices: Value, #[case] data: Option<&[&str]>) {
    let base = spec_hash(&spec_module(json!(null), Some(&["00 Core"])), "abc");
    assert_eq!(base, spec_hash(&spec_module(json!(null), Some(&["00 Core"])), "abc"));
    assert_eq!(base.len(), 16);
    assert_ne!(spec_hash(&spec_module(choices, data), md5), base);
}

#[test]
fn spec_hash_does_not_depend_on_the_key_order() {
    let a: Value = serde_json::from_str(r#"{"b": 1, "a": [{"y": 2, "x": 3}]}"#).unwrap();
    let b: Value = serde_json::from_str(r#"{"a": [{"x": 3, "y": 2}], "b": 1}"#).unwrap();
    assert_eq!(spec_hash(&spec_module(a, None), "abc"), spec_hash(&spec_module(b, None), "abc"));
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

#[rstest]
fn strip_generated_removes_only_generated_plugins(dir: TempDir) {
    let pipe = pipeline(dir.path(), Options::default());
    let cfg = OpenMWConfig {
        content: strings(&["Morrowind.esm", &tools::DELTA_OUTPUT.to_uppercase(), tools::LIGHTS_OUTPUT, "Mod.esp"]),
        groundcover: strings(&[tools::GROUNDCOVER_PLUGIN, "Mine.esp"]),
        ..Default::default()
    };
    pipe.ws.save_cfg(&cfg).unwrap();
    pipe.ws.strip_generated().unwrap();
    let result = pipe.ws.load_cfg().unwrap();
    assert_eq!(result.content, ["Morrowind.esm", "Mod.esp"]);
    assert_eq!(result.groundcover, ["Mine.esp"]);
    assert!(result.data.contains(&pipe.ws.settings.generated_dir));
}

#[rstest]
fn clean_skips_lua_plugins_and_files_outside_moddata(dir: TempDir) {
    let runner = Rc::new(FnRunner::quiet());
    let pipe = pipeline(dir.path(), Options::default()).with_runner(runner.clone());
    let module = pipe.ws.settings.mods_dir.join("coll/mod");
    touch(&module.join("Plain.esp"), &tes3(&[]));
    touch(&module.join("Lua.esp"), &cat(&[tes3(&[]), b"LUAL".to_vec()]));
    touch(&module.join("Big.esm"), &tes3(&[]));
    let outside = touch(&dir.path().join("base/Base.esp"), &tes3(&[]));
    let cfg = OpenMWConfig {
        data: vec![module.clone(), outside.parent().unwrap().to_path_buf()],
        content: strings(&["Plain.esp", "Lua.esp", "Big.esm", "Base.esp", "Unknown.esp"]),
        ..Default::default()
    };
    pipe.ws.save_cfg(&cfg).unwrap();
    let (result, logs) = crate::util::capture_logs(|| pipe.ws.clean());
    result.unwrap();
    let cleaned: Vec<String> = runner.calls.borrow().iter().map(|c| c.last().unwrap().clone()).collect();
    assert_eq!(cleaned, ["Plain.esp"]);
    assert!(logs.iter().any(|(_, l)| l.contains("not cleaning Lua.esp")));
    assert!(logs.iter().any(|(_, l)| l.contains("cleaned 0 of 1")));
}

#[rstest]
fn register_requires_existing_generated_files(dir: TempDir) {
    let pipe = pipeline(dir.path(), Options::default());
    assert!(pipe.ws.register(&["Missing.omwaddon"], &[]).is_err());
    touch(&pipe.ws.settings.generated_dir.join("Made.omwaddon"), b"x");
    pipe.ws.register(&["Made.omwaddon"], &[]).unwrap();
    assert_eq!(pipe.ws.load_cfg().unwrap().content, ["Made.omwaddon"]);
}

#[rstest]
fn register_in_dry_run_skips_the_file_check(dir: TempDir) {
    let mut s = settings(dir.path());
    s.dry_run = true;
    let pipe = Pipeline::new(s, Options::default()).unwrap();
    let (result, logs) = crate::util::capture_logs(|| pipe.ws.register(&["Missing.omwaddon"], &[]));
    result.unwrap();
    assert_ne!(logs, []);
    assert!(!pipe.ws.settings.openmw_cfg.exists());
}

/// In Docker, a game folder that is not mounted looks empty. Do not write an openmw.cfg without the masters.
#[rstest]
fn configure_stops_without_morrowind_esm(dir: TempDir) {
    let pipe = pipeline(dir.path(), Options::default());
    let err = pipe.ws.configure().unwrap_err();
    assert!(err.to_string().contains("Morrowind.esm is not in"), "{err}");
    assert!(!pipe.ws.settings.openmw_cfg.exists());
    touch(&pipe.ws.settings.morrowind_data.join("MORROWIND.ESM"), b"x"); // the check ignores the case of the name
    pipe.ws.check_morrowind_data().unwrap();
}

#[rstest]
fn run_checks_the_installation_first(dir: TempDir) {
    let mut pipe = pipeline(dir.path(), Options::default());
    // configure needs Morrowind.esm: stop before the long steps start (download would fail: no collection)
    let err = pipe.run(&[Step::Download, Step::Configure], None, &mut no_reports()).unwrap_err();
    assert!(err.to_string().contains("Morrowind.esm is not in"), "{err}");
    // without configure, it is only a warning
    let (result, logs) = crate::util::capture_logs(|| pipe.run(&[Step::Download], None, &mut no_reports()));
    assert!(result.unwrap_err().to_string().contains("No collection is fetched yet"));
    assert!(logs[0].1.contains("Morrowind.esm is not in"));

    touch(&pipe.ws.settings.morrowind_data.join("Morrowind.esm"), b"x");
    touch(&pipe.ws.settings.morrowind_data.join("Morrowind.bsa"), b"x");
    let (result, logs) = crate::util::capture_logs(|| pipe.ws.check_installation(&[Step::Configure]));
    result.unwrap();
    let text: Vec<&str> = logs.iter().map(|(_, l)| l.as_str()).collect();
    let text = text.join("\n");
    assert!(text.contains("Tribunal.esm, Bloodmoon.esm, Tribunal.bsa, Bloodmoon.bsa"), "{text}");
    assert!(text.contains("Morrowind.ini is not at"));
}

/// `configure` writes the archives, and the tools of the later steps read them. The openmw.cfg of an earlier version of
/// mwpipe can have a damaged archive.
#[rstest]
fn a_damaged_archive_is_not_in_openmw_cfg(dir: TempDir, #[values(true, false)] configure: bool) {
    let pipe = pipeline(dir.path(), Options::default());
    let s = &pipe.ws.settings;
    touch(&s.morrowind_data.join("Morrowind.esm"), b"x");
    touch(&s.morrowind_data.join("Morrowind.bsa"), &bsa(&["meshes\\m.nif"]));
    let (good, bad) = (s.mods_dir.join("good"), s.mods_dir.join("bad"));
    touch(&good.join("Good.bsa"), &bsa(&["meshes\\a.nif"]));
    touch(&good.join("Both.bsa"), &bsa(&["meshes\\b.nif"]));
    let damaged = [touch(&bad.join("Bad.bsa"), b"x"), touch(&bad.join("both.bsa"), b"x")];
    let ((), logs) = crate::util::capture_logs(|| {
        if configure {
            write_json(&pipe.ws.manifest_file, &json!({"_order": [good, bad]}));
            pipe.ws.configure().unwrap();
        } else {
            let cfg = OpenMWConfig {
                data: vec![s.morrowind_data.clone(), good.clone(), bad.clone()],
                archives: strings(&["Morrowind.bsa", "Good.bsa", "Both.bsa", "Bad.bsa"]),
                ..Default::default()
            };
            pipe.ws.save_cfg(&cfg).unwrap();
            pipe.ws.strip_generated().unwrap();
        }
    });
    assert_eq!(OpenMWConfig::load(&s.openmw_cfg).unwrap().archives, ["Morrowind.bsa", "Good.bsa"]);
    for path in damaged {
        let expected = format!("the archive {} is damaged", path.display());
        assert!(logs.iter().any(|(level, m)| *level == log::Level::Warn && m.contains(&expected)), "{logs:?}");
    }
}

#[rstest]
fn full_offline(dir: TempDir) {
    let s = settings(dir.path());
    s.ensure_dirs().unwrap();
    for name in ["Morrowind.esm", "Tribunal.esm"] {
        touch(&s.morrowind_data.join(name), b"x");
    }
    touch(&s.morrowind_data.join("Morrowind.bsa"), &bsa(&["meshes\\m.nif"]));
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
            ("ModA/Data Files/ModA.esp", b"a".to_vec()),
            ("ModA/Data Files/ModA.bsa", bsa(&["meshes\\a.nif"])),
            ("ModA/Data Files/scripts.omwscripts", b"c".to_vec()),
        ],
    );
    write_collection(
        &s,
        &json!({
            "info": {"name": "Test"},
            "mods": [{"name": "Mod A", "source": {"type": "nexus", "modId": 1, "fileId": 2, "md5": md5sum(&archive).unwrap()}}],
            "loadOrder": [{"id": "morrowind.esm", "name": "Morrowind.esm", "enabled": true},
                          {"id": "moda.esp", "name": "ModA.esp", "enabled": true},
                          {"id": "scripts.omwscripts", "name": "scripts.omwscripts", "enabled": false}],
        }),
    );

    let mut pipe = Pipeline::new(s.clone(), Options::default()).unwrap();
    crate::util::capture_logs(|| pipe.run(&[Step::Download, Step::Install, Step::Configure], None, &mut no_reports()))
        .0
        .unwrap();
    let cfg = OpenMWConfig::load(&s.openmw_cfg).unwrap();
    // the collection lists scripts.omwscripts as disabled, so it is not appended like other Lua plugins
    assert_eq!(cfg.content, ["Morrowind.esm", "Tribunal.esm", "ModA.esp"]);
    assert_eq!(cfg.archives, ["Morrowind.bsa", "ModA.bsa"]);
    assert_eq!(cfg.data[0], s.morrowind_data);
    assert!(cfg.data.iter().any(|d| d.starts_with(s.mods_dir.join("c"))), "mods go under the name slug");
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
                reverse_plugins(cfg_path, &[]);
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
        pipe.run(&post, None, &mut no_reports()).unwrap();
        pipe.run(&post, None, &mut no_reports()).unwrap(); // idempotent re-run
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
    crate::util::capture_logs(|| pipe.run(&post, None, &mut no_reports())).0.unwrap();
    assert!(runner.names().contains(&"plox".to_string()));
    let cfg = OpenMWConfig::load(&s.openmw_cfg).unwrap();
    assert_eq!(cfg.content[0], "ModA.esp");
    assert_eq!(cfg.content[cfg.content.len() - 3..], generated_names);
}

fn collection_with_order(s: &Settings, order: &[&str]) {
    let load_order: Vec<Value> =
        order.iter().map(|n| json!({"id": n.to_lowercase(), "name": n, "enabled": true})).collect();
    write_collection(s, &json!({"info": {"name": "C"}, "mods": [], "loadOrder": load_order}));
}

#[rstest]
fn sort_rules_apply_only_with_sort_plox(dir: TempDir) {
    let s = settings(dir.path());
    s.ensure_dirs().unwrap();
    write_json(&s.overrides_file, &json!({"plox_rules": ["[Order]\na.esm\nb.esm"]}));
    collection_with_order(&s, &["a.esm"]);
    let runner = Rc::new(FnRunner::quiet());
    let pipe = Pipeline::new(s.clone(), Options::default()).unwrap().with_runner(runner.clone());
    pipe.ws.save_cfg(&pipe.ws.load_cfg().unwrap()).unwrap();
    let (result, logs) = crate::util::capture_logs(|| pipe.ws.sort()); // auto: the collection's order is trusted
    result.unwrap();
    assert!(runner.calls.borrow().is_empty());
    assert!(logs.iter().any(|(_, l)| l.contains("plox_rules ignored")));
    let opts = Options { sort_mode: SortMode::Plox, ..Options::default() };
    let pipe = Pipeline::new(s.clone(), opts).unwrap().with_runner(runner.clone());
    let (result, logs) = crate::util::capture_logs(|| pipe.ws.sort());
    result.unwrap();
    assert!(logs.iter().any(|(level, l)| *level == log::Level::Info && l.ends_with("plox uses the mlox rules (test)")));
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
    crate::util::capture_logs(|| pipe.run(&[Step::Groundcover], None, &mut no_reports())).0.unwrap();
    let first = seen.borrow()[0].clone();
    assert!(!first.contains("?userdata?"));
    assert!(first.contains(&format!("data-local={}", quote(&s.data_dir.join("data").display().to_string()))));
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
    write_json(&s.state_dir.join("manifest.json"), &json!({"_order": [module.display().to_string()]}));
    let pipe = Pipeline::new(s.clone(), Options::default()).unwrap();
    crate::util::capture_logs(|| pipe.ws.configure()).0.unwrap();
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
    write_json(&s.state_dir.join("manifest.json"), &json!({"_order": [module.display().to_string()]}));
    crate::util::capture_logs(|| Pipeline::new(s.clone(), Options::default()).unwrap().ws.configure()).0.unwrap();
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
    let (result, out) = crate::testutil::capture_reports(false, |r| {
        Pipeline::new(s.clone(), Options::default()).unwrap().ws.textures(r)
    });
    result.unwrap();
    assert!(out.lines().any(|l| l.starts_with("000 Facelift") && l.contains(" 1  bh/bh_fp_hair")), "{out}");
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
    assert_eq!(pipe.ws.collection().unwrap().mods.len(), 1);
    mods.borrow_mut().push("Facelift");
    let (result, logs) = crate::util::capture_logs(|| pipe.fetch(&reference));
    result.unwrap();
    let names: Vec<String> = pipe.ws.collection().unwrap().mods.into_iter().map(|m| m.name).collect();
    assert_eq!(names, ["A", "Facelift"]);
    assert!(logs.iter().any(|(_, l)| l.contains("changed upstream")));
}

#[rstest]
fn bundled_file_expression_cannot_leave_the_bundle(dir: TempDir) {
    let s = settings(dir.path());
    s.ensure_dirs().unwrap();
    touch(&s.state_dir.join("secret.txt"), b"secret");
    fs::create_dir_all(s.state_dir.join("collections/c/bundled")).unwrap();
    write_collection(
        &s,
        &json!({"mods": [{"name": "Evil", "source": {"type": "bundle", "fileExpression": "../../../secret"}}]}),
    );
    let err = Pipeline::new(s.clone(), Options::default()).unwrap().download().unwrap_err();
    assert!(err.to_string().contains("path separator"), "{err}");
    assert_eq!(fs::read_dir(&s.downloads_dir).unwrap().count(), 0);
}

/// A pipeline that has a collection with one mod with this source, and its client.
fn one_mod(dir: &Path, source: &Value, opts: Options) -> (Pipeline, Rc<FakeClient>) {
    let client = Rc::new(FakeClient::default());
    let factory_client = client.clone();
    let pipe = pipeline(dir, opts).with_client(Box::new(move || Ok(factory_client.clone() as Rc<dyn Nexus>)));
    write_collection(&pipe.ws.settings, &json!({"mods": [{"name": "A", "source": source}]}));
    (pipe, client)
}

#[rstest]
#[case::nexus(json!({"type": "nexus", "modId": 1, "fileId": "10"}), "https://cdn.example/1-10.zip", "1-10.zip")]
#[case::direct(json!({"type": "direct", "url": "https://example.org/a%2F..%2Fb.zip"}), "https://example.org/a%2F..%2Fb.zip", "b.zip")]
#[case::no_file_name(json!({"type": "direct", "url": "https://example.org/x/%2E%2E"}), "https://example.org/x/%2E%2E", "A.archive")]
fn a_download_goes_to_the_downloads_folder(dir: TempDir, #[case] source: Value, #[case] url: &str, #[case] file: &str) {
    let (mut pipe, client) = one_mod(dir.path(), &source, Options::default());
    pipe.download().unwrap();
    assert_eq!(*client.downloads.borrow(), [url]);
    assert_eq!(names_in(&pipe.ws.settings.downloads_dir), [file]);
}

#[rstest]
#[case::mod_id_not_a_number(json!({"type": "nexus", "modId": "../1", "fileId": 10}), "no numeric mod and file ID")]
#[case::no_file_id(json!({"type": "nexus", "modId": 1}), "no numeric mod and file ID")]
#[case::direct_without_https(json!({"type": "direct", "url": "http://example.org/a.zip"}), "- A: http://example.org/a.zip")]
#[case::direct_file_url(json!({"type": "direct", "url": "file:///etc/passwd"}), "- A: file:///etc/passwd")]
#[case::manual(json!({"type": "browse", "url": "https://example.org", "instructions": "Get v2"}), "- A: https://example.org Get v2")]
#[case::not_in_the_bundle(json!({"type": "bundle", "fileExpression": "none"}), "is not in the collection")]
#[case::incorrect_pattern(json!({"type": "bundle", "fileExpression": "[a"}), "is not in the collection")]
fn a_source_that_mwpipe_cannot_download_is_reported(
    dir: TempDir,
    #[case] source: Value,
    #[case] message: &str,
    #[values(false, true)] allow_missing: bool,
) {
    let (mut pipe, client) = one_mod(dir.path(), &source, Options { allow_missing, ..Options::default() });
    let (result, logs) = crate::util::capture_logs(|| pipe.download());
    let report = match result {
        Err(err) if !allow_missing => err.to_string(),
        Ok(()) if allow_missing => logs.into_iter().map(|(_, line)| line).collect(),
        other => panic!("unexpected result {other:?}"),
    };
    assert!(report.contains(message), "{report}");
    assert!(client.downloads.borrow().is_empty());
}

#[rstest]
fn a_bundled_file_is_copied(dir: TempDir) {
    let (mut pipe, _) = one_mod(dir.path(), &json!({"type": "bundle", "fileExpression": "Patch"}), Options::default());
    let s = pipe.ws.settings.clone();
    touch(&s.state_dir.join("collections/c/bundled/Patch-1.zip"), b"x");
    pipe.download().unwrap();
    assert_eq!(names_in(&s.downloads_dir), ["Patch-1.zip"]);
}

#[rstest]
#[case::new_file(false, &["A-Patch.zip", "Patch.zip"])]
#[case::dry_run(true, &["Patch.zip"])]
fn a_bundled_file_does_not_overwrite_a_file_with_the_same_name(
    dir: TempDir,
    #[case] dry_run: bool,
    #[case] expected: &[&str],
) {
    let md5 = "9dd4e461268c8034f5c8564e155c67a6"; // of "x"
    let source = json!({"type": "bundle", "fileExpression": "Patch", "md5": md5});
    let (mut pipe, _) = one_mod(dir.path(), &source, Options::default());
    pipe.ws.settings.dry_run = dry_run;
    let s = pipe.ws.settings.clone();
    let old = touch(&s.downloads_dir.join("Patch.zip"), b"old");
    touch(&s.state_dir.join("collections/c/bundled/Patch.zip"), b"x");
    pipe.download().unwrap();
    assert_eq!(fs::read(old).unwrap(), b"old");
    assert_eq!(names_in(&s.downloads_dir), expected);
    // the install step of the same run finds the new file
    let module = pipe.ws.collection().unwrap().mods.remove(0);
    assert_eq!(pipe.find_archive(&module).unwrap().is_some(), !dry_run);
}

#[rstest]
fn a_download_does_not_overwrite_a_file_with_the_same_name(dir: TempDir) {
    let source = json!({"type": "nexus", "modId": 1, "fileId": 10, "md5": "00"});
    let (mut pipe, _) = one_mod(dir.path(), &source, Options::default());
    let old = touch(&pipe.ws.settings.downloads_dir.join("1-10.zip"), b"old");
    pipe.download().unwrap();
    assert_eq!(fs::read(old).unwrap(), b"old");
    assert_eq!(names_in(&pipe.ws.settings.downloads_dir), ["1-10-1-10.zip", "1-10.zip"]);
}

#[rstest]
fn install_reports_a_missing_archive(dir: TempDir, #[values(false, true)] allow_missing: bool) {
    let source = json!({"type": "nexus", "modId": 1, "fileId": 10});
    let (mut pipe, _) = one_mod(dir.path(), &source, Options { allow_missing, ..Options::default() });
    let (result, logs) = crate::util::capture_logs(|| pipe.install());
    assert_eq!(result.is_ok(), allow_missing, "{result:?}");
    assert_eq!(logs.iter().any(|(_, m)| m.contains("not installed (archive is missing): A")), allow_missing);
}

#[rstest]
fn a_collection_archive_without_a_manifest_is_an_error(dir: TempDir) {
    let (mut pipe, client) = one_mod(dir.path(), &json!({}), Options::default());
    let current = pipe.ws.settings.state_dir.join("current.json");
    let before = fs::read(&current).unwrap();
    *client.download_fn.borrow_mut() = Some(Box::new(|_: &str, dest: &Path| {
        make_zip(dest, &[("readme.txt", "x")]);
    }));
    let reference = CollectionRef { game: "morrowind".into(), slug: "abc123".into(), revision: Some(1) };
    let err = pipe.fetch(&reference).unwrap_err();
    assert!(err.to_string().contains("does not contain collection.json"), "{err}");
    assert_eq!(fs::read(&current).unwrap(), before); // the earlier collection stays
}

#[rstest]
fn lumenaire_settings_prefer_the_user_file(dir: TempDir) {
    let pipe = pipeline(dir.path(), Options::default());
    let defaults = pipe.ws.lumenaire_settings().unwrap();
    assert_eq!(fs::read_to_string(&defaults).unwrap(), LUMENAIRE_DEFAULTS);
    assert!(!defaults.starts_with(&pipe.ws.settings.config_dir), "config is never written");
    let mine = touch(&pipe.ws.settings.config_dir.join("lumenaire.toml"), b"# mine");
    assert_eq!(pipe.ws.lumenaire_settings().unwrap(), mine);
    let runner: Rc<dyn Runner> = Rc::new(FnRunner::quiet());
    let pipe = pipe.with_runner(runner);
    touch(&pipe.ws.settings.generated_dir.join(tools::LIGHTS_OUTPUT), b"x");
    crate::util::capture_logs(|| pipe.ws.lightfix()).0.unwrap();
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
