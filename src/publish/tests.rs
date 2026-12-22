use super::manifest::make_bundle_with;
use super::resolve::direct_name;
use super::*;
use crate::collection::Collection;
use crate::nexus::ModId;
use crate::testutil::dir;
use crate::testutil::{FakeClient, no_reports, settings, tmp, touch, zip_bytes};
use crate::tools::tests::FnRunner;
use rstest::{fixture, rstest};
use serde_json::{Value, json};
use std::cell::RefCell;
use tempfile::TempDir;

const MOD1: &str = "https://www.nexusmods.com/morrowind/mods/1\n";
const MOD12: &str = "https://www.nexusmods.com/morrowind/mods/1\nhttps://www.nexusmods.com/morrowind/mods/2\n";

struct Env {
    _dir: tempfile::TempDir,
    settings: Settings,
}

#[fixture]
fn env() -> Env {
    let dir = tmp();
    let s = settings(dir.path());
    touch(&s.morrowind_data.join("Morrowind.esm"), b"x");
    Env { _dir: dir, settings: s }
}

/// A fake plox: reverse the plugin order, like a real re-sort.
fn fake_plox() -> Rc<dyn Runner> {
    Rc::new(FnRunner::new(|_: &[String], cfg: &Path, _: &Path| {
        let text = fs::read_to_string(cfg).unwrap();
        let (content, rest): (Vec<&str>, Vec<&str>) = text.lines().partition(|l| l.starts_with("content="));
        let is_base = |l: &&str| {
            let l = l.to_lowercase();
            ["morrowind.esm", "tribunal.esm", "bloodmoon.esm"].iter().any(|b| l.ends_with(b))
        };
        let (base, others): (Vec<&str>, Vec<&str>) = content.into_iter().partition(is_base);
        let lines: Vec<&str> = rest.into_iter().chain(base).chain(others.into_iter().rev()).collect();
        fs::write(cfg, lines.join("\n") + "\n").unwrap();
        Ok(())
    }))
}

fn opts(name: Option<&str>) -> BuildOptions {
    BuildOptions { name: name.map(String::from), ..BuildOptions::default() }
}

fn no_upload(name: &str) -> BuildOptions {
    BuildOptions { no_upload: true, ..opts(Some(name)) }
}

fn build_with(e: &Env, client: &Rc<FakeClient>, runner: Rc<dyn Runner>, text: &str, o: &BuildOptions) -> Result<Value> {
    let result =
        crate::util::capture_logs(|| build_collection(&e.settings, client.clone(), runner, &mut no_reports(), text, o))
            .0;
    result.map(|r| serde_json::to_value(r).unwrap())
}

fn run_build(e: &Env, text: &str, o: &BuildOptions) -> (Rc<FakeClient>, Result<Value>) {
    let client = Rc::new(FakeClient::default());
    let result = build_with(e, &client, fake_plox(), text, o);
    (client, result)
}

fn archive(files: &'static [(&'static str, &'static str)]) -> crate::testutil::DownloadFn {
    Box::new(move |_url: &str, dest: &Path| fs::write(dest, zip_bytes(files)).unwrap())
}

fn client_with(download: crate::testutil::DownloadFn) -> Rc<FakeClient> {
    let client = Rc::new(FakeClient::default());
    *client.download_fn.borrow_mut() = Some(download);
    client
}

fn quiet() -> Rc<dyn Runner> {
    Rc::new(FnRunner::new(|_: &[String], _: &Path, _: &Path| Ok(())))
}

fn out(result: &impl Serialize) -> PathBuf {
    PathBuf::from(serde_json::to_value(result).unwrap()["output_dir"].as_str().unwrap())
}

fn read_words(path: &Path) -> Vec<String> {
    fs::read_to_string(path).unwrap().split_whitespace().map(String::from).collect()
}

fn sent_name(client: &FakeClient) -> Value {
    client.sent.borrow()[1].2["collection_manifest"]["info"]["name"].clone()
}

fn rglob(dir: &Path, ext: Option<&str>) -> Vec<String> {
    crate::util::walk_files(dir).iter().map(|p| file_name(p)).filter(|n| ext.is_none_or(|e| n.ends_with(e))).collect()
}

