use std::cell::RefCell;
use std::collections::HashMap;

use rstest::rstest;
use serde_json::json;

use super::*;
use crate::modlist::{PickTarget, parse_mod_list};
use crate::nexus::{FileId, ModId, Request, Response};
use crate::testutil::FakeClient;

/// A request that `UrlHttp` received: the URL and the headers.
type Sent = (String, Vec<(String, String)>);

/// An `Http` that answers by URL and records the requests. An unknown URL gets 404.
#[derive(Default)]
struct UrlHttp {
    answers: HashMap<String, (u16, Value)>,
    sent: RefCell<Vec<Sent>>,
}

impl UrlHttp {
    fn with(answers: &[(&str, Value)]) -> Self {
        UrlHttp {
            answers: answers.iter().map(|(u, v)| (u.to_string(), (200, v.clone()))).collect(),
            ..UrlHttp::default()
        }
    }
}

impl Http for UrlHttp {
    fn send(&self, request: Request) -> Result<Response> {
        self.sent.borrow_mut().push((request.url.clone(), request.headers.clone()));
        let (status, body) = self.answers.get(&request.url).cloned().unwrap_or((404, json!("not found")));
        Ok(Response { status, body: Box::new(std::io::Cursor::new(body.to_string().into_bytes())) })
    }
}

fn file(id: u64, name: &str, category: &str, uploaded: u64) -> ModFile {
    ModFile {
        file_id: Some(FileId(id)),
        name: Some(name.into()),
        category_name: Some(category.into()),
        uploaded_timestamp: Some(uploaded),
        ..ModFile::default()
    }
}

#[rstest]
#[case::name("i-heart-vanilla", "i-heart-vanilla")]
#[case::url("https://modding-openmw.com/lists/total-overhaul/", "total-overhaul")]
#[case::url_with_page("https://modding-openmw.com/lists/total-overhaul/12", "total-overhaul")]
fn list_names(#[case] text: &str, #[case] expected: &str) {
    assert_eq!(list_name(text).unwrap(), expected);
}

#[rstest]
#[case::empty("")]
#[case::path("../api")]
#[case::upper_case("Total-Overhaul")]
#[case::other_url("https://modding-openmw.com/mods/x/")]
fn bad_list_names(#[case] text: &str) {
    assert!(list_name(text).is_err());
}

#[rstest]
#[case::plain("A/00 Core", Some("A/00 Core"))]
#[case::windows("A\\00 Core\\", Some("A/00 Core"))]
#[case::dots("./A/./b", Some("A/b"))]
#[case::parent("A/../../etc", None)]
fn clean_paths(#[case] path: &str, #[case] expected: Option<&str>) {
    assert_eq!(clean_path(path).as_deref(), expected);
}

#[rstest]
#[case::newest_current(vec![file(1, "Main", "MAIN", 10), file(2, "main", "MAIN", 30), file(3, "Main", "OLD_VERSION", 50)], Some(2), 2)]
#[case::only_old_files(vec![file(3, "Main", "OLD_VERSION", 50), file(4, "Main", "ARCHIVED", 60)], Some(4), 2)]
#[case::other_names(vec![file(1, "Other", "MAIN", 10)], None, 0)]
fn files_are_picked_by_name(#[case] files: Vec<ModFile>, #[case] expected: Option<u64>, #[case] count: usize) {
    let (picked, found) = pick_file(&files, " Main ");
    assert_eq!((picked.and_then(|f| f.file_id), found), (expected.map(FileId), count));
}

#[test]
fn previews_give_folders_and_data_roots() {
    let tree = json!({"children": [
        {"path": "000 Core", "name": "000 Core", "type": "directory", "children": [
            {"path": "000 Core\\Meshes", "name": "Meshes", "type": "directory", "children": []}
        ]},
        {"path": "readme.txt", "name": "readme.txt", "type": "file"}
    ]});
    let preview = Preview::parse(&tree);
    assert!(preview.has("000 core") && preview.has("000 Core/meshes"));
    assert!(!preview.has(".")); // no data at the root
    let root = Preview::parse(&json!({"children": [{"path": "Plugin.ESP", "type": "file"}]}));
    assert!(root.has("."));
}

const LIST_URL: &str = "https://modding-openmw.com/api/lists/test-list";
const CFG_URL: &str = "https://modding-openmw.com/api/cfg-generator/test-list";
const GO_HOME_PACKAGES: &str =
    "https://gitlab.com/api/v4/projects/modding-openmw%2Fgo-home/packages?sort=desc&per_page=100";
