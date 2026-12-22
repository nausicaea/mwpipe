//! The collection manifest (collection.json, as Vortex writes it) and the mod order.
//!
//! These collection.json fields are important:
//!   mods[]       name, version, optional, source{type, modId, fileId, md5, logicalFilename,
//!                fileExpression, url, instructions}, choices (FOMOD), hashes (replicate mode), phase
//!   modRules[]   {source, type: before|after|..., reference}: sets which files have priority
//!   loadOrder[]  Morrowind plugin order that Vortex exports: [{id, name, enabled}]
//!
//! The Nexus v3 OpenAPI specification describes the upload manifest with snake_case source keys
//! (mod_id, file_id, logical_filename, ...). Vortex writes camelCase keys. The code accepts both.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::json::{Id, flag, items, lenient, paths, text, text_map, texts};
use crate::util::{Error, Result, load_json, safe_name};

/// The `type` of a mod source.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    /// A mod file on Nexus Mods.
    Nexus,
    /// A file in the `bundled/` folder of the collection.
    Bundle,
    /// A file at a URL.
    Direct,
    /// Any other type (for example "browse" or "manual"): the user downloads the file.
    #[default]
    #[serde(other)]
    Other,
}

/// The `source` of a mod. Vortex writes camelCase keys, the v3 specification snake_case keys.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    #[serde(rename = "type", default, deserialize_with = "lenient")]
    pub kind: SourceKind,
    #[serde(alias = "mod_id", default, deserialize_with = "lenient")]
    pub mod_id: Option<Id>,
    #[serde(alias = "file_id", default, deserialize_with = "lenient")]
    pub file_id: Option<Id>,
    #[serde(default, deserialize_with = "lenient")]
    pub md5: Option<String>,
    #[serde(alias = "logical_filename", default, deserialize_with = "lenient")]
    pub logical_filename: String,
    #[serde(alias = "file_expression", default, deserialize_with = "lenient")]
    pub file_expression: String,
    #[serde(default, deserialize_with = "text")]
    pub url: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub instructions: String,
}

impl Source {
    pub fn is_nexus(&self) -> bool {
        self.kind == SourceKind::Nexus
    }
}

/// The recorded FOMOD choices of a mod.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct Choices {
    #[serde(rename = "type", default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, deserialize_with = "items")]
    pub options: Vec<ChoiceStep>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct ChoiceStep {
    #[serde(default, deserialize_with = "lenient")]
    pub name: String,
    #[serde(default, deserialize_with = "items")]
    pub groups: Vec<ChoiceGroup>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct ChoiceGroup {
    #[serde(default, deserialize_with = "lenient")]
    pub name: String,
    #[serde(default, deserialize_with = "items")]
    pub choices: Vec<Choice>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct Choice {
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    #[serde(rename = "idx")]
    pub index: Option<i64>,
}

/// One file of a Vortex "replicate" install.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct HashEntry {
    #[serde(default, deserialize_with = "lenient")]
    pub path: Option<String>,
}

/// The overrides of one mod, from overrides.json or from the `mwpipe` key of collection.json.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct ModOverrides {
    /// The archive folders to install.
    #[serde(default, deserialize_with = "lenient_texts", skip_serializing_if = "Option::is_none")]
    pub data: Option<Vec<String>>,
    #[serde(default, deserialize_with = "flag", skip_serializing_if = "std::ops::Not::not")]
    pub skip: bool,
    #[serde(default, deserialize_with = "flag", skip_serializing_if = "std::ops::Not::not")]
    pub include: bool,
}

/// A list of texts, or None if the value is not a list.
fn lenient_texts<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<Vec<String>>, D::Error> {
    let value = Value::deserialize(d)?;
    if !value.is_array() {
        return Ok(None);
    }
    texts(value).map(Some).map_err(serde::de::Error::custom)
}

impl ModOverrides {
    fn is_empty(&self) -> bool {
        *self == ModOverrides::default()
    }
}

