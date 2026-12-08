//! The dialogue lines, NPCs and creatures of a load order (the DIAL, INFO, NPC_ and CREA records).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use indexmap::IndexMap;

use crate::tes3::{DELETED, for_each_record, subrecords, zstring};
use crate::util::Result;

/// The type of a dialogue topic (DIAL DATA). The names are the types of the OpenMW `DialogueResponse` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Topic,
    Voice,
    Greeting,
    Persuasion,
    Journal,
}

impl Kind {
    fn from_byte(byte: u8) -> Kind {
        match byte {
            1 => Kind::Voice,
            2 => Kind::Greeting,
            3 => Kind::Persuasion,
            4 => Kind::Journal,
            _ => Kind::Topic,
        }
    }
}

/// The sex of a speaker, with the directory name that VoV uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Sex {
    Male,
    Female,
}

impl Sex {
    pub fn dir(self) -> &'static str {
        match self {
            Sex::Male => "m",
            Sex::Female => "f",
        }
    }
}

/// One dialogue line (INFO record) with the conditions that select its speaker. IDs are in lower case.
#[derive(Debug, Clone, PartialEq)]
pub struct Info {
    pub id: String,
    pub kind: Kind,
    pub text: String,
    pub actor: String,
    pub race: String,
    pub class: String,
    /// "ffff" means: the speaker has no faction.
    pub faction: String,
    pub sex: Option<Sex>,
    /// The sound file of a voiced line (SNAM), relative to `Sound`, for example `Vo\d\m\Hlo_DM001.mp3`.
    pub sound: String,
}

/// An NPC. IDs are in lower case.
#[derive(Debug, Clone, PartialEq)]
pub struct Npc {
    pub actor: String,
    pub name: String,
    pub race: String,
    pub sex: Sex,
    pub faction: String,
    pub class: String,
}

/// The last version of each line, NPC and creature in a load order.
#[derive(Debug, Default)]
pub struct LoadOrder {
    /// Info ID -> line, in the order of the first version.
    pub infos: IndexMap<String, Info>,
    pub npcs: HashMap<String, Npc>,
    pub creatures: HashSet<String>,
    /// Script ID (lower case) -> the script text.
    pub scripts: HashMap<String, String>,
    /// Actor ID (NPC or creature) -> its script ID (lower case).
    pub actor_scripts: HashMap<String, String>,
}

/// The fields of a record: the first sub-record of each tag.
fn fields(data: &[u8]) -> HashMap<&[u8], &[u8]> {
    let mut map = HashMap::new();
    for (tag, body) in subrecords(data) {
        map.entry(tag).or_insert(body);
    }
    map
}

fn field(map: &HashMap<&[u8], &[u8]>, tag: &[u8]) -> String {
    map.get(tag).map(|b| zstring(b)).unwrap_or_default()
}

