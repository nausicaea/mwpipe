//! A small FOMOD (fomod/ModuleConfig.xml) interpreter. It applies the choices of the collection author again.
//!
//! Vortex records the choices in this format: [{name: step, groups: [{name: group, choices: [{name, idx}]}]}].
//! A group with no recorded choices uses the installer defaults (Required/Recommended).
//! Supported: requiredInstallFiles, installSteps with visibility, plugin types, condition flags and
//! conditionalFileInstalls. Not supported (rare for Morrowind): script-based installers.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use roxmltree::{Document, Node, ParsingOptions};

use crate::archives::{gib, tree_size};
use crate::bail;
use crate::collection::{Choice, ChoiceStep};
use crate::util::{
    Context, Error, Result, copy_tree, create_parent, file_name, is_inside, norm_rel, resolve_ci, safe_join,
};

/// The deepest level of an XML element. Real installers use approximately 12 levels. `deps_met` calls itself for each
/// level, thus a file without this limit can use all of the stack.
const MAX_DEPTH: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Install {
    pub source: String,
    pub destination: String,
    pub priority: i64,
    pub is_folder: bool,
}

/// One group of the installer as the user saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportLine {
    pub step: String,
    pub group: String,
    /// The group type, for example "SelectExactlyOne".
    pub kind: String,
    pub options: Vec<ReportOption>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportOption {
    pub name: String,
    pub chosen: bool,
}

pub fn find_module_config(root: &Path) -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = crate::util::walk_files(root)
        .into_iter()
        .filter(|p| {
            file_name(p).eq_ignore_ascii_case("moduleconfig.xml")
                && p.parent().is_some_and(|d| file_name(d).eq_ignore_ascii_case("fomod"))
        })
        .collect();
    found.sort_by_key(|p| p.components().count()); // stable: the shallowest first
    found.into_iter().next()
}