#[rstest]
#[case::gitlab_package("https://gitlab.com/g/harvest-lights/-/package_files/5/download", "harvest-lights")]
#[case::file("https://example.org/files/Thing-1.2.zip", "Thing-1.2")]
fn direct_names(#[case] url: &str, #[case] expected: &str) {
    assert_eq!(direct_name(url), expected);
}

#[rstest]
fn build_never_touches_the_real_moddata(#[from(env)] e: Env) {
    touch(&e.settings.mods_dir.join("my-test-list/000 Mod/keep.txt"), b"mine"); // what `mwpipe run` installed
    run_build(&e, MOD1, &no_upload("My Test List")).1.unwrap();
    assert_eq!(rglob(&e.settings.mods_dir, None), ["keep.txt"]);
    assert_ne!(rglob(&e.settings.state_dir.join("builds/my-test-list/ModData"), Some(".esp")), [] as [String; 0]);
}

#[rstest]
fn collection_id_without_name_uses_recorded_name(#[from(env)] e: Env) {
    run_build(&e, MOD1, &BuildOptions { summary: "s".into(), ..opts(Some("Vanilla Cut")) }).1.unwrap();
    let known: Value =
        serde_json::from_str(&fs::read_to_string(e.settings.state_dir.join("collections.json")).unwrap()).unwrap();
    assert_eq!(known["42"]["name"], "Vanilla Cut");
    let (client, second) = run_build(&e, MOD1, &BuildOptions { collection_id: Some("42".into()), ..opts(None) });
    assert_eq!(client.sent.borrow()[1].1.as_deref(), Some("42"));
    assert!(second.unwrap()["output_dir"].as_str().unwrap().contains("vanilla-cut"));
}

#[rstest]
fn collection_by_slug_url_or_revision(
    #[values("qheyjt", "qheyjt@1", "https://www.nexusmods.com/games/morrowind/collections/qheyjt")] reference: &str,
) {
    let e = env();
    let options = BuildOptions { collection_id: Some(reference.into()), ..opts(None) };
    let (client, result) = run_build(&e, MOD1, &options);
    assert_eq!(client.sent.borrow()[1].1.as_deref(), Some("77")); // a new revision of the numeric ID
    assert_eq!(result.unwrap()["collection_id"], "77");
    assert_eq!(sent_name(&client), "Fetcher's Almanac");
}

#[rstest]
fn collection_reference_errors_and_own_name(#[from(env)] e: Env) {
    let by = |reference: &str, name: Option<&str>, text: &str| {
        run_build(&e, text, &BuildOptions { collection_id: Some(reference.into()), ..opts(name) })
    };
    let (client, _) = by("qheyjt", Some("Own Name"), MOD1);
    assert_eq!(sent_name(&client), "Own Name");
    assert!(by("nosuch", None, MOD1).1.unwrap_err().to_string().contains("Cannot find collection nosuch"));
    let err = by("qheyjt", None, "https://www.nexusmods.com/skyrim/mods/1\n").1.unwrap_err();
    assert!(err.to_string().contains("is for morrowind, but the mod list is for skyrim"), "{err}");
}

#[rstest]
fn collection_id_unknown_needs_name(#[from(env)] e: Env) {
    assert!(run_build(&e, MOD1, &BuildOptions { collection_id: Some("999".into()), ..opts(None) }).1.is_err());
}

#[rstest]
fn name_is_not_clobbered_by_disabled_plugins(#[from(env)] e: Env) {
    let (client, _) = run_build(&e, &format!("{MOD1}- some.esp\n"), &opts(Some("Real Name")));
    assert_eq!(sent_name(&client), "Real Name");
}

#[rstest]
fn rerun_under_another_name_downloads_nothing(#[from(env)] e: Env) {
    let (first, _) = run_build(&e, MOD1, &no_upload("First Name"));
    let (second, _) = run_build(&e, MOD1, &no_upload("Second Name"));
    assert_eq!(first.downloads.borrow().len(), 1);
    assert!(second.downloads.borrow().is_empty());
    assert_eq!(fs::read_dir(&e.settings.downloads_dir).unwrap().count(), 1);
}

#[rstest]
fn lost_index_adopts_files_by_name_and_size(#[from(env)] e: Env) {
    run_build(&e, MOD1, &no_upload("Some List")).1.unwrap();
    fs::remove_file(e.settings.cache_dir.join("archives.json")).unwrap();
    let (again, _) = run_build(&e, MOD1, &no_upload("Some List"));
    assert!(again.downloads.borrow().is_empty());
    assert_eq!(fs::read_dir(&e.settings.downloads_dir).unwrap().count(), 1);
}