const GO_HOME_FILES: &str = "https://gitlab.com/api/v4/projects/modding-openmw%2Fgo-home/packages/7/package_files";
/// Nexus gives the preview link with a space; the importer requests the encoded URL.
const PREVIEW_A: &str = "https://file-metadata.nexusmods.com/file/nexus-files-s3-meta/100/2/a b.7z.json";
const PREVIEW_A_SENT: &str = "https://file-metadata.nexusmods.com/file/nexus-files-s3-meta/100/2/a%20b.7z.json";
const PREVIEW_B: &str = "https://file-metadata.nexusmods.com/file/nexus-files-s3-meta/100/2/b.7z.json";

fn download(file_name: &str, extract_to: &str) -> Value {
    json!({"direct_download": null, "file_name": file_name, "extract_to": extract_to, "nexus_file_id": null,
           "pinned": false, "actions": []})
}

fn momw_list() -> Value {
    json!([
        {"name": "Set your Site Settings", "url": "/settings/", "download_info": [download("", "Settings")]},
        {"name": "Buy and Install Morrowind", "url": "https://store.steampowered.com/app/22320/", "download_info": [],
         "data_paths": []},
        {"name": "Official Plugins", "slug": "official-plugins", "url": "https://www.nexusmods.com/morrowind/mods/1",
         "download_info": [download("Plugins Patched", "OfficialPlugins")],
         "data_paths": ["OfficialPlugins/00 adamantium armor", "OfficialPlugins\\01 area effect arrows"],
         "usage_notes": "Read <b>this</b>."},
        {"name": "Shared Folder", "url": "https://www.nexusmods.com/morrowind/mods/2",
         "download_info": [download("Replacer", "Shared"), download("Core Files", "Shared")],
         "data_paths": ["Shared", "Shared/000 Core"]},
        {"name": "Merged Folder", "url": "https://www.nexusmods.com/morrowind/mods/4",
         "download_info": [download("Part A", "Merged"), download("Part B", "Merged")], "data_paths": ["Merged"]},
        {"name": "Unused Atlas", "url": "https://www.nexusmods.com/morrowind/mods/5",
         "download_info": [download("Main", "UA/Main"), download("Atlas", "UA/Atlas")], "data_paths": ["UA/Main"]},
        {"name": "No Previews", "url": "https://www.nexusmods.com/morrowind/mods/6",
         "download_info": [download("One", "NP"), download("Two", "NP")], "data_paths": ["NP/A", "NP/B"]},
        {"name": "Harvest Lights", "url": "https://modding-openmw.gitlab.io/harvest-lights/",
         "download_info": [{"direct_download": "https://gitlab.com/modding-openmw/harvest-lights/-/package_files/9/download",
                            "file_name": null, "extract_to": "HarvestLights", "nexus_file_id": null, "pinned": false,
                            "actions": [{"action": "remove", "path": "HarvestLights/readme.txt"},
                                        {"action": "remove", "paths": (0..20).map(|n| format!("HarvestLights/textures/long_texture_name_{n:02}.dds")).collect::<Vec<_>>()}]}],
         "data_paths": ["HarvestLights"]},
        {"name": "Evil\n= evil.esp", "url": "https://www.nexusmods.com/morrowind/mods/3",
         "download_info": [download("Gone", "Evil")], "data_paths": ["Evil/../../outside"]},
        {"name": "Go Home", "url": "https://modding-openmw.gitlab.io/go-home/",
         "download_info": [download("Go Home", "GoHome")], "data_paths": ["GoHome"]},
        {"name": "Mesh Fix", "url": "https://web.archive.org/web/2015/http://mw.modhistory.com/download-1",
         "dl_url": "/files/Mesh Fix v1.2.7z", "download_info": [download("Mesh Fix", "MeshFix")],
         "data_paths": ["MeshFix"]},
        {"name": "On Mega", "url": "https://mega.nz/#!abc", "data_paths": ["OnMega"],
         "download_info": [{"direct_download": "https://mega.nz/#!abc!def", "extract_to": "OnMega"}]},
        {"name": "Manual Mod", "url": "https://example.org/manual-mod/", "download_info": [download("x", "Manual")],
         "data_paths": ["Manual"]}
    ])
}