/// The overrides of the user (config/overrides.json).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Overrides {
    /// Plugins to disable.
    #[serde(default, deserialize_with = "texts", skip_serializing_if = "Vec::is_empty")]
    pub disable: Vec<String>,
    #[serde(default, deserialize_with = "texts", skip_serializing_if = "Vec::is_empty")]
    pub groundcover: Vec<String>,
    #[serde(default, deserialize_with = "paths", skip_serializing_if = "Vec::is_empty")]
    pub extra_data: Vec<PathBuf>,
    #[serde(default, deserialize_with = "texts", skip_serializing_if = "Vec::is_empty")]
    pub extra_content: Vec<String>,
    #[serde(default, deserialize_with = "texts", skip_serializing_if = "Vec::is_empty")]
    pub plox_rules: Vec<String>,
    /// fallback= values for openmw.cfg, in the order of the file.
    #[serde(default, deserialize_with = "text_map", skip_serializing)]
    pub fallback: Vec<(String, String)>,
    /// The overrides of each mod, by mod key or by mod name.
    #[serde(default, deserialize_with = "mod_overrides", skip_serializing_if = "BTreeMap::is_empty")]
    pub mods: BTreeMap<String, ModOverrides>,
}

/// The per-mod overrides. An entry that is not an object is ignored.
fn mod_overrides<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<BTreeMap<String, ModOverrides>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Object(map) => map
            .into_iter()
            .filter(|(_, v)| v.is_object())
            .filter_map(|(k, v)| ModOverrides::deserialize(v).ok().map(|o| (k, o)))
            .collect(),
        _ => BTreeMap::new(),
    })
}

/// A Vortex IModReference: the mod that a rule points to.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModReference {
    #[serde(default, deserialize_with = "lenient")]
    pub repo: Option<Repo>,
    #[serde(rename = "fileMD5", default, deserialize_with = "text")]
    pub file_md5: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub logical_file_name: String,
    #[serde(default, deserialize_with = "lenient")]
    pub file_expression: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Repo {
    #[serde(default, deserialize_with = "lenient")]
    pub file_id: Option<Id>,
}

/// The `type` of a mod rule. Only the load order rules have an effect.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleKind {
    Before,
    After,
    /// Any other type (for example "requires" or "conflicts").
    #[default]
    #[serde(other)]
    Other,
}

/// A rule of the collection: `source` loads before or after `reference`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ModRule {
    #[serde(rename = "type", default, deserialize_with = "lenient")]
    pub kind: RuleKind,
    #[serde(default, deserialize_with = "lenient")]
    pub source: ModReference,
    #[serde(default, deserialize_with = "lenient")]
    pub reference: ModReference,
}

/// A plugin of the load order that Vortex exports.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct LoadOrderEntry {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub name: String,
    #[serde(default = "yes", deserialize_with = "flag")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

impl LoadOrderEntry {
    pub fn new(name: &str, enabled: bool) -> Self {
        LoadOrderEntry { id: name.to_string(), name: name.to_string(), enabled }
    }

    /// The plugin name, or the ID if the name is empty.
    fn plugin(&self) -> Option<&str> {
        [&self.name, &self.id].into_iter().find(|n| !n.is_empty()).map(String::as_str)
    }
}

/// A mod as collection.json has it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModEntry {
    #[serde(default, deserialize_with = "lenient")]
    name: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    source: Source,
    #[serde(default, deserialize_with = "flag")]
    optional: bool,
    #[serde(default, deserialize_with = "lenient")]
    phase: f64,
    // kept as JSON: the spec hash of the install manifest covers their exact text
    #[serde(default)]
    choices: Value,
    #[serde(default)]
    hashes: Value,
    #[serde(default)]
    patches: Value,
    #[serde(default, deserialize_with = "lenient")]
    domain_name: String,
    /// Written by build-collection from "+ folder" lines.
    #[serde(default, deserialize_with = "lenient")]
    mwpipe: ModOverrides,
}

/// collection.json.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CollectionFile {
    #[serde(default, deserialize_with = "items")]
    mods: Vec<ModEntry>,
    #[serde(default, deserialize_with = "items")]
    mod_rules: Vec<ModRule>,
    #[serde(default, deserialize_with = "items")]
    load_order: Vec<LoadOrderEntry>,
}

/// The number of mods in a collection.json file.
pub fn mod_count(path: &Path) -> Result<usize> {
    Ok(load_json::<CollectionFile>(path)?.map_or(0, |c| c.mods.len()))
}