/// Read the plugins in load order. A later version of a record replaces the earlier version.
pub fn read_load_order(plugins: &[PathBuf]) -> Result<LoadOrder> {
    let mut order = LoadOrder::default();
    for path in plugins {
        let mut kind = Kind::Topic;
        for_each_record(path, &[b"DIAL", b"INFO", b"NPC_", b"CREA", b"SCPT"], |tag, flags, data| {
            let map = fields(data);
            let deleted = flags & DELETED != 0 || map.contains_key(&b"DELE"[..]);
            match tag {
                b"DIAL" => kind = Kind::from_byte(map.get(&b"DATA"[..]).and_then(|d| d.first().copied()).unwrap_or(0)),
                b"INFO" => {
                    let id = field(&map, b"INAM").to_lowercase();
                    if id.is_empty() {
                        return;
                    }
                    if deleted {
                        order.infos.shift_remove(&id);
                        return;
                    }
                    let sex = match map.get(&b"DATA"[..]).and_then(|d| d.get(9)).map(|b| *b as i8) {
                        Some(0) => Some(Sex::Male),
                        Some(1) => Some(Sex::Female),
                        _ => None,
                    };
                    let text = map.get(&b"NAME"[..]).map(|b| crate::util::decode_cp1252(b)).unwrap_or_default();
                    let info = Info {
                        id: id.clone(),
                        kind,
                        text: text.trim_end_matches('\0').to_string(),
                        actor: field(&map, b"ONAM").to_lowercase(),
                        race: field(&map, b"RNAM").to_lowercase(),
                        class: field(&map, b"CNAM").to_lowercase(),
                        faction: field(&map, b"FNAM").to_lowercase(),
                        sex,
                        sound: field(&map, b"SNAM"),
                    };
                    order.infos.insert(id, info);
                }
                b"SCPT" => {
                    let id = map.get(&b"SCHD"[..]).map(|h| zstring(&h[..h.len().min(32)])).unwrap_or_default();
                    let id = id.to_lowercase();
                    if deleted {
                        order.scripts.remove(&id);
                    } else if !id.is_empty() {
                        let text = map.get(&b"SCTX"[..]).map(|b| crate::util::decode_cp1252(b)).unwrap_or_default();
                        order.scripts.insert(id, text);
                    }
                }
                _ => {
                    let actor = field(&map, b"NAME").to_lowercase();
                    order.npcs.remove(&actor);
                    order.creatures.remove(&actor);
                    order.actor_scripts.remove(&actor);
                    if deleted {
                        return;
                    }
                    let script = field(&map, b"SCRI").to_lowercase();
                    if !script.is_empty() {
                        order.actor_scripts.insert(actor.clone(), script);
                    }
                    if tag == b"CREA" {
                        order.creatures.insert(actor);
                    } else {
                        let flag = map.get(&b"FLAG"[..]).and_then(|f| f.first().copied()).unwrap_or(0);
                        let npc = Npc {
                            actor: actor.clone(),
                            name: field(&map, b"FNAM"),
                            race: field(&map, b"RNAM").to_lowercase(),
                            sex: if flag & 1 != 0 { Sex::Female } else { Sex::Male },
                            faction: field(&map, b"ANAM").to_lowercase(),
                            class: field(&map, b"CNAM").to_lowercase(),
                        };
                        order.npcs.insert(actor, npc);
                    }
                }
            }
        })?;
    }
    Ok(order)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::testutil::{dir, record, tes3, touch};
    use rstest::rstest;
    use std::path::Path;
    use tempfile::TempDir;

    pub fn z(text: &str) -> Vec<u8> {
        format!("{text}\0").into_bytes()
    }

    pub fn dial(name: &str, kind: u8) -> Vec<u8> {
        record(b"DIAL", &[(b"NAME", &z(name)), (b"DATA", &[kind])])
    }

    /// An INFO record. `conditions` are (tag, value): ONAM actor, RNAM race, CNAM class, FNAM faction, SNAM sound.
    pub fn info(id: &str, text: &str, sex: i8, conditions: &[(&[u8; 4], &str)]) -> Vec<u8> {
        let mut data = [0u8; 12];
        data[9] = sex as u8;
        let id = z(id);
        let values: Vec<(&[u8; 4], Vec<u8>)> = conditions.iter().map(|(t, v)| (*t, z(v))).collect();
        let mut subs: Vec<(&[u8], &[u8])> = vec![(b"INAM", &id), (b"DATA", &data)];
        subs.extend(values.iter().map(|(t, v)| (&t[..], v.as_slice())));
        subs.push((b"NAME", text.as_bytes()));
        record(b"INFO", &subs)
    }

    pub fn npc(actor: &str, race: &str, female: bool, faction: &str, class: &str) -> Vec<u8> {
        let flag = (female as u32).to_le_bytes();
        let (a, r, f, c) = (z(actor), z(race), z(faction), z(class));
        record(b"NPC_", &[(b"NAME", &a), (b"FNAM", &a), (b"RNAM", &r), (b"CNAM", &c), (b"ANAM", &f), (b"FLAG", &flag)])
    }

    /// A SCPT record: the header (the name in 32 bytes, then five numbers) and the text.
    pub fn script(name: &str, text: &str) -> Vec<u8> {
        let mut header = name.as_bytes().to_vec();
        header.resize(52, 0);
        record(b"SCPT", &[(b"SCHD", &header), (b"SCTX", text.as_bytes())])
    }

    pub fn plugin(path: &Path, records: &[Vec<u8>]) -> PathBuf {
        touch(path, &[vec![tes3(&[])], records.to_vec()].concat().concat())
    }

    #[rstest]
    fn reads_lines_npcs_and_creatures(dir: TempDir) {
        let path = plugin(
            &dir.path().join("a.esp"),
            &[
                dial("Greeting 1", 2),
                info("100", "Hello.", 1, &[(b"RNAM", "Dark Elf"), (b"FNAM", "FFFF")]),
                dial("little secret", 0),
                info("101", "A secret.", -1, &[(b"ONAM", "Fargoth")]),
                npc("Fargoth", "Wood Elf", false, "", "Commoner"),
                npc("Ama", "Dark Elf", true, "Hlaalu", "Trader"),
                record(b"CREA", &[(b"NAME", &z("mudcrab_talk")), (b"SCRI", &z("Crab_Script"))]),
                dial("Hello", 1),
                info("102", "Greetings.", 0, &[(b"ONAM", "Vivec_God"), (b"SNAM", "Vo\\Misc\\Viv_1.mp3")]),
                script("Crab_Script", "begin crab_script\nSay \"Vo\\Misc\\c.mp3\" \"Click.\"\nend"),
            ],
        );
        let order = read_load_order(&[path]).unwrap();
        let first = &order.infos["100"];
        assert_eq!(
            (first.kind, first.sex, first.race.as_str(), first.faction.as_str(), first.text.as_str()),
            (Kind::Greeting, Some(Sex::Female), "dark elf", "ffff", "Hello.")
        );
        assert_eq!((order.infos["101"].kind, order.infos["101"].actor.as_str()), (Kind::Topic, "fargoth"));
        let ama = &order.npcs["ama"];
        assert_eq!(
            (ama.race.as_str(), ama.sex, ama.faction.as_str(), ama.class.as_str()),
            ("dark elf", Sex::Female, "hlaalu", "trader")
        );
        assert_eq!(order.creatures, HashSet::from(["mudcrab_talk".to_string()]));
        let hello = &order.infos["102"];
        assert_eq!(
            (hello.kind, hello.actor.as_str(), hello.sound.as_str()),
            (Kind::Voice, "vivec_god", "Vo\\Misc\\Viv_1.mp3")
        );
        assert_eq!(order.actor_scripts["mudcrab_talk"], "crab_script");
        assert!(order.scripts["crab_script"].contains("Click."));
    }

    #[rstest]
    fn later_plugins_replace_and_delete(dir: TempDir) {
        let a = plugin(
            &dir.path().join("a.esm"),
            &[dial("t", 0), info("1", "old", -1, &[]), info("2", "gone", -1, &[]), npc("x", "Nord", false, "", "")],
        );
        let deleted_info = record(b"INFO", &[(b"INAM", &z("2")), (b"DELE", &[0; 4])]);
        let deleted_npc = record(b"NPC_", &[(b"NAME", &z("x")), (b"DELE", &[0; 4])]);
        let b =
            plugin(&dir.path().join("b.esp"), &[dial("t", 0), info("1", "new", -1, &[]), deleted_info, deleted_npc]);
        let order = read_load_order(&[a, b]).unwrap();
        let texts: Vec<(&str, &str)> = order.infos.values().map(|i| (i.id.as_str(), i.text.as_str())).collect();
        assert_eq!(texts, [("1", "new")]);
        assert!(order.npcs.is_empty());
    }
}