/// Decode an XML file. FOMOD files are often UTF-16 with a byte order mark.
fn decode_xml(bytes: &[u8]) -> String {
    let utf16 = |bytes: &[u8], le: bool| {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) })
            .collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xff, 0xfe, rest @ ..] => utf16(rest, true),
        [0xfe, 0xff, rest @ ..] => utf16(rest, false),
        [b'<', 0, ..] => utf16(bytes, true),
        [0, b'<', ..] => utf16(bytes, false),
        [0xef, 0xbb, 0xbf, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

fn children<'a, 'i>(node: Node<'a, 'i>, tag: &'a str) -> impl Iterator<Item = Node<'a, 'i>> + 'a {
    node.children().filter(move |c| c.is_element() && c.tag_name().name() == tag)
}

fn child<'a, 'i>(node: Node<'a, 'i>, tag: &'a str) -> Option<Node<'a, 'i>> {
    children(node, tag).next()
}

/// The elements at a path of tags below `node` (ElementTree's `findall("a/b")`).
fn find_all<'a, 'i>(node: Node<'a, 'i>, path: &[&'a str]) -> Vec<Node<'a, 'i>> {
    let mut nodes = vec![node];
    for tag in path {
        nodes = nodes.into_iter().flat_map(|n| children(n, tag)).collect();
    }
    nodes
}

fn attr<'a>(node: Node<'a, '_>, name: &str, default: &'a str) -> &'a str {
    node.attribute(name).unwrap_or(default)
}

/// Read a FOMOD ModuleConfig.xml and find the files that the recorded choices install.
///
/// Use `plan` to get the list of files and `install` to copy them.
pub struct FomodInstaller {
    base: PathBuf, // paths in the XML are relative to this folder
    xml: String,
    choices: Vec<ChoiceStep>,
    limit: u64, // bytes that `install` copies in total; one folder can be installed many times
    pub flags: HashMap<String, String>,
    pub planned: Vec<Install>,
    pub report: Vec<ReportLine>,
    used: HashSet<(String, String)>, // (step, group) pairs that recorded choices applied to
}

impl FomodInstaller {
    pub fn new(module_config: &Path, choices: &[ChoiceStep], limit: u64) -> Result<Self> {
        let base = module_config.parent().and_then(Path::parent).unwrap_or(Path::new(".")).to_path_buf();
        let xml = decode_xml(&fs::read(module_config).ctx(module_config)?);
        let doc = Document::parse_with_options(&xml, Self::options())
            .map_err(|err| Error::new(format!("{}: {err}", module_config.display())))?;
        if doc.descendants().any(|node| node.is_element() && node.ancestors().nth(MAX_DEPTH + 1).is_some()) {
            bail!("{}: the XML elements have more than {MAX_DEPTH} levels", module_config.display());
        }
        Ok(FomodInstaller {
            base,
            xml,
            choices: choices.to_vec(),
            limit,
            flags: HashMap::new(),
            planned: Vec::new(),
            report: Vec::new(),
            used: HashSet::new(),
        })
    }

    #[cfg(test)]
    pub fn with_default_limit(module_config: &Path, choices: &[ChoiceStep]) -> Result<Self> {
        Self::new(module_config, choices, crate::archives::DEFAULT_LIMIT)
    }

    fn options<'a>() -> ParsingOptions<'a> {
        ParsingOptions { allow_dtd: true, ..ParsingOptions::default() }
    }

    // -- conditions --------------------------------------------------------------------------------

    fn deps_met(&self, deps: Option<Node>) -> bool {
        let Some(deps) = deps else { return true };
        let results: Vec<bool> = deps
            .children()
            .filter(Node::is_element)
            .map(|c| match c.tag_name().name() {
                "flagDependency" => {
                    self.flags.get(attr(c, "flag", "")).map_or("", String::as_str) == attr(c, "value", "")
                }
                "fileDependency" => {
                    let wanted = norm_rel(attr(c, "file", "")).to_lowercase();
                    let present = self.planned.iter().any(|i| norm_rel(&i.destination).to_lowercase() == wanted);
                    present == (attr(c, "state", "Active") == "Active")
                }
                "dependencies" => self.deps_met(Some(c)),
                _ => true, // gameDependency, fommDependency, ... always satisfied here
            })
            .collect();
        if attr(deps, "operator", "And") == "And" { results.iter().all(|r| *r) } else { results.iter().any(|r| *r) }
    }

    fn plugin_type(&self, plugin: Node) -> String {
        let Some(desc) = child(plugin, "typeDescriptor") else { return "Optional".into() };
        if let Some(plain) = child(desc, "type") {
            return attr(plain, "name", "Optional").into();
        }
        let dep = child(desc, "dependencyType");
        for pattern in dep.map(|d| find_all(d, &["patterns", "pattern"])).unwrap_or_default() {
            if self.deps_met(child(pattern, "dependencies")) {
                return child(pattern, "type").map_or("Optional", |t| attr(t, "name", "Optional")).into();
            }
        }
        dep.and_then(|d| child(d, "defaultType")).map_or("Optional", |t| attr(t, "name", "Optional")).into()
    }

    // -- selection ---------------------------------------------------------------------------------

    fn recorded(&self, step: &str, group: &str) -> Option<Vec<Choice>> {
        let steps = self.choices.iter().filter(|s| s.name == step);
        steps.flat_map(|s| &s.groups).find(|g| g.name == group).map(|g| g.choices.clone())
    }

    fn select<'a, 'i>(&mut self, step: &str, group: Node<'a, 'i>) -> Vec<Node<'a, 'i>> {
        let plugins = find_all(group, &["plugins", "plugin"]);
        let group_name = attr(group, "name", "");
        if let Some(recorded) = self.recorded(step, group_name) {
            self.used.insert((step.to_string(), group_name.to_string()));
            let mut chosen = Vec::new();
            for choice in recorded {
                let name = choice.name.as_deref();
                let by_name = plugins.iter().find(|p| p.attribute("name").is_some_and(|n| Some(n) == name));
                let idx = choice.index.and_then(|i| usize::try_from(i).ok());
                match (by_name, idx) {
                    (Some(p), _) => chosen.push(*p),
                    (None, Some(i)) if i < plugins.len() => chosen.push(plugins[i]),
                    _ => log::warn!("FOMOD: option {:?} not found in {step} > {group_name}", name.unwrap_or("")),
                }
            }
            return chosen;
        }
        let kind = attr(group, "type", "SelectAny");
        if kind == "SelectAll" {
            return plugins;
        }
        let mut defaults: Vec<Node> = plugins
            .iter()
            .copied()
            .filter(|p| matches!(self.plugin_type(*p).as_str(), "Required" | "Recommended"))
            .collect();
        if matches!(kind, "SelectExactlyOne" | "SelectAtLeastOne") && defaults.is_empty() {
            defaults = plugins.iter().copied().filter(|p| self.plugin_type(*p) != "NotUsable").take(1).collect();
        }
        if matches!(kind, "SelectExactlyOne" | "SelectAtMostOne") {
            defaults.truncate(1);
        }
        defaults
    }

    fn queue_files(&mut self, files: Option<Node>) {
        let Some(files) = files else { return };
        for item in files.children().filter(Node::is_element) {
            let tag = item.tag_name().name();
            if tag != "file" && tag != "folder" {
                continue;
            }
            let source = attr(item, "source", "").to_string();
            let destination = match item.attribute("destination") {
                None if tag == "file" => source.clone(),
                dest => dest.unwrap_or("").to_string(),
            };
            let priority = attr(item, "priority", "0").trim().parse().unwrap_or(0);
            self.planned.push(Install { source, destination, priority, is_folder: tag == "folder" });
        }
    }

    // -- run ---------------------------------------------------------------------------------------

    pub fn plan(&mut self) -> Result<Vec<Install>> {
        let xml = self.xml.clone();
        let doc = Document::parse_with_options(&xml, Self::options())?;
        let root = doc.root_element();
        self.queue_files(child(root, "requiredInstallFiles"));
        for step in find_all(root, &["installSteps", "installStep"]) {
            if !self.deps_met(child(step, "visible")) {
                continue;
            }
            let step_name = attr(step, "name", "");
            for group in find_all(step, &["optionalFileGroups", "group"]) {
                let selected = self.select(step_name, group);
                let options = find_all(group, &["plugins", "plugin"])
                    .into_iter()
                    .map(|p| ReportOption { name: attr(p, "name", "").to_string(), chosen: selected.contains(&p) })
                    .collect();
                self.report.push(ReportLine {
                    step: step_name.to_string(),
                    group: attr(group, "name", "").to_string(),
                    kind: attr(group, "type", "SelectAny").to_string(),
                    options,
                });
                for plugin in selected {
                    self.queue_files(child(plugin, "files"));
                    for flag in find_all(plugin, &["conditionFlags", "flag"]) {
                        self.flags
                            .insert(attr(flag, "name", "").to_string(), flag.text().unwrap_or("").trim().to_string());
                    }
                }
            }
        }
        for pattern in find_all(root, &["conditionalFileInstalls", "patterns", "pattern"]) {
            if self.deps_met(child(pattern, "dependencies")) {
                self.queue_files(child(pattern, "files"));
            }
        }
        for s in &self.choices {
            for g in &s.groups {
                let key = (s.name.clone(), g.name.clone());
                if !self.used.contains(&key) {
                    log::warn!(
                        "FOMOD: no step {:?} with group {:?} (hidden or misspelled); mwpipe ignores the choices",
                        key.0,
                        key.1
                    );
                }
            }
        }
        Ok(self.planned.clone())
    }

    pub fn install(&mut self, dest: &Path) -> Result<()> {
        fs::create_dir_all(dest).ctx(dest)?;
        let mut copied = 0u64;
        let mut plan = self.plan()?;
        // Lower priority first, so that files with higher priority overwrite them. The sort is stable for equal priority.
        plan.sort_by_key(|i| i.priority);
        for item in plan {
            // a malicious ModuleConfig.xml can name '../..' or a symlinked folder
            let outside = || Error::new(format!("FOMOD: the source {:?} is outside the archive", item.source));
            safe_join(&self.base, &item.source).map_err(|_| outside())?;
            let src =
                if item.source.is_empty() { Some(self.base.clone()) } else { resolve_ci(&self.base, &item.source) };
            let Some(src) = src else {
                log::warn!("FOMOD: missing source {:?}", item.source);
                continue;
            };
            if !is_inside(&self.base, &src) {
                return Err(outside());
            }
            let target = safe_join(dest, &item.destination).map_err(|_| {
                Error::new(format!("FOMOD: the destination {:?} is outside the mod folder", item.destination))
            })?;
            copied += if src.is_dir() { tree_size(&src) } else { fs::metadata(&src).ctx(&src)?.len() };
            if copied > self.limit {
                bail!(
                    "FOMOD: the installed files are larger than the limit of {} GiB. \
                     If the installer is correct, increase the limit with --extract-limit.",
                    gib(self.limit)
                );
            }
            if src.is_dir() {
                copy_tree(&src, &target)?;
            } else {
                create_parent(&target)?;
                fs::copy(&src, &target).ctx(&src)?;
            }
        }
        if fs::read_dir(dest).ctx(dest)?.next().is_none() {
            bail!("The FOMOD installer produced no files. Examine the recorded choices.");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::dir;
    use crate::testutil::{names_in, touch};
    use rstest::rstest;
    use tempfile::TempDir;

    fn installer(dir: &Path, xml: &str) -> FomodInstaller {
        let config = touch(&dir.join("fomod/ModuleConfig.xml"), xml.as_bytes());
        FomodInstaller::with_default_limit(&config, &[]).unwrap()
    }

    fn with_doc<R>(xml: &str, f: impl FnOnce(Node) -> R) -> R {
        let doc = Document::parse(xml).unwrap();
        f(doc.root_element())
    }

    #[rstest]
    #[case::and_is_the_default("", "Off", false)]
    #[case::and(r#"operator="And""#, "On", true)]
    #[case::or(r#"operator="Or""#, "Off", true)]
    fn flag_dependencies_with_and_or(
        dir: TempDir,
        #[case] operator: &str,
        #[case] flag_b: &str,
        #[case] expected: bool,
    ) {
        let mut inst = installer(dir.path(), "<config/>");
        inst.flags = [("a", "On"), ("b", flag_b)].map(|(k, v)| (k.to_string(), v.to_string())).into();
        let xml = format!(
            r#"<dependencies {operator}><flagDependency flag="a" value="On"/><flagDependency flag="b" value="On"/></dependencies>"#
        );
        assert_eq!(with_doc(&xml, |n| inst.deps_met(Some(n))), expected);
        assert!(inst.deps_met(None));
    }

    #[rstest]
    #[case::flag_is_set(r#"<flagDependency flag="a" value="On"/>"#, true)]
    #[case::flag_has_other_value(r#"<flagDependency flag="a" value="Off"/>"#, false)]
    #[case::missing_flag_is_empty(r#"<flagDependency flag="x" value=""/>"#, true)]
    #[case::file_is_active(r#"<fileDependency file="data\A.ESP" state="Active"/>"#, true)]
    #[case::file_is_active_by_default(r#"<fileDependency file="Data/A.esp"/>"#, true)]
    #[case::file_is_not_missing(r#"<fileDependency file="Data/A.esp" state="Missing"/>"#, false)]
    #[case::other_file_is_missing(r#"<fileDependency file="Data/B.esp" state="Missing"/>"#, true)]
    #[case::other_file_is_not_active(r#"<fileDependency file="Data/B.esp" state="Active"/>"#, false)]
    #[case::nested_and_fails(
        r#"<dependencies><flagDependency flag="a" value="On"/><flagDependency flag="a" value="Off"/></dependencies>"#,
        false
    )]
    #[case::nested_or_passes(
        r#"<dependencies operator="Or"><flagDependency flag="a" value="Off"/><flagDependency flag="a" value="On"/></dependencies>"#,
        true
    )]
    #[case::game_dependency_is_ignored(r#"<gameDependency version="1.0"/>"#, true)]
    fn dependency_kinds(dir: TempDir, #[case] dependency: &str, #[case] expected: bool) {
        let mut inst = installer(dir.path(), "<config/>");
        inst.flags.insert("a".into(), "On".into());
        inst.planned.push(Install {
            source: "a.esp".into(),
            destination: "Data/A.esp".into(),
            priority: 0,
            is_folder: false,
        });
        let xml = format!("<dependencies>{dependency}</dependencies>");
        assert_eq!(with_doc(&xml, |n| inst.deps_met(Some(n))), expected);
    }

    #[rstest]
    #[case::utf16_le_with_bom(&[0xff, 0xfe, b'<', 0, b'a', 0, b'/', 0, b'>', 0])]
    #[case::utf16_be_with_bom(&[0xfe, 0xff, 0, b'<', 0, b'a', 0, b'/', 0, b'>'])]
    #[case::utf16_le(&[b'<', 0, b'a', 0, b'/', 0, b'>', 0])]
    #[case::utf16_be(&[0, b'<', 0, b'a', 0, b'/', 0, b'>'])]
    #[case::utf8_with_bom(&[0xef, 0xbb, 0xbf, b'<', b'a', b'/', b'>'])]
    #[case::utf8(b"<a/>")]
    fn xml_encodings(#[case] bytes: &[u8]) {
        assert_eq!(decode_xml(bytes), "<a/>");
    }

    #[rstest]
    fn doctype_is_permitted(dir: TempDir) {
        touch(&dir.path().join("a.esp"), b"a");
        let mut inst = installer(
            dir.path(),
            r#"<?xml version="1.0"?><!DOCTYPE config><config><requiredInstallFiles><file source="a.esp"/></requiredInstallFiles></config>"#,
        );
        assert_eq!(inst.plan().unwrap().len(), 1);
    }

    #[rstest]
    fn files_and_folders_are_planned(dir: TempDir) {
        let mut inst = installer(dir.path(), "<config/>");
        let files = r#"<files><file source="a.esp"/><folder source="tex"/><folder source="m" destination="meshes" priority=" 2 "/><other source="x"/></files>"#;
        with_doc(files, |n| inst.queue_files(Some(n)));
        let item = |source: &str, destination: &str, priority, is_folder| Install {
            source: source.into(),
            destination: destination.into(),
            priority,
            is_folder,
        };
        assert_eq!(
            inst.planned,
            [item("a.esp", "a.esp", 0, false), item("tex", "", 0, true), item("m", "meshes", 2, true)]
        );
    }

    /// The names of the plugins that `select` gives for a group with the plugins A, B (with the given types)
    /// and the recorded choices (name, index).
    fn selected(dir: &Path, kind: &str, types: [&str; 2], recorded: &[(Option<&str>, Option<i64>)]) -> Vec<String> {
        let mut inst = installer(dir, "<config/>");
        if !recorded.is_empty() {
            let choices =
                recorded.iter().map(|(name, index)| Choice { name: name.map(Into::into), index: *index }).collect();
            inst.choices = vec![ChoiceStep {
                name: "S".into(),
                groups: vec![crate::collection::ChoiceGroup { name: "G".into(), choices }],
            }];
        }
        let plugins: String = ["A", "B"]
            .iter()
            .zip(types)
            .map(|(name, t)| {
                format!(r#"<plugin name="{name}"><typeDescriptor><type name="{t}"/></typeDescriptor></plugin>"#)
            })
            .collect::<Vec<_>>()
            .concat();
        let xml = format!(r#"<group name="G" type="{kind}"><plugins>{plugins}</plugins></group>"#);
        with_doc(&xml, |n| inst.select("S", n).iter().map(|p| attr(*p, "name", "").to_string()).collect())
    }

    #[rstest]
    #[case::recorded_by_name("SelectAny", &[(Some("B"), Some(0))], "B")]
    #[case::recorded_by_index("SelectAny", &[(Some("Old name"), Some(1))], "B")]
    #[case::recorded_index_after_the_end("SelectAny", &[(None, Some(2))], "")]
    #[case::recorded_negative_index("SelectAny", &[(None, Some(-1))], "")]
    #[case::recorded_two("SelectAny", &[(Some("B"), None), (Some("A"), None)], "BA")]
    fn recorded_choices_are_selected(
        dir: TempDir,
        #[case] kind: &str,
        #[case] recorded: &[(Option<&str>, Option<i64>)],
        #[case] expected: &str,
    ) {
        assert_eq!(selected(dir.path(), kind, ["Optional", "Optional"], recorded).concat(), expected);
    }

    #[rstest]
    #[case::all("SelectAll", ["Optional", "Optional"], "AB")]
    #[case::any_without_defaults("SelectAny", ["Optional", "Optional"], "")]
    #[case::any_with_defaults("SelectAny", ["Required", "Recommended"], "AB")]
    #[case::exactly_one_takes_the_first("SelectExactlyOne", ["Optional", "Optional"], "A")]
    #[case::exactly_one_skips_not_usable("SelectExactlyOne", ["NotUsable", "Optional"], "B")]
    #[case::exactly_one_takes_one_default("SelectExactlyOne", ["Recommended", "Required"], "A")]
    #[case::at_least_one_takes_the_first("SelectAtLeastOne", ["Optional", "Optional"], "A")]
    #[case::at_least_one_keeps_the_defaults("SelectAtLeastOne", ["Required", "Required"], "AB")]
    #[case::at_most_one_without_defaults("SelectAtMostOne", ["Optional", "Optional"], "")]
    #[case::at_most_one_takes_one_default("SelectAtMostOne", ["Optional", "Required"], "B")]
    fn default_choices(dir: TempDir, #[case] kind: &str, #[case] types: [&str; 2], #[case] expected: &str) {
        assert_eq!(selected(dir.path(), kind, types, &[]).concat(), expected);
    }

    const CONDITIONAL_TYPE: &str = r#"<plugin><typeDescriptor><dependencyType><defaultType name="Optional"/><patterns><pattern><dependencies><flagDependency flag="x" value="1"/></dependencies><type name="Recommended"/></pattern></patterns></dependencyType></typeDescriptor></plugin>"#;

    #[rstest]
    #[case::plain(r#"<plugin><typeDescriptor><type name="Required"/></typeDescriptor></plugin>"#, "0", "Required")]
    #[case::missing("<plugin/>", "0", "Optional")]
    #[case::condition_not_met(CONDITIONAL_TYPE, "0", "Optional")]
    #[case::condition_met(CONDITIONAL_TYPE, "1", "Recommended")]
    fn plugin_types(dir: TempDir, #[case] xml: &str, #[case] flag_x: &str, #[case] expected: &str) {
        let mut inst = installer(dir.path(), "<config/>");
        inst.flags.insert("x".into(), flag_x.into());
        assert_eq!(with_doc(xml, |n| inst.plugin_type(n)), expected);
    }

    #[rstest]
    fn plan_lists_required_files(dir: TempDir) {
        touch(&dir.path().join("core/Core.esp"), b"x");
        let mut inst = installer(
            dir.path(),
            r#"<config><requiredInstallFiles><folder source="core" destination=""/></requiredInstallFiles></config>"#,
        );
        assert_eq!(inst.plan().unwrap().iter().map(|i| i.source.as_str()).collect::<Vec<_>>(), ["core"]);
    }

    #[rstest]
    fn empty_installer_is_an_error(dir: TempDir) {
        assert!(installer(dir.path(), "<config/>").install(&dir.path().join("out")).is_err());
    }

    #[rstest]
    fn choices_flags_and_defaults(dir: TempDir) {
        let root = dir.path().join("arc");
        for f in ["core/Core.esp", "opt_a/A.esp", "opt_b/B.esp", "flag/F.esp"] {
            touch(&root.join(f), b"x");
        }
        let xml = r#"<?xml version="1.0"?>
<config xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
 <requiredInstallFiles><folder source="core" destination=""/></requiredInstallFiles>
 <installSteps><installStep name="Main"><optionalFileGroups>
  <group name="Pick" type="SelectExactlyOne"><plugins>
   <plugin name="A"><files><folder source="opt_a" destination=""/></files>
     <typeDescriptor><type name="Recommended"/></typeDescriptor></plugin>
   <plugin name="B"><files><folder source="opt_b" destination=""/></files>
     <conditionFlags><flag name="b">On</flag></conditionFlags>
     <typeDescriptor><type name="Optional"/></typeDescriptor></plugin>
  </plugins></group></optionalFileGroups></installStep></installSteps>
 <conditionalFileInstalls><patterns><pattern>
  <dependencies><flagDependency flag="b" value="On"/></dependencies>
  <files><file source="FLAG\F.esp" destination="F.esp"/></files></pattern></patterns></conditionalFileInstalls>
</config>"#;
        let config = touch(&root.join("fomod/ModuleConfig.xml"), xml.as_bytes());
        let choices: Vec<ChoiceStep> = serde_json::from_value(serde_json::json!(
            [{"name": "Main", "groups": [{"name": "Pick", "choices": [{"name": "B", "idx": 1}]}]}]
        ))
        .unwrap();
        FomodInstaller::with_default_limit(&config, &choices).unwrap().install(&dir.path().join("out")).unwrap();
        assert_eq!(names_in(&dir.path().join("out")), ["B.esp", "Core.esp", "F.esp"]);
        FomodInstaller::with_default_limit(&config, &[]).unwrap().install(&dir.path().join("defaults")).unwrap();
        assert_eq!(names_in(&dir.path().join("defaults")), ["A.esp", "Core.esp"]);
    }

    #[rstest]
    fn utf16_files_are_read(dir: TempDir) {
        touch(&dir.path().join("a.esp"), b"a");
        let xml = r#"<?xml version="1.0" encoding="UTF-16"?><config><requiredInstallFiles><file source="a.esp"/></requiredInstallFiles></config>"#;
        let mut bytes = vec![0xff, 0xfe];
        bytes.extend(xml.encode_utf16().flat_map(u16::to_le_bytes));
        let config = touch(&dir.path().join("fomod/ModuleConfig.xml"), &bytes);
        FomodInstaller::with_default_limit(&config, &[]).unwrap().install(&dir.path().join("out")).unwrap();
        assert_eq!(names_in(&dir.path().join("out")), ["a.esp"]);
    }

    fn containment_tree(dir: &Path, files_xml: &str) -> PathBuf {
        let tree = dir.join("tree");
        let _ = fs::remove_dir_all(&tree);
        touch(&tree.join("a.esp"), b"a");
        touch(&dir.join("secret"), b"secret");
        let xml = format!("<config><requiredInstallFiles>{files_xml}</requiredInstallFiles></config>");
        touch(&tree.join("fomod/ModuleConfig.xml"), xml.as_bytes())
    }

    #[rstest]
    fn destination_outside_the_mod_folder_is_rejected(dir: TempDir) {
        let config = containment_tree(dir.path(), r#"<file source="a.esp" destination="../../escaped.esp"/>"#);
        let dest = dir.path().join("ModData/coll/mod");
        assert!(FomodInstaller::with_default_limit(&config, &[]).unwrap().install(&dest).is_err());
        assert!(!dir.path().join("ModData/escaped.esp").exists());
    }

    /// The correct file `a.esp` makes sure that the result does not come from an install without files.
    #[rstest]
    #[case::file(r#"<file source="../secret" destination="stolen"/>"#)]
    #[case::folder(r#"<folder source=".." destination="stolen"/>"#)]
    #[case::windows_path(r#"<file source="fomod\..\..\secret" destination="stolen"/>"#)]
    #[case::absolute_path(r#"<file source="/etc/passwd" destination="stolen"/>"#)]
    fn source_outside_the_archive_is_not_copied(dir: TempDir, #[case] xml: &str) {
        let config = containment_tree(dir.path(), &format!(r#"<file source="a.esp"/>{xml}"#));
        let dest = dir.path().join("mod");
        let (result, logs) =
            crate::util::capture_logs(|| FomodInstaller::with_default_limit(&config, &[]).unwrap().install(&dest));
        assert_eq!(names_in(&dest), ["a.esp"]);
        assert!(result.is_err() || logs.iter().any(|(level, _)| *level == log::Level::Warn), "{logs:?}");
    }

    /// `archives::sanitise` removes the symlinks before the install. This is the second control.
    #[rstest]
    fn source_through_a_symlink_is_rejected(dir: TempDir) {
        let config = containment_tree(dir.path(), r#"<file source="link" destination="stolen"/>"#);
        std::os::unix::fs::symlink(dir.path().join("secret"), dir.path().join("tree/link")).unwrap();
        let dest = dir.path().join("mod");
        let err = FomodInstaller::with_default_limit(&config, &[]).unwrap().install(&dest).unwrap_err();
        assert!(err.to_string().contains("is outside the archive"), "{err}");
        assert_eq!(names_in(&dest), [] as [&str; 0]);
    }

    /// The correct file `a.esp` makes sure that the error does not come from an install without files.
    #[rstest]
    #[case::file(r#"<file source="../secret" destination="stolen"/>"#)]
    #[case::folder(r#"<folder source=".." destination="stolen"/>"#)]
    #[case::windows_path(r#"<file source="fomod\..\..\secret" destination="stolen"/>"#)]
    #[case::missing(r#"<file source="../missing" destination="stolen"/>"#)]
    fn a_source_that_leaves_the_archive_stops_the_install(dir: TempDir, #[case] xml: &str) {
        let config = containment_tree(dir.path(), &format!(r#"<file source="a.esp"/>{xml}"#));
        let dest = dir.path().join("mod");
        let err = FomodInstaller::with_default_limit(&config, &[]).unwrap().install(&dest).unwrap_err();
        assert!(err.to_string().contains("is outside the archive"), "{err}");
        assert_eq!(names_in(&dest), ["a.esp"]);
    }

    /// `config` is level 1.
    #[rstest]
    #[case::deepest(MAX_DEPTH - 1, true)]
    #[case::too_deep(MAX_DEPTH, false)]
    #[case::very_deep(100_000, false)]
    fn the_depth_of_the_xml_has_a_limit(dir: TempDir, #[case] levels: usize, #[case] ok: bool) {
        let xml = format!("<config>{}{}</config>", "<dependencies>".repeat(levels), "</dependencies>".repeat(levels));
        let config = touch(&dir.path().join("fomod/ModuleConfig.xml"), xml.as_bytes());
        match FomodInstaller::with_default_limit(&config, &[]) {
            Ok(_) => assert!(ok),
            Err(err) => assert!(!ok && err.to_string().contains("more than 100 levels"), "{err}"),
        }
    }

    #[rstest]
    fn inside_paths_still_work(dir: TempDir) {
        let config = containment_tree(dir.path(), r#"<file source="a.esp" destination="sub/../b.esp"/>"#);
        let dest = dir.path().join("mod");
        FomodInstaller::with_default_limit(&config, &[]).unwrap().install(&dest).unwrap();
        assert_eq!(fs::read_to_string(dest.join("b.esp")).unwrap(), "a");
    }

    #[rstest]
    fn copies_count_against_the_limit(dir: TempDir) {
        let limit = 1 << 20;
        let tree = dir.path().join("tree");
        touch(&tree.join("big.bsa"), &vec![0u8; (limit / 3) as usize]);
        let copies =
            (0..5).map(|i| format!(r#"<file source="big.bsa" destination="c{i}.bsa"/>"#)).collect::<Vec<_>>().concat();
        let xml = format!("<config><requiredInstallFiles>{copies}</requiredInstallFiles></config>");
        let config = touch(&tree.join("fomod/ModuleConfig.xml"), xml.as_bytes());
        assert!(FomodInstaller::new(&config, &[], limit).unwrap().install(&dir.path().join("mod")).is_err());
        assert!(tree_size(&dir.path().join("mod")) <= limit);
    }

    #[rstest]
    fn files_up_to_the_limit_are_installed(dir: TempDir) {
        let tree = dir.path().join("tree");
        touch(&tree.join("a.bsa"), &[0u8; 300]);
        let xml = r#"<config><requiredInstallFiles><file source="a.bsa" destination="1.bsa"/><file source="a.bsa" destination="2.bsa"/></requiredInstallFiles></config>"#;
        let config = touch(&tree.join("fomod/ModuleConfig.xml"), xml.as_bytes());
        FomodInstaller::new(&config, &[], 600).unwrap().install(&dir.path().join("mod")).unwrap();
        assert!(FomodInstaller::new(&config, &[], 599).unwrap().install(&dir.path().join("mod2")).is_err());
    }

    #[rstest]
    #[case::not_xml("<config>", "ModuleConfig.xml: ")]
    #[case::entity_loop(r#"<!DOCTYPE c [<!ENTITY a "&b;"><!ENTITY b "&a;">]><c>&a;</c>"#, "entity reference loop")]
    fn an_incorrect_xml_file_is_an_error(dir: TempDir, #[case] xml: &str, #[case] message: &str) {
        let config = touch(&dir.path().join("fomod/ModuleConfig.xml"), xml.as_bytes());
        let err = FomodInstaller::with_default_limit(&config, &[]).err().expect("an error").to_string();
        assert!(err.contains("ModuleConfig.xml: ") && err.contains(message), "{err}");
    }

    #[rstest]
    fn choices_without_a_group_give_a_warning(dir: TempDir) {
        let config = containment_tree(dir.path(), r#"<file source="a.esp"/>"#);
        let choices: Vec<ChoiceStep> =
            serde_json::from_value(serde_json::json!([{"name": "Main", "groups": [{"name": "Pick"}]}])).unwrap();
        let mut inst = FomodInstaller::with_default_limit(&config, &choices).unwrap();
        let (plan, logs) = crate::util::capture_logs(|| inst.plan());
        assert_eq!(plan.unwrap().len(), 1);
        assert!(logs.iter().any(|(l, m)| *l == log::Level::Warn && m.contains(r#"no step "Main" with group "Pick""#)));
    }
}