/// One mod of a collection.json file.
#[derive(Debug, Clone, Default)]
pub struct Mod {
    pub index: usize, // position in collection.json, used as a stable tie-breaker
    pub name: String,
    pub source: Source,
    pub optional: bool,
    pub phase: i64,
    pub choices: Option<Choices>,
    pub hashes: Vec<HashEntry>,
    pub has_patches: bool,
    pub overrides: ModOverrides,
    pub domain: String,
    /// The exact JSON of `choices` and `hashes` (null if missing), for the spec hash.
    pub recorded: (Value, Value),
}

impl Mod {
    #[cfg(test)]
    pub fn new(index: usize, name: &str) -> Self {
        Mod { index, name: name.to_string(), domain: "morrowind".to_string(), ..Default::default() }
    }

    fn from_entry(index: usize, entry: ModEntry) -> Self {
        fn typed<T: serde::de::DeserializeOwned>(value: &Value) -> Option<T> {
            T::deserialize(value).ok()
        }
        let choices = typed(&entry.choices);
        Mod {
            index,
            name: entry.name.unwrap_or_else(|| format!("mod{index}")),
            source: entry.source,
            optional: entry.optional,
            #[allow(clippy::cast_possible_truncation)] // collection.json has whole numbers; Vortex writes them as floats
            phase: entry.phase as i64,
            choices,
            hashes: typed(&entry.hashes).unwrap_or_default(),
            has_patches: !entry.patches.is_null(),
            overrides: entry.mwpipe,
            domain: if entry.domain_name.is_empty() {
                "morrowind".to_string()
            } else {
                entry.domain_name.to_lowercase()
            },
            recorded: (entry.choices, entry.hashes),
        }
    }

    /// The mod as a build-collection mod list shows it.
    pub fn list_url(&self) -> String {
        let s = &self.source;
        if s.is_nexus()
            && let Some(mod_id) = &s.mod_id
        {
            let url = format!("https://www.nexusmods.com/{}/mods/{mod_id}", self.domain);
            return match s.file_id.as_ref().filter(|f| f.is_set()) {
                Some(file_id) => format!("{url}?tab=files&file_id={file_id}"),
                None => url,
            };
        }
        s.url.clone().unwrap_or_else(|| self.name.clone())
    }

    /// The key of the mod in the install manifest and in overrides.json: `<modId>-<fileId>` (or `<modId>` if
    /// there is no file ID) for a Nexus mod, else the file name or the name of the mod.
    pub fn key(&self) -> String {
        let s = &self.source;
        if s.is_nexus()
            && let Some(mod_id) = &s.mod_id
        {
            return s.file_id.as_ref().map_or_else(|| mod_id.to_string(), |file_id| format!("{mod_id}-{file_id}"));
        }
        safe_name(if s.logical_filename.is_empty() { &self.name } else { &s.logical_filename }, 60)
    }

    pub fn dir_name(&self) -> String {
        format!("{:03} {}", self.index, safe_name(&self.name, 80))
    }

    /// The `data` override: the archive folders to install.
    pub fn data_override(&self) -> &[String] {
        self.overrides.data.as_deref().unwrap_or_default()
    }

    /// Return true if a Vortex IModReference points to this mod.
    pub fn matches(&self, reference: &ModReference) -> bool {
        let s = &self.source;
        if let Some(file_id) = reference.repo.as_ref().and_then(|r| r.file_id.as_ref()).filter(|f| f.is_set())
            && Some(file_id) == s.file_id.as_ref()
        {
            return true;
        }
        if reference.file_md5.is_some() && reference.file_md5 == s.md5 {
            return true;
        }
        [(&reference.logical_file_name, &s.logical_filename), (&reference.file_expression, &s.file_expression)]
            .into_iter()
            .any(|(theirs, own)| !theirs.is_empty() && !own.is_empty() && theirs.to_lowercase() == own.to_lowercase())
    }
}

/// A collection manifest: its mods, with the load order and the disabled plugins.
#[derive(Debug, Clone, Default)]
pub struct Collection {
    pub mods: Vec<Mod>,
    pub rules: Vec<ModRule>,
    pub load_order: Vec<LoadOrderEntry>,
}