#[rstest]
fn direct_url_is_not_downloaded_twice(#[from(env)] e: Env) {
    let text = "https://gitlab.example/g/proj/-/package_files/77/download\n";
    let (first, _) = run_build(&e, text, &no_upload("A List"));
    fs::remove_file(e.settings.cache_dir.join("archives.json")).unwrap();
    let (second, _) = run_build(&e, text, &no_upload("B List"));
    assert_eq!((first.downloads.borrow().len(), second.downloads.borrow().len()), (1, 0));
}

#[rstest]
fn end_to_end(#[from(env)] e: Env) {
    let (client, result) = run_build(&e, MOD12, &BuildOptions { summary: "s".into(), ..opts(Some("My Test List")) });
    let result = result.unwrap();
    assert_eq!(result["url"], "https://www.nexusmods.com/games/morrowind/collections/abc123");
    assert_eq!(result["status"], "draft");
    assert!(!e.settings.openmw_cfg.exists(), "the openmw.cfg of the user must not be touched");

    let sent = client.sent.borrow();
    let (upload, create) = (&sent[0], &sent[1]);
    assert_eq!(
        (upload.0.as_str(), upload.1.as_deref()),
        ("upload", Some(file_name(Path::new(result["bundle"].as_str().unwrap())).as_str()))
    );
    assert_eq!(upload.2, json!(true));
    let data = &create.2;
    assert_eq!(data["collection_schema_id"], 1);
    assert_eq!(data["adult_content"], true); // mod 2 is flagged adult
    let manifest = &data["collection_manifest"];
    assert_eq!(manifest["info"]["name"], "My Test List");
    assert_eq!(manifest["info"]["author"], "Tester");
    let names: Vec<&Value> = manifest["mods"].as_array().unwrap().iter().map(|m| &m["name"]).collect();
    assert_eq!(names, [&json!("Mod 1"), &json!("Mod 2")]); // list order is data order
    let src = &manifest["mods"][0]["source"];
    assert_eq!((&src["type"], &src["mod_id"], &src["file_id"]), (&json!("nexus"), &json!("1"), &json!("10")));
    assert_eq!(src["md5"].as_str().unwrap().len(), 32);

    let out = out(&result);
    let order = read_words(&out.join("load-order.txt"));
    assert_eq!(order, ["Morrowind.esm", "2-20.esp", "1-10.esp"]); // the fake plox reversed the plugins
    let bundle: Value = serde_json::from_str(&fs::read_to_string(out.join("collection.json")).unwrap()).unwrap();
    let listed: Vec<&str> =
        bundle["loadOrder"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(listed, order);

    // The collection.json of the bundle is what `mwpipe run` reads back: ids and load order stay.
    let coll = Collection::load(&out.join("collection.json"), &Overrides::default(), false).unwrap();
    assert_eq!(coll.plugin_order().unwrap(), order);
    assert_eq!(coll.mods.iter().map(crate::collection::Mod::key).collect::<Vec<_>>(), ["1-10", "2-20"]);
}

#[rstest]
fn variant_folders_are_installed_and_recorded(#[from(env)] e: Env) {
    let files = &[("00 Core/core.esp", "c"), ("01 Alt/alt.esp", "a"), ("02 Patch/patch.esp", "p")];
    // the picks come after the URL line they belong to, and need not be next to it
    let text = "https://www.nexusmods.com/morrowind/mods/1\n- nothing.esp\n\
                + https://www.nexusmods.com/morrowind/mods/1 | 00 Core\n+ https://www.nexusmods.com/morrowind/mods/1 | 02 patch\n";
    let mut results = Vec::new();
    for _ in 0..2 {
        // the second time, the unchanged mod is not installed again, but it is still listed
        let client = client_with(archive(files));
        let (result, logs) = crate::util::capture_logs(|| {
            build_collection(&e.settings, client, quiet(), &mut no_reports(), text, &no_upload("Variants"))
        });
        let output: Vec<String> = logs.into_iter().map(|(_, l)| l).collect();
        let output = output.join("\n");
        assert!(
            output.contains("+ https://www.nexusmods.com/morrowind/mods/1?tab=files&file_id=10 | <folder>"),
            "{output}"
        );
        for line in ["[x] 00 Core", "[ ] 01 Alt", "[x] 02 Patch"] {
            assert!(output.contains(line), "{line}");
        }
        results.push(result.unwrap());
    }
    let out = out(&results[0]);
    let mut names = read_words(&out.join("load-order.txt"))[1..].to_vec();
    names.sort();
    assert_eq!(names, ["core.esp", "patch.esp"]); // alt.esp was not installed
    // The choice is in the bundle, so that `mwpipe run` does it again, and overrides.json can still win.
    let coll = Collection::load(&out.join("collection.json"), &Overrides::default(), false).unwrap();
    assert_eq!(coll.mods[0].data_override(), ["00 Core", "02 patch"]);
    let coll = Collection::load(
        &out.join("collection.json"),
        &serde_json::from_value(json!({"mods": {"1-10": {"data": ["01 Alt"]}}})).unwrap(),
        false,
    )
    .unwrap();
    assert_eq!(coll.mods[0].data_override(), ["01 Alt"]);
}

#[rstest]
fn picks_for_several_files_of_one_mod(#[from(env)] e: Env) {
    let variants = || -> crate::testutil::DownloadFn {
        Box::new(|url: &str, dest: &Path| {
            let stem = crate::util::file_stem(Path::new(url));
            let (a, b) = (format!("00 {stem}/a.esp"), format!("01 {stem}/b.esp"));
            fs::write(dest, zip_bytes(&[(a.as_str(), "a"), (b.as_str(), "b")])).unwrap();
        })
    };
    // mod 1 is listed twice: the primary file (id 10, no file_id on the line) and file 11
    let text = "https://www.nexusmods.com/morrowind/mods/1\nhttps://www.nexusmods.com/morrowind/mods/1?file_id=11\n\
                + https://www.nexusmods.com/morrowind/mods/1?tab=files&file_id=10 | 01 1-10\n\
                + https://www.nexusmods.com/morrowind/mods/1?file_id=11 | 00 1-11\n";
    let result = build_with(&e, &client_with(variants()), quiet(), text, &no_upload("Two Files")).unwrap();
    let coll = Collection::load(&out(&result).join("collection.json"), &Overrides::default(), false).unwrap();
    let data: BTreeMap<String, Vec<String>> = coll.mods.iter().map(|m| (m.key(), m.data_override().to_vec())).collect();
    let expected = [("1-10".to_string(), vec!["01 1-10".to_string()]), ("1-11".into(), vec!["00 1-11".into()])];
    assert_eq!(data, BTreeMap::from(expected));
    // a file id that the list does not have
    let bad = format!("{text}+ https://www.nexusmods.com/morrowind/mods/1?file_id=12 | x\n");
    let err = build_with(&e, &client_with(variants()), quiet(), &bad, &no_upload("Two Files")).unwrap_err();
    assert!(err.to_string().contains("file 12"), "{err}");
}

#[rstest]
fn fomod_choices_are_applied_and_recorded(#[from(env)] e: Env) {
    const XML: &str = r#"<config><installSteps><installStep name="Main"><optionalFileGroups>
        <group name="Pick" type="SelectExactlyOne"><plugins>
          <plugin name="A"><files><file source="a.esp"/></files></plugin>
          <plugin name="B"><files><file source="b.esp"/></files></plugin>
        </plugins></group></optionalFileGroups></installStep></installSteps></config>"#;
    let client = client_with(archive(&[("fomod/ModuleConfig.xml", XML), ("a.esp", "a"), ("b.esp", "b")]));
    let text =
        "+ https://www.nexusmods.com/morrowind/mods/1 | Main > Pick > B\nhttps://www.nexusmods.com/morrowind/mods/1\n";
    let (result, logs) = crate::util::capture_logs(|| {
        build_collection(&e.settings, client, quiet(), &mut no_reports(), text, &no_upload("Fomod"))
    });
    let output: Vec<String> = logs.into_iter().map(|(_, l)| l).collect();
    let output = output.join("\n");
    assert!(output.contains("[ ] Main > Pick > A"));
    assert!(output.contains("[x] Main > Pick > B"));
    assert!(
        output.contains("+ https://www.nexusmods.com/morrowind/mods/1?tab=files&file_id=10 | Step > Group > Option")
    );
    let out = out(&result.unwrap());
    assert_eq!(read_words(&out.join("load-order.txt")), ["Morrowind.esm", "b.esp"]);
    let bundle: Value = serde_json::from_str(&fs::read_to_string(out.join("collection.json")).unwrap()).unwrap();
    assert_eq!(
        bundle["mods"][0]["choices"],
        json!({"type": "fomod", "options": [{"name": "Main", "groups": [{"name": "Pick", "choices": [{"name": "B"}]}]}]})
    );
}

#[rstest]
fn disabled_plugin_is_left_out_everywhere(#[from(env)] e: Env) {
    let client = client_with(archive(&[("Data Files/a.esp", "a"), ("Data Files/a (louder).esp", "b")]));
    let seen = Rc::new(RefCell::new(Vec::new()));
    let seen2 = seen.clone();
    let runner: Rc<dyn Runner> = Rc::new(FnRunner::new(move |_: &[String], cfg: &Path, _: &Path| {
        seen2.borrow_mut().push(fs::read_to_string(cfg).unwrap());
        Ok(())
    }));
    let text = "https://www.nexusmods.com/morrowind/mods/1\n- a (louder).esp\n- typo.esp\n";
    let (result, logs) = crate::util::capture_logs(|| {
        build_collection(&e.settings, client, runner, &mut no_reports(), text, &no_upload("Either Or"))
    });
    assert!(seen.borrow()[0].contains("a.esp"));
    assert!(!seen.borrow()[0].contains("louder")); // plox never saw the alternative, so it reports no conflict
    assert!(logs.iter().any(|(level, l)| *level == log::Level::Warn && l.contains("typo.esp")));
    let out = out(&result.unwrap());
    assert_eq!(fs::read_to_string(out.join("load-order.txt")).unwrap(), "Morrowind.esm\na.esp\n");
    let coll = Collection::load(&out.join("collection.json"), &Overrides::default(), false).unwrap();
    assert_eq!(coll.plugin_order().unwrap(), ["Morrowind.esm", "a.esp"]);
    assert!(coll.disabled_plugins().contains("a (louder).esp"));
}

#[rstest]
fn install_puts_the_list_into_the_real_setup(#[from(env)] e: Env) {
    let steps = vec![Step::Download, Step::Install, Step::Configure, Step::Sort];
    let (client, result) =
        run_build(&e, MOD12, &BuildOptions { install_steps: Some(steps), ..opts(Some("Test List")) });
    let result = result.unwrap();
    assert!(client.sent.borrow().is_empty(), "--install must not upload");
    assert_eq!(result["installed"], json!(e.settings.mods_dir.join("test-list")));
    let current: Value =
        serde_json::from_str(&fs::read_to_string(e.settings.state_dir.join("current.json")).unwrap()).unwrap();
    assert_eq!((&current["name"], &current["dir"]), (&json!("Test List"), &json!("collections/modlist-test-list")));
    assert_eq!(
        fs::read_to_string(e.settings.state_dir.join("collections/modlist-test-list/collection.json")).unwrap(),
        fs::read_to_string(out(&result).join("collection.json")).unwrap()
    );
    let mut installed = rglob(&e.settings.mods_dir.join("test-list"), Some(".esp"));
    installed.sort();
    assert_eq!(installed, ["1-10.esp", "2-20.esp"]);
    let cfg = fs::read_to_string(&e.settings.openmw_cfg).unwrap();
    let content: Vec<&str> = cfg.lines().filter_map(|l| l.strip_prefix("content=")).collect();
    assert_eq!(content, ["Morrowind.esm", "2-20.esp", "1-10.esp"]); // the plox order of the build is kept
}

#[rstest]
fn no_upload_and_new_revision(#[from(env)] e: Env) {
    let (client, result) = run_build(&e, MOD1, &no_upload("Another List"));
    assert!(client.sent.borrow().is_empty());
    assert!(result.unwrap().get("url").is_none());
    let (client, result) =
        run_build(&e, MOD1, &BuildOptions { collection_id: Some("42".into()), ..opts(Some("Another List")) });
    assert_eq!(client.sent.borrow()[1].1.as_deref(), Some("42"));
    assert!(result.unwrap().get("url").is_none());
}

#[rstest]
fn a_dry_run_does_not_upload(#[from(env)] mut e: Env) {
    e.settings.dry_run = true;
    let (client, result) = run_build(&e, MOD1, &opts(Some("Dry List")));
    assert!(client.sent.borrow().is_empty());
    assert!(result.unwrap().get("url").is_none());
}

#[rstest]
fn direct_mod_and_cached_rerun(#[from(env)] e: Env) {
    let text = "https://www.nexusmods.com/morrowind/mods/1\nhttps://gitlab.com/modding-openmw/some-tool/-/package_files/99/download\n";
    let (client, result) = run_build(&e, text, &opts(Some("With Direct")));
    result.unwrap();
    let mods = client.sent.borrow()[1].2["collection_manifest"]["mods"].clone();
    assert_eq!(mods[1]["source"]["type"], "direct");
    assert_eq!(mods[1]["name"], "some-tool");
    assert!(mods[1]["source"]["logical_filename"].as_str().unwrap().to_ascii_lowercase().ends_with(".zip")); // found from the content
    let client = client_with(Box::new(|_: &str, _: &Path| panic!("must use the cache")));
    build_with(&e, &client, quiet(), text, &no_upload("With Direct")).unwrap();
}

#[rstest]
fn unresolvable_mod(#[from(env)] e: Env) {
    let text = "https://www.nexusmods.com/morrowind/mods/1\nhttps://www.nexusmods.com/morrowind/mods/4\n";
    let err = run_build(&e, text, &opts(Some("Broken List"))).1.unwrap_err();
    assert!(err.to_string().contains("mods/4"), "{err}");
    let result = run_build(&e, text, &BuildOptions { allow_missing: true, ..opts(Some("Broken List")) }).1.unwrap();
    assert_eq!(result["mods"], 1);
}

#[rstest]
#[case::too_short("ab".to_string())]
#[case::too_long("x".repeat(37))]
fn name_limits(#[case] bad: String) {
    assert!(run_build(&env(), MOD1, &opts(Some(&bad))).1.is_err());
}

#[rstest]
fn build_keeps_only_plugin_files(#[from(env)] e: Env) {
    let files = &[
        ("Data Files/a.esp", "a"),
        ("Data Files/readme.txt", "x"),
        ("Data Files/textures/t.dds", "t"),
        ("Data Files/meshes/sub/m.nif", "m"),
    ];
    for _ in 0..2 {
        // rebuild: the skip path must also keep only the plugins
        build_with(&e, &client_with(archive(files)), quiet(), MOD1, &no_upload("Slim List")).unwrap();
    }
    let mut found = rglob(&e.settings.mods_dir, None);
    found.extend(rglob(&e.settings.state_dir.join("builds/slim-list/ModData"), None));
    assert_eq!(found, ["a.esp"]);
}

fn hint_files() -> Vec<Value> {
    vec![
        json!({"file_id": 10, "name": "BH_FIX", "category_name": "MAIN"}),
        json!({"file_id": 11, "name": "Textures", "category_name": "OPTIONAL"}),
        json!({"file_id": 12, "name": "Meshes", "category_name": "OPTIONAL"}),
        json!({"file_id": 9, "name": "Old", "category_name": "OLD_VERSION"}),
        json!({"file_id": 8, "name": "Update", "category_name": "UPDATE"}),
    ]
}

fn hints(text: &str, files: Vec<Value>) -> Vec<String> {
    let client = FakeClient::default();
    *client.files.borrow_mut() = files.into_iter().map(|f| serde_json::from_value(f).unwrap()).collect();
    let entries = parse_mod_list(text).unwrap().entries;
    let (result, logs) = crate::util::capture_logs(|| resolve(&client, &entries, false));
    result.unwrap();
    logs.into_iter().map(|(_, l)| l).filter(|l| l.contains("no file_id given")).collect()
}

#[test]
fn hint_lists_the_current_files() {
    let hint = hints(MOD1, hint_files()).remove(0);
    for part in ["Mod 1 (mod 1):", "primary file BH_FIX (10)", "3 files", "Meshes (12)"] {
        assert!(hint.contains(part), "{part}: {hint}");
    }
    assert!(!hint.contains("Old"));
}

#[test]
fn same_display_name_is_told_apart_and_long_lists_are_cut() {
    let mut files: Vec<Value> = (0..8)
        .map(|i| json!({"file_id": 20 + i, "name": "Icons", "file_name": format!("icons-{i}.7z"), "category_name": "MAIN"}))
        .collect();
    let mut extra = hint_files()[0].clone();
    extra["file_id"] = json!(99);
    files.push(extra);
    let hint = hints(MOD1, files).remove(0);
    assert!(hint.contains("Icons [icons-0.7z] (20)"));
    assert!(hint.contains("Icons [icons-5.7z] (25)"));
    assert!(!hint.contains("icons-6"));
    assert!(hint.contains(", and 3 more. Add ?file_id=N"), "{hint}");
    assert!(!hint.contains("..."));
}

#[rstest]
#[case::pinned("https://www.nexusmods.com/morrowind/mods/1?file_id=10\n", &[0, 1, 2, 3, 4])]
#[case::one_file_that_is_not_old(MOD1, &[0, 3, 4])]
#[case::no_files(MOD1, &[])]
fn no_hint_when_pinned_or_single_file(#[case] text: &str, #[case] files: &[usize]) {
    let all = hint_files();
    assert_eq!(all.len(), 5);
    let files = files.iter().map(|i| all[*i].clone()).collect();
    assert_eq!(hints(text, files), [] as [String; 0]);
}

#[rstest]
fn zip_bundle_roundtrip(dir: TempDir) {
    let out = dir.path();
    touch(&out.join("collection.json"), br#"{"mods": []}"#);
    let bundle = make_bundle_with(out, None).unwrap();
    assert_eq!(file_name(&bundle), "collection.zip");
    crate::archives::extract_with(
        &bundle,
        &out.join("x"),
        crate::archives::DEFAULT_LIMIT,
        &[],
        std::time::Duration::from_millis(50),
    )
    .unwrap();
    assert_eq!(fs::read_to_string(out.join("x/collection.json")).unwrap(), r#"{"mods": []}"#);
}

#[rstest]
fn seven_zip_command(dir: TempDir) {
    use std::os::unix::fs::PermissionsExt;
    let out = dir.path().join("out");
    touch(&out.join("collection.json"), b"{}");
    let script = touch(&dir.path().join("bin/7z"), b"#!/bin/sh\necho \"$PWD $*\" > ../args.txt\n");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let bundle = make_bundle_with(&out, Some(script)).unwrap();
    assert_eq!(file_name(&bundle), "collection.7z");
    let args = fs::read_to_string(dir.path().join("args.txt")).unwrap();
    // $PWD is the real path: on macOS, the temporary directory is behind the link /var -> /private/var.
    assert_eq!(
        args.trim(),
        format!("{} a -t7z -bso0 -bsp0 collection.7z collection.json", out.canonicalize().unwrap().display())
    );
}

/// A Nexus mod (mod 1, file 10) or a direct mod for `fetch_archives`.
fn listed(nexus: bool, size: Option<u64>) -> ListedMod {
    let entry = if nexus {
        ModEntry { url: String::new(), game: Some("morrowind".into()), mod_id: Some(ModId(1)), file_id: None }
    } else {
        ModEntry {
            url: "https://gitlab.example/g/proj/-/package_files/77/download".into(),
            game: None,
            mod_id: None,
            file_id: None,
        }
    };
    let mut module = ListedMod::new(entry, "Thing".into(), "1".into());
    module.file_id = nexus.then_some(FileId(10));
    module.size = size;
    module
}

#[rstest]
#[case::nexus_mod_and_file(true, Some(FileId(10)), Some("morrowind"), "1-10", "morrowind/1/10")]
#[case::no_file_id(true, None, Some("morrowind"), "1", "morrowind/1")]
#[case::no_game(true, Some(FileId(10)), None, "1-10", "1/10")]
#[case::direct(false, None, None, "Thing", "https://gitlab.example/g/proj/-/package_files/77/download")]
fn keys_of_a_listed_mod(
    #[case] nexus: bool,
    #[case] file_id: Option<FileId>,
    #[case] game: Option<&str>,
    #[case] override_key: &str,
    #[case] cache_key: &str,
) {
    let mut module = listed(nexus, None);
    module.file_id = file_id;
    module.entry.game = game.map(Into::into);
    assert_eq!((module.override_key(), module.cache_key()), (override_key.to_string(), cache_key.to_string()));
}

/// Run `fetch_archives` for one mod with the given archive index. Return the downloaded URLs and the archive.
fn fetch(e: &Env, module: ListedMod, index: &Value) -> (Vec<String>, PathBuf) {
    e.settings.ensure_dirs().unwrap();
    let index_file = e.settings.cache_dir.join("archives.json");
    crate::testutil::write_json(&index_file, index);
    let client = FakeClient::default();
    let mut mods = [module];
    let mut cache = DownloadCache::new(&e.settings);
    crate::util::capture_logs(|| resolve::fetch_archives(&mut cache, &client, &mut mods, &index_file, None)).0.unwrap();
    let [module] = mods;
    let archive = module.archive.unwrap();
    assert_eq!(module.md5.unwrap(), crate::util::md5sum(&archive).unwrap());
    (client.downloads.take(), archive)
}

const NEXUS_URL: &str = "https://cdn.example/1-10.zip";
const NEXUS_KEY: &str = "morrowind/1/10";

#[rstest]
#[case::empty_index(json!({}), true)]
#[case::valid_entry(json!({NEXUS_KEY: {"file": "old.zip", "md5": "MD5"}}), false)]
#[case::other_md5(json!({NEXUS_KEY: {"file": "old.zip", "md5": "0123"}}), true)]
#[case::missing_file(json!({NEXUS_KEY: {"file": "gone.zip", "md5": "MD5"}}), true)]
#[case::no_file(json!({NEXUS_KEY: {"file": "", "md5": "MD5"}}), true)]
fn archive_index_is_used(#[from(env)] e: Env, #[case] index: Value, #[case] download: bool) {
    let old = touch(&e.settings.downloads_dir.join("old.zip"), b"old archive");
    let md5 = crate::util::md5sum(&old).unwrap();
    let index: Value = serde_json::from_str(&index.to_string().replace("MD5", &md5)).unwrap();
    let (downloads, archive) = fetch(&e, listed(true, None), &index);
    assert_eq!(downloads, if download { vec![NEXUS_URL.to_string()] } else { vec![] });
    assert_eq!(file_name(&archive), if download { "1-10.zip" } else { "old.zip" });
}

#[rstest]
#[case::not_there(&[], None, true, "1-10.zip")]
#[case::there_without_size(&[("1-10.zip", "x")], None, false, "1-10.zip")]
#[case::there_with_the_size(&[("1-10.zip", "x")], Some(1), false, "1-10.zip")]
#[case::older_name(&[("1-10-1-10.zip", "x")], Some(1), false, "1-10-1-10.zip")]
#[case::same_name_other_size(&[("1-10.zip", "xx")], Some(1), true, "1-10-1-10.zip")]
fn nexus_archive_in_the_downloads(
    #[from(env)] e: Env,
    #[case] files: &[(&str, &str)],
    #[case] size: Option<u64>,
    #[case] download: bool,
    #[case] expected: &str,
) {
    for (name, content) in files {
        touch(&e.settings.downloads_dir.join(name), content.as_bytes());
    }
    let (downloads, archive) = fetch(&e, listed(true, size), &json!({}));
    assert_eq!(downloads, if download { vec![NEXUS_URL.to_string()] } else { vec![] });
    assert_eq!(file_name(&archive), expected);
}

#[rstest]
#[case::not_there(&[], true, "Thing-77.zip")]
#[case::earlier_download(&["Thing-77.zip"], false, "Thing-77.zip")]
#[case::unfinished_download(&["Thing-77.part"], true, "Thing-77.zip")]
#[case::other_files(&["other.zip", "Thing-770.zip"], true, "Thing-77.zip")]
fn direct_archive_in_the_downloads(
    #[from(env)] e: Env,
    #[case] files: &[&str],
    #[case] download: bool,
    #[case] expected: &str,
) {
    for (i, name) in files.iter().enumerate() {
        touch(&e.settings.downloads_dir.join(name), &zip_bytes(&[("a.esp", &i.to_string())]));
    }
    let (downloads, archive) = fetch(&e, listed(false, None), &json!({}));
    assert_eq!(downloads.len(), usize::from(download));
    assert_eq!(file_name(&archive), expected);
}
