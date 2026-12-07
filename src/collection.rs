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
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::util::{Error, Result, get_str, load_json, py_str, safe_name, truthy};

/// Return `source` with its snake_case keys (file_id) changed to camelCase (fileId).
pub fn normalize_source(source: &Map<String, Value>) -> Map<String, Value> {
    let camel = |key: &str| {
        let mut parts = key.split('_');
        let mut out = parts.next().unwrap_or("").to_string();
        for part in parts {
            let mut chars = part.chars();
            if let Some(first) = chars.next() {
                out.extend(first.to_uppercase());
                out.push_str(&chars.as_str().to_lowercase());
            }
        }
        out
    };
    source.iter().map(|(k, v)| (camel(k), v.clone())).collect()
}

/// One mod of a collection.json file.
#[derive(Debug, Clone, Default)]
pub struct Mod {
    pub index: usize, // position in collection.json, used as a stable tie-breaker
    pub name: String,
    pub source: Map<String, Value>,
    pub optional: bool,
    pub phase: i64,
    pub choices: Option<Value>,
    pub hashes: Option<Value>,
    pub patches: Option<Value>,
    pub overrides: Map<String, Value>,
    pub domain: String,
}

impl Mod {
    #[cfg(test)]
    pub fn new(index: usize, name: &str) -> Self {
        Mod { index, name: name.to_string(), domain: "morrowind".to_string(), ..Default::default() }
    }

    pub fn src(&self, key: &str) -> Option<&Value> {
        self.source.get(key)
    }

    pub fn src_str(&self, key: &str) -> &str {
        self.source.get(key).and_then(Value::as_str).unwrap_or("")
    }

    /// The mod as a build-collection mod list shows it.
    pub fn list_url(&self) -> String {
        if self.src_str("type") == "nexus" {
            let url = format!("https://www.nexusmods.com/{}/mods/{}", self.domain, py_str(self.src("modId")));
            if truthy(self.src("fileId")) {
                return format!("{url}?tab=files&file_id={}", py_str(self.src("fileId")));
            }
            return url;
        }
        match self.src("url") {
            Some(url) if truthy(Some(url)) => py_str(Some(url)),
            _ => self.name.clone(),
        }
    }

    pub fn key(&self) -> String {
        if self.src_str("type") == "nexus" {
            return format!("{}-{}", py_str(self.src("modId")), py_str(self.src("fileId")));
        }
        let logical = self.src_str("logicalFilename");
        safe_name(if logical.is_empty() { &self.name } else { logical }, 60)
    }

    pub fn dir_name(&self) -> String {
        format!("{:03} {}", self.index, safe_name(&self.name, 80))
    }

    /// The `data` override: the archive folders to install.
    pub fn data_override(&self) -> Vec<String> {
        match self.overrides.get("data") {
            Some(Value::Array(items)) => items.iter().map(|v| py_str(Some(v))).collect(),
            _ => Vec::new(),
        }
    }

    /// Return true if a Vortex IModReference points to this mod.
    pub fn matches(&self, reference: &Value) -> bool {
        let repo = reference.get("repo").filter(|r| truthy(Some(r)));
        if let Some(file_id) = repo.and_then(|r| r.get("fileId")).filter(|v| truthy(Some(v))) {
            if py_str(Some(file_id)) == py_str(self.src("fileId")) {
                return true;
            }
        }
        if let Some(md5) = reference.get("fileMD5").filter(|v| truthy(Some(v))) {
            if Some(md5) == self.src("md5") {
                return true;
            }
        }
        for (key, own) in [("logicalFileName", "logicalFilename"), ("fileExpression", "fileExpression")] {
            if let (Some(theirs), own) = (get_str(reference, key), self.src_str(own)) {
                if !theirs.is_empty() && !own.is_empty() && theirs.to_lowercase() == own.to_lowercase() {
                    return true;
                }
            }
        }
        false
    }
}

/// A collection manifest: its mods, with the load order and the disabled plugins.
#[derive(Debug, Clone, Default)]
pub struct Collection {
    pub mods: Vec<Mod>,
    pub rules: Vec<Value>,
    pub load_order: Vec<Value>,
}