impl Collection {
    pub fn load(path: &Path, overrides: &Overrides, include_optional: bool) -> Result<Collection> {
        let Some(raw) = load_json::<CollectionFile>(path)? else {
            return Err(Error::new(format!("{} does not exist", path.display())));
        };
        let mut mods = Vec::new();
        for (i, entry) in raw.mods.into_iter().enumerate() {
            let mut module = Mod::from_entry(i, entry);
            // "mwpipe": {"data": [...]} is written by build-collection from "+ folder" lines; overrides.json wins.
            let configured = overrides
                .mods
                .get(&module.key())
                .filter(|o| !o.is_empty())
                .or_else(|| overrides.mods.get(&module.name))
                .cloned()
                .unwrap_or_default();
            let o = &mut module.overrides;
            if configured.data.is_some() {
                o.data = configured.data;
            }
            o.skip |= configured.skip;
            o.include |= configured.include;
            if o.skip || (module.optional && !include_optional && !o.include) {
                log::info!("skipping {} mod: {}", if module.optional { "optional" } else { "excluded" }, module.name);
                continue;
            }
            mods.push(module);
        }
        Ok(Collection { mods, rules: raw.mod_rules, load_order: raw.load_order })
    }

    /// Order the mods so that later entries override earlier entries (OpenMW data= semantics).
    ///
    /// Start from (phase, collection index). Apply the before/after rules with a stable
    /// topological sort. Report each cycle and break it with the base order.
    pub fn data_order(&self) -> Vec<Mod> {
        let mut after: BTreeMap<usize, BTreeSet<usize>> =
            self.mods.iter().map(|m| (m.index, BTreeSet::new())).collect();
        let by_ref = |reference: &ModReference| -> Vec<usize> {
            self.mods.iter().filter(|m| m.matches(reference)).map(|m| m.index).collect()
        };
        for rule in &self.rules {
            let after_rule = match rule.kind {
                RuleKind::After => true,
                RuleKind::Before => false,
                RuleKind::Other => continue,
            };
            for src in by_ref(&rule.source) {
                for dst in by_ref(&rule.reference) {
                    if src == dst {
                        continue;
                    }
                    if after_rule {
                        after.entry(src).or_default().insert(dst);
                    } else {
                        after.entry(dst).or_default().insert(src);
                    }
                }
            }
        }
        let rank = |i: usize| {
            let m = self.mods.iter().find(|m| m.index == i).expect("known index");
            (m.phase, m.index)
        };
        let mut pending: BTreeMap<usize, usize> = after.iter().map(|(i, deps)| (*i, deps.len())).collect();
        let mut dependants: BTreeMap<usize, Vec<usize>> = after.keys().map(|i| (*i, Vec::new())).collect();
        for (i, deps) in &after {
            for d in deps {
                dependants.entry(*d).or_default().push(*i);
            }
        }
        let mut ready: BinaryHeap<Reverse<(i64, usize, usize)>> = pending
            .iter()
            .filter(|(_, n)| **n == 0)
            .map(|(i, _)| {
                let (phase, index) = rank(*i);
                Reverse((phase, index, *i))
            })
            .collect();
        let mut ordered = Vec::new();
        while let Some(Reverse((_, _, i))) = ready.pop() {
            ordered.push(i);
            for j in dependants.get(&i).cloned().unwrap_or_default() {
                let n = pending.get_mut(&j).expect("known index");
                *n -= 1;
                if *n == 0 {
                    let (phase, index) = rank(j);
                    ready.push(Reverse((phase, index, j)));
                }
            }
        }
        if ordered.len() < self.mods.len() {
            let done: HashSet<usize> = ordered.iter().copied().collect();
            let mut stuck: Vec<usize> = self.mods.iter().map(|m| m.index).filter(|i| !done.contains(i)).collect();
            stuck.sort_by_key(|i| rank(*i));
            let names: Vec<&str> =
                stuck.iter().map(|i| self.mods.iter().find(|m| m.index == *i).unwrap().name.as_str()).collect();
            log::warn!("cyclic mod rules in these mods: {}", names.join(", "));
            ordered.extend(stuck);
        }
        ordered.iter().map(|i| self.mods.iter().find(|m| m.index == *i).unwrap().clone()).collect()
    }

    /// Lower-case names of the plugins that the author disabled (for example, either/or plugins of one mod).
    pub fn disabled_plugins(&self) -> HashSet<String> {
        self.load_order.iter().filter(|e| !e.enabled).map(|e| e.plugin().unwrap_or("").to_lowercase()).collect()
    }