fn cfg() -> Value {
    json!({"openmw_cfg": {
        "content files": "content=Morrowind.esm\ncontent=adamantiumarmor.esp\ncontent=Bad/Path.esp\ncontent=FMI_#Hash.esp\ncontent=Bad #comment.esp\ncontent=harvest-lights.omwscripts",
        "groundcover files": "groundcover=Grass.esp",
        "fallback values": "#\n# For: Fonts\n#\nfallback=Fonts_Font_0,pelagiad\nfallback=Fonts_Font_2,ayembedt"
    }})
}

fn fake_nexus() -> FakeClient {
    let client = FakeClient::default();
    let mut by_mod = client.files_by_mod.borrow_mut();
    by_mod.insert(ModId(1), vec![file(10, "Plugins Patched", "MAIN", 1), file(11, "Plugins Patched", "MAIN", 2)]);
    let with_preview =
        |id, name: &str, link: &str| ModFile { content_preview_link: Some(link.into()), ..file(id, name, "MAIN", 1) };
    by_mod.insert(ModId(2), vec![with_preview(20, "Replacer", PREVIEW_A), with_preview(21, "Core Files", PREVIEW_B)]);
    by_mod.insert(ModId(3), vec![]);
    by_mod.insert(ModId(4), vec![file(40, "Part A", "MAIN", 1), file(41, "Part B", "MAIN", 1)]);
    by_mod.insert(ModId(5), vec![file(50, "Main", "MAIN", 1), file(51, "Atlas", "MAIN", 1)]);
    by_mod.insert(ModId(6), vec![file(60, "One", "MAIN", 1), file(61, "Two", "MAIN", 1)]);
    drop(by_mod);
    client
}

fn import(http: &UrlHttp) -> (Result<String>, Vec<(log::Level, String)>) {
    crate::util::capture_logs(|| import_list(http, &fake_nexus(), "test-list"))
}

fn http() -> UrlHttp {
    UrlHttp::with(&[
        (LIST_URL, momw_list()),
        (CFG_URL, cfg()),
        (PREVIEW_A_SENT, json!({"children": [{"path": "Textures", "type": "directory", "children": []}]})),
        (PREVIEW_B, json!({"children": [{"path": "000 Core", "type": "directory", "children": []}]})),
        (GO_HOME_PACKAGES, json!([{"id": 7, "version": "1.2"}, {"id": 6, "version": "1.1"}])),
        (
            GO_HOME_FILES,
            json!([{"id": 70, "file_name": "go-home.zip.sha256sum.txt"}, {"id": 71, "file_name": "go-home.zip"}]),
        ),
    ])
}