impl Collection {
    pub fn load(path: &Path, overrides: &Value, include_optional: bool) -> Result<Collection> {
        let raw = load_json(path, Value::Null)?;
        if raw.is_null() {
            return Err(Error::new(format!("{} does not exist", path.display())));
        }
        let empty = json!({});
        let configured_mods = overrides.get("mods").unwrap_or(&empty);
        let mut mods = Vec::new();
        for (i, m) in raw.get("mods").and_then(Value::as_array).into_iter().flatten().enumerate() {
            let object = |key: &str| m.get(key).filter(|v| !v.is_null()).cloned();
            let mut module = Mod {
                index: i,
                name: get_str(m, "name").map_or_else(|| format!("mod{i}"), String::from),
                source: normalize_source(m.get("source").and_then(Value::as_object).unwrap_or(&Map::new())),
                optional: truthy(m.get("optional")),
                phase: m.get("phase").and_then(|p| p.as_i64().or_else(|| p.as_f64().map(|f| f as i64))).unwrap_or(0),
                choices: object("choices"),
                hashes: object("hashes"),
                patches: object("patches"),
                overrides: Map::new(),
                domain: get_str(m, "domainName").filter(|d| !d.is_empty()).unwrap_or("morrowind").to_lowercase(),
            };
            // "mwpipe": {"data": [...]} is written by build-collection from "+ folder" lines; overrides.json wins.
            let configured = configured_mods
                .get(module.key())
                .filter(|v| truthy(Some(v)))
                .or_else(|| configured_mods.get(&module.name))
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let mut merged = m.get("mwpipe").and_then(Value::as_object).cloned().unwrap_or_default();
            merged.extend(configured);
            module.overrides = merged;
            let skip = truthy(module.overrides.get("skip"));
            if skip || (module.optional && !include_optional && !truthy(module.overrides.get("include"))) {
                log::info!("skipping {} mod: {}", if module.optional { "optional" } else { "excluded" }, module.name);
                continue;
            }
            mods.push(module);
        }
        let list = |key: &str| raw.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
        Ok(Collection { mods, rules: list("modRules"), load_order: list("loadOrder") })
    }

    /// Order the mods so that later entries override earlier entries (OpenMW data= semantics).
    ///
    /// Start from (phase, collection index). Apply the before/after rules with a stable
    /// topological sort. Report each cycle and break it with the base order.
    pub fn data_order(&self) -> Vec<Mod> {
        let mut after: BTreeMap<usize, BTreeSet<usize>> =
            self.mods.iter().map(|m| (m.index, BTreeSet::new())).collect();
        let by_ref = |reference: &Value| -> Vec<usize> {
            self.mods.iter().filter(|m| m.matches(reference)).map(|m| m.index).collect()
        };
        let empty = json!({});
        for rule in &self.rules {
            let kind = get_str(rule, "type").unwrap_or("");
            if kind != "before" && kind != "after" {
                continue;
            }
            for src in by_ref(rule.get("source").unwrap_or(&empty)) {
                for dst in by_ref(rule.get("reference").unwrap_or(&empty)) {
                    if src == dst {
                        continue;
                    }
                    if kind == "after" {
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

    fn entry_name(entry: &Value) -> Option<&str> {
        get_str(entry, "name").filter(|n| !n.is_empty()).or_else(|| get_str(entry, "id").filter(|n| !n.is_empty()))
    }

    fn enabled(entry: &Value) -> bool {
        entry.get("enabled").is_none_or(|v| truthy(Some(v)))
    }

    /// Lower-case names of the plugins that the author disabled (for example, either/or plugins of one mod).
    pub fn disabled_plugins(&self) -> HashSet<String> {
        self.load_order
            .iter()
            .filter(|e| !Self::enabled(e))
            .map(|e| Self::entry_name(e).unwrap_or("").to_lowercase())
            .collect()
    }

    /// Enabled plugins in the order of the author, or None if the collection has no load order.
    pub fn plugin_order(&self) -> Option<Vec<String>> {
        if self.load_order.is_empty() {
            return None;
        }
        Some(
            self.load_order
                .iter()
                .filter(|e| Self::enabled(e))
                .filter_map(|e| Self::entry_name(e).map(String::from))
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::tmp;

    #[test]
    fn rules_order_the_mods() {
        let dir = tmp();
        let path = dir.path().join("collection.json");
        let data = json!({"mods": [
            {"name": "A", "source": {"type": "nexus", "modId": 1, "fileId": 10}},
            {"name": "B", "source": {"type": "nexus", "modId": 2, "fileId": 20}},
            {"name": "C", "source": {"type": "nexus", "modId": 3, "fileId": 30}},
        ], "modRules": [
            {"type": "before", "source": {"repo": {"fileId": "30"}}, "reference": {"repo": {"fileId": "10"}}},
        ]});
        std::fs::write(&path, data.to_string()).unwrap();
        let order: Vec<String> =
            Collection::load(&path, &json!({}), false).unwrap().data_order().into_iter().map(|m| m.name).collect();
        let pos = |n: &str| order.iter().position(|o| o == n).unwrap();
        assert!(pos("C") < pos("A")); // C must load before A
        assert_eq!(order.len(), 3);
    }

    #[test]
    fn snake_case_source() {
        let source = json!({"mod_id": 1, "file_id": 2, "md5": "x", "logicalFilename": "a"});
        assert_eq!(
            Value::Object(normalize_source(source.as_object().unwrap())),
            json!({"modId": 1, "fileId": 2, "md5": "x", "logicalFilename": "a"})
        );
    }

    #[test]
    fn keys_and_urls() {
        let mut m = Mod::new(3, "Some: Mod");
        m.source = json!({"type": "nexus", "modId": 5, "fileId": "7"}).as_object().unwrap().clone();
        assert_eq!(m.key(), "5-7");
        assert_eq!(m.dir_name(), "003 Some_ Mod");
        assert_eq!(m.list_url(), "https://www.nexusmods.com/morrowind/mods/5?tab=files&file_id=7");
    }
}