    /// Enabled plugins in the order of the author, or None if the collection has no load order.
    pub fn plugin_order(&self) -> Option<Vec<String>> {
        if self.load_order.is_empty() {
            return None;
        }
        Some(self.load_order.iter().filter(|e| e.enabled).filter_map(|e| e.plugin().map(String::from)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::dir;
    use rstest::rstest;
    use tempfile::TempDir;

    use serde_json::json;

    #[rstest]
    #[case::nexus(json!("nexus"), SourceKind::Nexus)]
    #[case::bundle(json!("bundle"), SourceKind::Bundle)]
    #[case::direct(json!("direct"), SourceKind::Direct)]
    #[case::unknown(json!("browse"), SourceKind::Other)]
    #[case::not_a_string(json!(5), SourceKind::Other)]
    fn source_kinds(#[case] value: Value, #[case] expected: SourceKind) {
        assert_eq!(serde_json::from_value::<Source>(json!({"type": value})).unwrap().kind, expected);
    }

    #[rstest]
    #[case::before("before", RuleKind::Before)]
    #[case::after("after", RuleKind::After)]
    #[case::unknown("requires", RuleKind::Other)]
    fn rule_kinds(#[case] value: &str, #[case] expected: RuleKind) {
        assert_eq!(serde_json::from_value::<ModRule>(json!({"type": value})).unwrap().kind, expected);
    }

    #[rstest]
    fn rules_order_the_mods(dir: TempDir) {
        let path = dir.path().join("collection.json");
        let data = json!({"mods": [
            {"name": "A", "source": {"type": "nexus", "modId": 1, "fileId": 10}},
            {"name": "B", "source": {"type": "nexus", "modId": 2, "fileId": 20}},
            {"name": "C", "source": {"type": "nexus", "modId": 3, "fileId": 30}},
        ], "modRules": [
            {"type": "before", "source": {"repo": {"fileId": "30"}}, "reference": {"repo": {"fileId": "10"}}},
        ]});
        std::fs::write(&path, data.to_string()).unwrap();
        let order: Vec<String> = Collection::load(&path, &Overrides::default(), false)
            .unwrap()
            .data_order()
            .into_iter()
            .map(|m| m.name)
            .collect();
        let pos = |n: &str| order.iter().position(|o| o == n).unwrap();
        assert!(pos("C") < pos("A")); // C must load before A
        assert_eq!(order.len(), 3);
    }

    /// The data order of the mods A, B, C, D (in this order, with the given phases) with the given rules.
    /// A rule is (source, "before" or "after", reference). Each mod has the file ID 10, 20, 30, 40.
    fn order_with(phases: [f64; 4], rules: &[(&str, &str, &str)]) -> (Vec<String>, Vec<(log::Level, String)>) {
        let file_id = |name: &str| (u64::from(name.as_bytes()[0] - b'A') + 1) * 10;
        let mods: Vec<Value> = ["A", "B", "C", "D"]
            .iter()
            .zip(phases)
            .map(|(n, phase)| json!({"name": n, "phase": phase, "source": {"type": "nexus", "modId": 1, "fileId": file_id(n)}}))
            .collect();
        let rules: Vec<Value> = rules
            .iter()
            .map(|(src, kind, dst)| {
                json!({"type": kind, "source": {"repo": {"fileId": file_id(src).to_string()}},
                       "reference": {"repo": {"fileId": file_id(dst).to_string()}}})
            })
            .collect();
        let raw: CollectionFile = serde_json::from_value(json!({"mods": mods, "modRules": rules})).unwrap();
        let collection = Collection {
            mods: raw.mods.into_iter().enumerate().map(|(i, e)| Mod::from_entry(i, e)).collect(),
            rules: raw.mod_rules,
            load_order: Vec::new(),
        };
        let (order, logs) = crate::util::capture_logs(|| collection.data_order());
        (order.into_iter().map(|m| m.name).collect(), logs)
    }

    #[rstest]
    #[case::no_rules([0.0; 4], &[], "ABCD", "")]
    #[case::phase_first([1.0, 0.0, 0.0, 0.0], &[], "BCDA", "")]
    #[case::before_moves_one_mod([0.0; 4], &[("B", "before", "A")], "BACD", "")]
    #[case::after_moves_one_mod([0.0; 4], &[("A", "after", "C")], "BCAD", "")]
    #[case::chain([0.0; 4], &[("D", "before", "C"), ("C", "before", "A")], "BDCA", "")]
    #[case::same_mod_is_ignored([0.0; 4], &[("B", "before", "B")], "ABCD", "")]
    #[case::other_rules_are_ignored([0.0; 4], &[("D", "requires", "A")], "ABCD", "")]
    #[case::rule_waits_for_the_phase([0.0, 1.0, 0.0, 0.0], &[("B", "before", "A")], "CDBA", "")]
    #[case::cycle([0.0; 4], &[("C", "before", "B"), ("B", "before", "C")], "ADBC", "B, C")]
    fn data_order_applies_the_rules(
        #[case] phases: [f64; 4],
        #[case] rules: &[(&str, &str, &str)],
        #[case] expected: &str,
        #[case] cycle: &str,
    ) {
        let (order, logs) = order_with(phases, rules);
        assert_eq!(order.concat(), expected);
        let warnings: Vec<&str> =
            logs.iter().filter(|(l, _)| *l == log::Level::Warn).map(|(_, m)| m.as_str()).collect();
        if cycle.is_empty() {
            assert_eq!(warnings, [] as [&str; 0]);
        } else {
            assert_eq!(warnings, [format!("W cyclic mod rules in these mods: {cycle}")]);
        }
    }

    #[rstest]
    #[case::file_id(json!({"repo": {"fileId": "7"}}), true)]
    #[case::other_file_id(json!({"repo": {"fileId": "8"}}), false)]
    #[case::unset_file_id(json!({"repo": {"fileId": "0"}, "fileMD5": "abc"}), true)]
    #[case::md5(json!({"fileMD5": "abc"}), true)]
    #[case::other_md5(json!({"fileMD5": "abd"}), false)]
    #[case::logical_name_ignores_case(json!({"logicalFileName": "THE MOD.7z"}), true)]
    #[case::other_logical_name(json!({"logicalFileName": "Other.7z"}), false)]
    #[case::file_expression_ignores_case(json!({"fileExpression": "the mod-*"}), true)]
    #[case::other_file_expression(json!({"fileExpression": "other-*"}), false)]
    #[case::names_do_not_cross(json!({"logicalFileName": "The Mod-*"}), false)]
    #[case::empty_reference(json!({}), false)]
    fn mod_matches_a_reference(#[case] reference: Value, #[case] expected: bool) {
        let mut m = Mod::new(0, "Mod");
        m.source = serde_json::from_value(json!({"type": "nexus", "modId": 5, "fileId": 7, "md5": "abc",
            "logicalFilename": "The Mod.7z", "fileExpression": "The Mod-*"}))
        .unwrap();
        assert_eq!(m.matches(&serde_json::from_value(reference).unwrap()), expected);
    }

    #[rstest]
    #[case::md5(json!({"fileMD5": ""}))]
    #[case::logical_name(json!({"logicalFileName": ""}))]
    #[case::file_expression(json!({"fileExpression": ""}))]
    fn empty_values_do_not_match(#[case] reference: Value) {
        let mut m = Mod::new(0, "Mod");
        m.source = serde_json::from_value(json!({"type": "nexus", "md5": ""})).unwrap();
        assert!(!m.matches(&serde_json::from_value(reference).unwrap()));
    }

    #[test]
    fn snake_case_source() {
        let source: Source = serde_json::from_value(
            json!({"type": "nexus", "mod_id": 1, "file_id": "2", "md5": "x", "logical_filename": "a"}),
        )
        .unwrap();
        assert_eq!((source.mod_id, source.file_id), (Some(Id::from(1)), Some(Id::from(2))));
        assert_eq!((source.md5.as_deref(), source.logical_filename.as_str()), (Some("x"), "a"));
    }

    #[rstest]
    #[case::mod_and_file(json!({"type": "nexus", "modId": 5, "fileId": "7"}), "5-7", "morrowind/mods/5?tab=files&file_id=7")]
    #[case::no_file_id(json!({"type": "nexus", "modId": 5}), "5", "morrowind/mods/5")]
    #[case::no_mod_id(json!({"type": "nexus", "logicalFilename": "Lua Mod"}), "Lua Mod", "Some: Mod")]
    fn key_and_url_of_a_nexus_mod(#[case] source: Value, #[case] key: &str, #[case] url: &str) {
        let mut m = Mod::new(3, "Some: Mod");
        m.source = serde_json::from_value(source).unwrap();
        assert_eq!(m.key(), key);
        assert!(m.list_url().ends_with(url), "{}", m.list_url());
    }

    #[test]
    fn keys_and_urls() {
        let mut m = Mod::new(3, "Some: Mod");
        m.source = serde_json::from_value(json!({"type": "nexus", "modId": 5, "fileId": "7"})).unwrap();
        assert_eq!(m.key(), "5-7");
        assert_eq!(m.dir_name(), "003 Some_ Mod");
        assert_eq!(m.list_url(), "https://www.nexusmods.com/morrowind/mods/5?tab=files&file_id=7");
    }

    #[rstest]
    fn overrides_and_load_order(dir: TempDir) {
        let path = dir.path().join("collection.json");
        let data = json!({"mods": [
            {"name": "A", "source": {"type": "nexus", "modId": 1, "fileId": 10}, "mwpipe": {"data": ["x"]}},
            {"name": "B", "optional": 1},
            {"name": "C", "phase": 2.0},
        ], "loadOrder": [{"id": "a.esp", "name": "A.esp"}, {"id": "b.esp", "enabled": false}, "junk"]});
        std::fs::write(&path, data.to_string()).unwrap();
        let overrides: Overrides =
            serde_json::from_value(json!({"mods": {"1-10": {"data": ["y"]}, "C": {"skip": "yes"}, "B": 3}})).unwrap();
        let c = Collection::load(&path, &overrides, false).unwrap();
        assert_eq!(c.mods.len(), 1); // B is optional, C is skipped
        assert_eq!(c.mods[0].data_override(), ["y"]);
        assert_eq!(c.plugin_order(), Some(vec!["A.esp".to_string()]));
        assert_eq!(c.disabled_plugins(), HashSet::from(["b.esp".to_string()]));
    }

    fn load_text(dir: &Path, text: &str) -> Result<Collection> {
        let path = dir.join("collection.json");
        std::fs::write(&path, text).unwrap();
        Collection::load(&path, &Overrides::default(), false)
    }

    #[rstest]
    #[case::not_json("{")]
    #[case::empty_file("")]
    #[case::text("\"mods\"")]
    #[case::number("5")]
    fn a_manifest_that_is_not_an_object_is_an_error(dir: TempDir, #[case] text: &str) {
        let err = load_text(dir.path(), text).unwrap_err().to_string();
        assert!(err.contains("collection.json: invalid JSON"), "{err}");
    }

    #[rstest]
    fn a_missing_manifest_is_an_error(dir: TempDir) {
        let err = Collection::load(&dir.path().join("none.json"), &Overrides::default(), false).unwrap_err();
        assert!(err.to_string().ends_with("none.json does not exist"), "{err}");
    }

    #[rstest]
    fn fields_with_an_incorrect_type_get_the_default(dir: TempDir) {
        let c = load_text(dir.path(), r#"{"mods": {"a": 1}, "modRules": "x", "loadOrder": 5}"#).unwrap();
        assert!(c.mods.is_empty() && c.rules.is_empty() && c.load_order.is_empty());

        let entry = json!({"name": 5, "source": "x", "phase": "x", "choices": 5, "hashes": {"path": "a"},
            "domainName": [], "mwpipe": {"data": "folder"}});
        let c = load_text(dir.path(), &json!({"mods": [entry, "junk", null]}).to_string()).unwrap();
        assert_eq!(c.mods.len(), 1);
        let m = &c.mods[0];
        assert_eq!(
            (m.name.as_str(), m.source.kind, m.phase, m.domain.as_str()),
            ("mod0", SourceKind::Other, 0, "morrowind")
        );
        assert!(m.choices.is_none() && m.hashes.is_empty() && m.data_override().is_empty());
    }

    #[rstest]
    fn the_folder_of_a_mod_is_one_path_component(
        #[values("../../etc", "/etc/passwd", "a\\..\\b", "..", "a\0b\n")] name: &str,
    ) {
        let m = Mod::new(1, name);
        for text in [m.dir_name(), m.key()] {
            assert_eq!(Path::new(&text).file_name().and_then(|n| n.to_str()), Some(text.as_str()));
            assert!(!text.contains(['\\', '\0', '\n']), "{text:?}");
        }
    }
}