#[test]
fn import_writes_a_mod_list_that_build_collection_reads() {
    let http = http();
    let (text, logs) = import(&http);
    let text = text.unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let has = |line: &str| lines.contains(&line);

    // pinned to the newest file of that name, with one '+' line for each data path
    let plugins = "https://www.nexusmods.com/morrowind/mods/1?file_id=11";
    assert!(has(plugins) && has(&format!("+ {plugins} | 00 adamantium armor")), "{text}");
    assert!(has(&format!("+ {plugins} | 01 area effect arrows")));
    assert!(has("# == Official Plugins (https://modding-openmw.com/mods/official-plugins/)"));
    assert!(has("# Read the usage notes on the mod page of Modding-OpenMW.com."));
    // two archives in one folder: the previews tell which archive has which data path
    assert!(has("+ https://www.nexusmods.com/morrowind/mods/2?file_id=20 | ."));
    assert!(has("+ https://www.nexusmods.com/morrowind/mods/2?file_id=21 | 000 Core"));
    // two archives in one folder that is the only data path: each archive gives its root, without previews
    assert!(has("+ https://www.nexusmods.com/morrowind/mods/4?file_id=40 | ."));
    assert!(has("+ https://www.nexusmods.com/morrowind/mods/4?file_id=41 | ."));
    // an archive in a folder without data paths: OpenMW does not load it, so it is a comment
    assert!(has("+ https://www.nexusmods.com/morrowind/mods/5?file_id=50 | ."));
    assert!(has("# The list does not use this archive: https://www.nexusmods.com/morrowind/mods/5?file_id=51"));
    assert!(!text.contains("no data path uses https://www.nexusmods.com/morrowind/mods/5"));
    // a shared folder without previews
    assert!(has("# ! no archive has a content preview, so the data path is not assigned: NP/A"), "{text}");
    // a long action: short in the log, complete in the mod list
    assert!(text.contains("long_texture_name_19.dds"));
    assert!(
        logs.iter().any(|(_, l)| l.ends_with("MOMW action not applied: remove 20 paths (the mod list has them all)"))
    );
    assert!(logs.iter().all(|(_, l)| !l.contains("long_texture_name")));
    // a direct download; its action is not applied
    let direct = "https://gitlab.com/modding-openmw/harvest-lights/-/package_files/9/download";
    assert!(has(direct) && has(&format!("+ {direct} | .")));
    assert!(text.contains("# ! MOMW action not applied: {\"action\":\"remove\""));
    // a GitLab package (the archive, not the checksum file) and a copy on modding-openmw.com
    assert!(has("https://gitlab.com/modding-openmw/go-home/-/package_files/71/download"), "{text}");
    assert!(has("https://modding-openmw.com/files/Mesh%20Fix%20v1.2.7z"));
    // problems are comments, and a name from the JSON cannot add a line
    assert!(text.contains("# ! no file named \"Gone\" on Nexus"));
    assert!(text.contains("# ! data path refused (it leaves its folder): Evil/../../outside"));
    assert!(text.contains("# == Evil = evil.esp"));
    assert!(text.contains("# ! no download link; download it manually: https://example.org/manual-mod/"));
    assert!(!text.contains("settings") && !text.contains("Buy and Install"));
    assert!(text.contains("# 2 entries of the list are not mods"));
    // the load order
    assert!(has("= Morrowind.esm") && has("= adamantiumarmor.esp") && has("= harvest-lights.omwscripts"));
    assert!(has("# ! plugin name refused: Bad/Path.esp") && has("# ! plugin name refused: Bad #comment.esp"));
    assert!(has("= FMI_#Hash.esp"));
    assert!(has("#   Grass.esp"));
    assert!(text.contains("The list sets 2 fallback= values."));
    assert!(text.contains("# ! mega.nz needs a browser; download it manually"));
    assert!(text.contains("# 12 problems."), "{text}");
    assert!(logs.iter().any(|(_, l)| l.contains("2 current Nexus files are named \"Plugins Patched\"")));

    let parsed = parse_mod_list(&text).unwrap();
    assert_eq!(parsed.entries.len(), 11);
    assert_eq!(
        parsed.load_order,
        ["Morrowind.esm", "adamantiumarmor.esp", "FMI_#Hash.esp", "harvest-lights.omwscripts"]
    );
    let folders: Vec<&PickTarget> = parsed.picks.iter().map(|p| &p.target).collect();
    assert_eq!(folders.len(), 10);
}

#[test]
fn a_gitlab_variant_selects_the_package_by_version() {
    let mut list = momw_list();
    let go_home = list.as_array_mut().unwrap().iter_mut().find(|m| m["name"] == "Go Home").unwrap();
    go_home["url"] = json!("https://modding-openmw.gitlab.io/go-home/1.1");
    let mut http = http();
    http.answers.insert(LIST_URL.into(), (200, list));
    let six = GO_HOME_FILES.replace("/7/", "/6/");
    http.answers.insert(six, (200, json!([{"id": 60, "file_name": "go-home.7z"}])));
    let text = import(&http).0.unwrap();
    assert!(text.contains("\nhttps://gitlab.com/modding-openmw/go-home/-/package_files/60/download\n"), "{text}");
}

#[test]
fn the_key_is_not_sent_to_momw_or_the_previews() {
    let http = http();
    import(&http).0.unwrap();
    let sent = http.sent.borrow();
    assert!(sent.iter().any(|(u, _)| u == PREVIEW_B));
    assert!(sent.iter().all(|(_, headers)| headers.iter().all(|(name, _)| name != "apikey")));
}

#[test]
fn previews_off_nexusmods_are_not_fetched() {
    let client = fake_nexus();
    let link = "https://evil.example.org/preview.json";
    let bad = ModFile { content_preview_link: Some(link.into()), ..file(20, "Replacer", "MAIN", 1) };
    client.files_by_mod.borrow_mut().insert(ModId(2), vec![bad, file(21, "Core Files", "MAIN", 1)]);
    let http = http();
    let text = crate::util::capture_logs(|| import_list(&http, &client, "test-list")).0.unwrap();
    assert!(http.sent.borrow().iter().all(|(u, _)| u != link));
    assert!(text.contains("# ! no archive has a content preview, so the data path is not assigned: Shared"));
}

#[test]
fn an_unknown_list_names_the_lists() {
    let http = UrlHttp::with(&[("https://modding-openmw.com/api/lists", json!(["i-heart-vanilla", "total-overhaul"]))]);
    let err = import(&http).0.unwrap_err().to_string();
    assert!(err.contains("no list \"test-list\"") && err.contains("i-heart-vanilla, total-overhaul"), "{err}");
}

#[rstest]
#[case::space("https://h.example/a/b c.7z.json", "https://h.example/a/b%20c.7z.json")]
#[case::quote_and_parens(
    "https://h.example/Ald'Ruhn (TR).rar.json",
    "https://h.example/Ald%27Ruhn%20%28TR%29.rar.json"
)]
#[case::already_encoded("https://h.example/a%20b.json", "https://h.example/a%20b.json")]
#[case::lone_percent("https://h.example/100% c.json", "https://h.example/100%25%20c.json")]
#[case::no_path("https://h.example", "https://h.example")]
fn urls_get_an_encoded_path(#[case] url: &str, #[case] expected: &str) {
    assert_eq!(encode_url(url), expected);
}

fn importer<'a>(http: &'a UrlHttp, client: &'a FakeClient) -> Importer<'a> {
    Importer {
        http,
        client,
        files: RefCell::new(HashMap::new()),
        previews: RefCell::new(HashMap::new()),
        missing_previews: Cell::new(0),
        problems: RefCell::new(Vec::new()),
    }
}

#[test]
fn a_missing_preview_is_not_a_warning() {
    let http = UrlHttp::default();
    let client = fake_nexus();
    let importer = importer(&http, &client);
    let (preview, logs) = crate::util::capture_logs(|| importer.preview(PREVIEW_A));
    assert!(preview.is_none());
    assert_eq!(importer.missing_previews.get(), 1);
    assert!(logs.iter().all(|(level, _)| *level > log::Level::Warn), "{logs:?}");
}

#[test]
fn a_nexus_api_error_is_not_a_missing_file() {
    let client = fake_nexus();
    client.failing_mods.borrow_mut().insert(ModId(1));
    let http = http();
    let text = crate::util::capture_logs(|| import_list(&http, &client, "test-list")).0.unwrap();
    let expected = "# ! Nexus file list not read, so the file \"Plugins Patched\" is not known: The Nexus rate limit";
    assert!(text.contains(expected), "{text}");
    assert!(!text.contains("no file named \"Plugins Patched\""), "{text}");
}

#[test]
fn an_archive_without_extract_to_is_the_root() {
    let list = json!([{"name": "No Folder", "url": "https://www.nexusmods.com/morrowind/mods/4",
                       "download_info": [{"file_name": "Part A"}], "data_paths": ["00 Core"]}]);
    let mut http = http();
    http.answers.insert(LIST_URL.into(), (200, list));
    let text = import(&http).0.unwrap();
    assert!(text.contains("\n+ https://www.nexusmods.com/morrowind/mods/4?file_id=40 | 00 Core\n"), "{text}");
    assert!(!text.contains("does not use"), "{text}");
}

#[rstest]
#[case::project("https://modding-openmw.gitlab.io/go-home/", true)]
#[case::variant("https://modding-openmw.gitlab.io/go-home/1.1", true)]
#[case::dot_dot("https://modding-openmw.gitlab.io/../", false)]
#[case::dot_dot_variant("https://modding-openmw.gitlab.io/go-home/..", false)]
#[case::dash_start("https://modding-openmw.gitlab.io/-x/", false)]
fn gitlab_pages_have_safe_names(#[case] url: &str, #[case] matches: bool) {
    assert_eq!(GITLAB_PAGE.is_match(url), matches);
}

#[test]
fn a_preview_link_off_nexus_is_logged_on_one_line() {
    let http = UrlHttp::default();
    let client = fake_nexus();
    let importer = importer(&http, &client);
    let (_, logs) = crate::util::capture_logs(|| importer.preview("https://evil.example/\u{1b}[2J\nfake line"));
    assert!(logs.iter().all(|(_, l)| !l.chars().any(char::is_control)), "{logs:?}");
}
