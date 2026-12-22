//! The dialogue lines, NPCs and creatures of a load order (the DIAL, INFO, NPC_ and CREA records), and where the
//! actors can be (the CELL, REGN and LEVC records, the scripts and the dialogue results).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;

use crate::tes3::{DELETED, for_each_record, subrecords, zstring};
use crate::util::{Result, file_name};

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
    /// The topic (DIAL NAME) in lower case, for example "hello" for the voiced greetings.
    pub topic: String,
    pub text: String,
    pub actor: String,
    pub race: String,
    pub class: String,
    /// "ffff" means: the speaker has no faction.
    pub faction: String,
    pub sex: Option<Sex>,
    /// The sound file of a voiced line (SNAM), relative to `Sound`, for example `Vo\d\m\Hlo_DM001.mp3`.
    pub sound: String,
    /// The cell condition (ANAM): the start of the name of the cell, in lower case.
    pub cell: String,
    /// The condition on the rank of the player (DATA byte 10, from 0). Without `pc_faction`, the player must have
    /// this rank in the faction of the speaker; with it, at least this rank in that faction.
    pub pc_rank: Option<u8>,
    /// The condition on the faction of the player (DNAM), in lower case.
    pub pc_faction: String,
    /// The file name of the plugin that adds the line first (for example `Bloodmoon.esm`). A later plugin that
    /// changes the line does not change its source.
    pub source: String,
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
    /// The rank in its faction (NPDT), if it has a faction.
    pub rank: Option<u8>,
}

/// The display names of the races, classes and factions, and the rank names of the factions. IDs in lower case.
#[derive(Debug, Default)]
pub struct Names {
    pub races: HashMap<String, String>,
    pub classes: HashMap<String, String>,
    pub factions: HashMap<String, String>,
    pub ranks: HashMap<String, Vec<String>>,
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
    /// Actor ID -> the names (lower case) of the cells where the game can show it: the cells of its references
    /// and, for an exterior, the cells next to them. Only actors with references.
    pub cells: HashMap<String, HashSet<String>>,
    /// The IDs (lower case) that a script or a dialogue result names, and the entries of the leveled creature
    /// lists. The game can put these actors into the world.
    pub named: HashSet<String>,
    /// The actors that a script or a dialogue result can move to another cell (AiTravel, PositionCell, ...).
    pub moving: HashSet<String>,
    /// Actor ID -> the first script or dialogue result that moves it (for the debug log).
    pub move_sources: HashMap<String, String>,
    pub names: Names,
}

impl LoadOrder {
    /// Return false if the game never shows the actor: it has no reference in a cell, and no script, dialogue
    /// result or leveled list names it. (A Lua script of a mod can still make it. mwpipe cannot see this.)
    pub fn in_world(&self, actor: &str) -> bool {
        self.cells.contains_key(actor) || self.named.contains(actor)
    }

    /// Return true if the actor can say a line with this cell condition. OpenMW compares the start of the cell
    /// name, without case. An actor without references, or one that scripts can move, can be in all cells.
    pub fn can_be_in(&self, actor: &str, cell: &str) -> bool {
        if cell.is_empty() || self.moving.contains(actor) {
            return true;
        }
        self.cells.get(actor).is_none_or(|cells| cells.iter().any(|c| c.starts_with(cell)))
    }
}

/// A command that moves its subject to another cell, or one that puts its first argument into the world. The
/// subject is the target before `->`, or the actor that runs the script.
static MOVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(?:(?:"([^"\r\n]+)"|([\w'.-]+))[ \t]*->[ \t]*)?\b(aitravel|aifollowcell|aifollow|aiescortcell|aiescort|positioncell|position|moveworld|placeatpc|placeatme|placeitemcell|placeitem)\b[ \t,]*(?:"([^"\r\n]+)"|([\w'.-]+))?"#,
    )
    .unwrap()
});

/// `"<actor>"->StartScript <script>`: the script runs on that actor.
static START: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:"([^"\r\n]+)"|([\w'.-]+))[ \t]*->[ \t]*startscript[ \t,]*"?([\w]+)"?"#).unwrap()
});

/// A name in a line of a script: a quoted text, or a word.
static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""([^"\r\n]+)"|([^\s,"()]+)"#).unwrap());

/// Add the names in a line of a script to `out` (lower case).
fn names_in(line: &str, out: &mut HashSet<String>) {
    for part in line.split("->") {
        for name in NAME.captures_iter(part) {
            if let Some(m) = name.get(1).or_else(|| name.get(2)) {
                out.insert(m.as_str().trim().to_lowercase());
            }
        }
    }
}

/// The actors that the movement commands of a script text move to another cell. `runners` are the actors that
/// run the text. `outside` are the actors with a reference in an exterior cell. `source` names the script or the
/// dialogue result in `out` (actor -> the first source that moves it).
///
/// `PositionCell`, `AiFollowCell` and `AiEscortCell` move the actor to another cell, and `AiFollow player` takes it
/// through doors with the player. `AiTravel`, `AiEscort`, `Position`, `MoveWorld` and `AiFollow` of another actor
/// keep it in its cell: only in an exterior can it walk into the next cells.
fn moved_by(
    text: &str,
    runners: &[String],
    source: &str,
    outside: &HashSet<String>,
    out: &mut HashMap<String, String>,
) {
    let mut add = |actor: String| {
        out.entry(actor).or_insert_with(|| source.to_string());
    };
    let text_of = |c: &regex::Captures, a: usize, b: usize| {
        c.get(a).or_else(|| c.get(b)).map(|m| m.as_str().trim().to_lowercase())
    };
    for cmd in MOVE.captures_iter(text) {
        let command = cmd[3].to_lowercase();
        let argument = text_of(&cmd, 4, 5);
        if command.starts_with("place") {
            argument.into_iter().for_each(&mut add); // the object that the command puts into the world
            continue;
        }
        let other_cell = match command.as_str() {
            "positioncell" | "aifollowcell" | "aiescortcell" => true,
            "aifollow" => argument.as_deref() == Some("player"),
            _ => false,
        };
        let subjects = match text_of(&cmd, 1, 2) {
            Some(subject) if subject != "player" => vec![subject],
            Some(_) => vec![], // the player moves
            None => runners.to_vec(),
        };
        subjects.into_iter().filter(|s| other_cell || outside.contains(s)).for_each(&mut add);
    }
}

/// The scripts and dialogue results of a load order: which actors they name, and which they can move.
fn script_names(order: &mut LoadOrder, results: &[DialogueResult], outside: &HashSet<String>) {
    // script ID -> the actors that run it: its owners, and the targets of `->StartScript`
    let mut runners: HashMap<String, Vec<String>> = HashMap::new();
    for (actor, script) in &order.actor_scripts {
        runners.entry(script.clone()).or_default().push(actor.clone());
    }
    let mut named = HashSet::new();
    for text in order.scripts.values().chain(results.iter().map(|r| &r.text)) {
        text.lines().for_each(|line| names_in(line, &mut named));
        for start in START.captures_iter(text) {
            if let Some(actor) = start.get(1).or_else(|| start.get(2)) {
                let actor = actor.as_str().trim().to_lowercase();
                runners.entry(start[3].to_lowercase()).or_default().push(actor);
            }
        }
    }
    let mut moving = HashMap::new();
    for (script, text) in &order.scripts {
        let runs = runners.get(script).map(Vec::as_slice).unwrap_or_default();
        moved_by(text, runs, &format!("script {script}"), outside, &mut moving);
    }
    for DialogueResult { speaker, info, text } in results {
        // the result of a line runs on its speaker; without an actor condition, the speaker is not known
        let speakers: Vec<String> = [speaker.clone()].into_iter().filter(|s| !s.is_empty()).collect();
        moved_by(text, &speakers, &format!("the result of INFO {info}"), outside, &mut moving);
    }
    moving.remove("player");
    order.named.extend(named);
    order.moving = moving.keys().cloned().collect();
    order.move_sources = moving;
}

/// The cell of a reference, before the names of the regions are known.
enum Place {
    Named(String),
    Exterior(i32, i32),
}

/// The name of an exterior cell for the dialogue: its name, else the name of its region, else the default name.
fn exterior_name(cell: &Exterior, regions: &HashMap<String, String>) -> String {
    if !cell.name.is_empty() {
        return cell.name.to_lowercase();
    }
    regions.get(&cell.region).cloned().unwrap_or_else(|| "wilderness".to_string())
}

/// Sub-record tag -> body.
type Fields<'a> = HashMap<&'a [u8], &'a [u8]>;

/// The fields of a record: the first sub-record of each tag.
fn fields(data: &[u8]) -> Fields<'_> {
    let mut map = HashMap::new();
    for (tag, body) in subrecords(data) {
        map.entry(tag).or_insert(body);
    }
    map
}

fn field(map: &Fields, tag: &[u8]) -> String {
    map.get(tag).map(|b| zstring(b)).unwrap_or_default()
}

/// Read the display name of a RACE, CLAS or FACT record, and the rank names of a faction.
fn read_name(names: &mut Names, tag: &[u8], data: &[u8], map: &Fields) {
    let id = field(map, b"NAME").to_lowercase();
    let name = field(map, b"FNAM");
    match tag {
        b"RACE" => names.races.insert(id, name),
        b"CLAS" => names.classes.insert(id, name),
        _ => {
            let ranks = subrecords(data).filter(|(t, _)| *t == b"RNAM").map(|(_, b)| zstring(b));
            names.ranks.insert(id.clone(), ranks.collect());
            names.factions.insert(id, name)
        }
    };
}

/// Read an INFO record (a dialogue line) of the topic `topic`.
fn read_info(map: &Fields, id: String, kind: Kind, topic: &str, source: String) -> Info {
    let data = |i: usize| map.get(&b"DATA"[..]).and_then(|d| d.get(i)).map(|b| *b as i8);
    let sex = match data(9) {
        Some(0) => Some(Sex::Male),
        Some(1) => Some(Sex::Female),
        _ => None,
    };
    let text = map.get(&b"NAME"[..]).map(|b| crate::util::decode_cp1252(b)).unwrap_or_default();
    let lower = |tag: &[u8]| field(map, tag).to_lowercase();
    Info {
        id,
        kind,
        topic: topic.to_string(),
        text: text.trim_end_matches('\0').to_string(),
        actor: lower(b"ONAM"),
        race: lower(b"RNAM"),
        class: lower(b"CNAM"),
        faction: lower(b"FNAM"),
        sex,
        sound: field(map, b"SNAM"),
        cell: lower(b"ANAM"),
        pc_rank: data(10).and_then(|r| u8::try_from(r).ok()),
        pc_faction: lower(b"DNAM"),
        source,
    }
}

/// Read an NPC_ record.
fn read_npc(map: &Fields, actor: String) -> Npc {
    let flag = map.get(&b"FLAG"[..]).and_then(|f| f.first().copied()).unwrap_or(0);
    // NPDT: 52 bytes with the rank at 46, or 12 bytes (auto-calculated) with the rank at 4
    let rank = map.get(&b"NPDT"[..]).and_then(|d| match d.len() {
        52 => d.get(46).copied(),
        12 => d.get(4).copied(),
        _ => None,
    });
    let faction = field(map, b"ANAM").to_lowercase();
    Npc {
        actor,
        name: field(map, b"FNAM"),
        race: field(map, b"RNAM").to_lowercase(),
        sex: if flag & 1 != 0 { Sex::Female } else { Sex::Male },
        rank: rank.filter(|_| !faction.is_empty()),
        faction,
        class: field(map, b"CNAM").to_lowercase(),
    }
}

/// The records that `read_load_order` reads.
const RECORDS: [&[u8; 4]; 11] =
    [b"DIAL", b"INFO", b"NPC_", b"CREA", b"SCPT", b"CELL", b"REGN", b"LEVC", b"RACE", b"CLAS", b"FACT"];

/// Read the plugins in load order. A later version of a record replaces the earlier version.
pub fn read_load_order(plugins: &[PathBuf]) -> Result<LoadOrder> {
    let mut reader = Reader::default();
    for path in plugins {
        reader.dialogue = Dialogue { source: file_name(path), ..Dialogue::default() };
        for_each_record(path, &RECORDS, |tag, flags, data| reader.read(tag, flags, data))?;
    }
    Ok(reader.finish())
}

/// The result of a dialogue line: a script that runs after the line.
struct DialogueResult {
    /// The actor condition of the line. Empty: the speaker is not known.
    speaker: String,
    info: String,
    text: String,
}

/// An exterior cell: its name and the ID of its region.
#[derive(Default)]
struct Exterior {
    name: String,
    region: String,
}

/// The topic of the INFO records that come next, and the plugin that has them.
struct Dialogue {
    source: String,
    kind: Kind,
    topic: String,
}

impl Default for Dialogue {
    fn default() -> Self {
        Dialogue { source: String::new(), kind: Kind::Topic, topic: String::new() }
    }
}

/// The records of the plugins that `read_load_order` read until now.
#[derive(Default)]
struct Reader {
    order: LoadOrder,
    results: Vec<DialogueResult>,
    /// Region ID -> name (both in lower case).
    regions: HashMap<String, String>,
    /// Grid position -> cell.
    exteriors: HashMap<(i32, i32), Exterior>,
    /// Object ID -> the cells of its references.
    places: HashMap<String, Vec<Place>>,
    dialogue: Dialogue,
}

impl Reader {
    fn read(&mut self, tag: &[u8], flags: u32, data: &[u8]) {
        if tag == b"CELL" {
            self.read_cell(data); // a cell has many sub-records with the same tag
            return;
        }
        let map = fields(data);
        let deleted = flags & DELETED != 0 || map.contains_key(&b"DELE"[..]);
        match tag {
            b"RACE" | b"CLAS" | b"FACT" => read_name(&mut self.order.names, tag, data, &map),
            b"REGN" => {
                self.regions.insert(field(&map, b"NAME").to_lowercase(), field(&map, b"FNAM").to_lowercase());
            }
            b"LEVC" => {
                let entries = subrecords(data).filter(|(sub, _)| *sub == b"CNAM");
                self.order.named.extend(entries.map(|(_, body)| zstring(body).to_lowercase()));
            }
            b"DIAL" => {
                let kind = map.get(&b"DATA"[..]).and_then(|d| d.first().copied()).unwrap_or(0);
                self.dialogue.kind = Kind::from_byte(kind);
                self.dialogue.topic = field(&map, b"NAME").to_lowercase();
            }
            b"INFO" => self.read_line(&map, deleted),
            b"SCPT" => self.read_script(&map, deleted),
            _ => self.read_actor(tag, &map, deleted),
        }
    }

    /// Read an INFO record.
    fn read_line(&mut self, map: &Fields, deleted: bool) {
        let id = field(map, b"INAM").to_lowercase();
        if id.is_empty() {
            return;
        }
        let infos = &mut self.order.infos;
        if deleted {
            infos.shift_remove(&id);
            return;
        }
        let Dialogue { source, kind, topic } = &self.dialogue;
        let source = infos.get(&id).map_or(source, |old| &old.source).clone();
        let info = read_info(map, id.clone(), *kind, topic, source);
        let text = field(map, b"BNAM");
        if !text.is_empty() {
            self.results.push(DialogueResult { speaker: info.actor.clone(), info: id.clone(), text });
        }
        infos.insert(id, info);
    }

    /// Read a SCPT record.
    fn read_script(&mut self, map: &Fields, deleted: bool) {
        let id = map.get(&b"SCHD"[..]).map(|h| zstring(&h[..h.len().min(32)])).unwrap_or_default().to_lowercase();
        if deleted {
            self.order.scripts.remove(&id);
        } else if !id.is_empty() {
            let text = map.get(&b"SCTX"[..]).map(|b| crate::util::decode_cp1252(b)).unwrap_or_default();
            self.order.scripts.insert(id, text);
        }
    }

    /// Read an NPC_ or CREA record.
    fn read_actor(&mut self, tag: &[u8], map: &Fields, deleted: bool) {
        let order = &mut self.order;
        let actor = field(map, b"NAME").to_lowercase();
        order.npcs.remove(&actor);
        order.creatures.remove(&actor);
        order.actor_scripts.remove(&actor);
        if deleted {
            return;
        }
        let script = field(map, b"SCRI").to_lowercase();
        if !script.is_empty() {
            order.actor_scripts.insert(actor.clone(), script);
        }
        if tag == b"CREA" {
            order.creatures.insert(actor);
        } else {
            order.npcs.insert(actor.clone(), read_npc(map, actor));
        }
    }

    /// Read a CELL record: its name or grid position, and the object IDs of its references.
    fn read_cell(&mut self, data: &[u8]) {
        let (mut name, mut region, mut flags, mut grid) = (String::new(), String::new(), 0u32, (0i32, 0i32));
        let mut refs: Vec<String> = Vec::new();
        let mut in_refs = false;
        for (tag, body) in subrecords(data) {
            match tag {
                b"FRMR" => in_refs = true,
                b"NAME" if in_refs => refs.push(zstring(body).to_lowercase()),
                b"NAME" => name = zstring(body),
                b"RGNN" if !in_refs => region = zstring(body).to_lowercase(),
                b"DATA" if !in_refs && body.len() >= 12 => {
                    let int = |i: usize| i32::from_le_bytes([body[i], body[i + 1], body[i + 2], body[i + 3]]);
                    flags = int(0) as u32;
                    grid = (int(4), int(8));
                }
                _ => {}
            }
        }
        let place = || {
            if flags & 1 != 0 { Place::Named(name.to_lowercase()) } else { Place::Exterior(grid.0, grid.1) }
        };
        if flags & 1 == 0 {
            let entry = self.exteriors.entry(grid).or_default();
            if !name.is_empty() {
                entry.name = name.clone();
            }
            if !region.is_empty() {
                entry.region = region.clone();
            }
        }
        for id in refs {
            self.places.entry(id).or_default().push(place());
        }
    }

    /// Find the actors that scripts can move, and the cells of the actors.
    fn finish(self) -> LoadOrder {
        let Reader { mut order, results, regions, exteriors, places, .. } = self;
        let outside: HashSet<String> = places
            .iter()
            .filter(|(_, list)| list.iter().any(|p| matches!(p, Place::Exterior(..))))
            .map(|(actor, _)| actor.clone())
            .collect();
        script_names(&mut order, &results, &outside);
        add_cells(&mut order, places, &exteriors, &regions);
        order
    }
}

/// Add the cells of each NPC and creature: the cells of its references, and for an exterior cell also the cells
/// next to it.
fn add_cells(
    order: &mut LoadOrder,
    places: HashMap<String, Vec<Place>>,
    exteriors: &HashMap<(i32, i32), Exterior>,
    regions: &HashMap<String, String>,
) {
    let name_at = |x: i32, y: i32| exteriors.get(&(x, y)).map(|cell| exterior_name(cell, regions));
    for (actor, list) in places {
        if !order.npcs.contains_key(&actor) && !order.creatures.contains(&actor) {
            continue;
        }
        let mut cells = HashSet::new();
        for place in list {
            match place {
                Place::Named(name) => {
                    cells.insert(name);
                }
                Place::Exterior(x, y) => {
                    // the player can talk to the actor from the next cell
                    for (dx, dy) in (-1..=1).flat_map(|dx| (-1..=1).map(move |dy| (dx, dy))) {
                        cells.extend(name_at(x + dx, y + dy));
                    }
                }
            }
        }
        order.cells.insert(actor, cells);
    }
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
        data[10] = 0xff; // no condition on the rank of the player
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

    /// A CELL record with references to `objects`: an interior with `name`, or the exterior at `grid`.
    pub fn cell(name: &str, grid: Option<(i32, i32)>, region: &str, objects: &[&str]) -> Vec<u8> {
        let mut data = Vec::new();
        let (x, y) = grid.unwrap_or_default();
        data.extend((grid.is_none() as u32).to_le_bytes());
        data.extend(x.to_le_bytes());
        data.extend(y.to_le_bytes());
        let (name, region) = (z(name), z(region));
        let ids: Vec<Vec<u8>> = objects.iter().map(|o| z(o)).collect();
        let mut subs: Vec<(&[u8], &[u8])> = vec![(b"NAME", &name), (b"DATA", &data)];
        if grid.is_some() {
            subs.push((b"RGNN", &region));
        }
        for id in &ids {
            subs.extend([(&b"FRMR"[..], &[0u8; 4][..]), (b"NAME", id.as_slice())]);
        }
        record(b"CELL", &subs)
    }

    pub fn plugin(path: &Path, records: &[Vec<u8>]) -> PathBuf {
        touch(path, &[vec![tes3(&[])], records.to_vec()].concat().concat())
    }

    #[rstest]
    fn the_source_is_the_plugin_that_adds_the_line_first(dir: TempDir) {
        let base = plugin(&dir.path().join("Morrowind.esm"), &[dial("t", 0), info("1", "Old.", -1, &[])]);
        let changes = [dial("t", 0), info("1", "New.", -1, &[]), info("2", "Added.", -1, &[])];
        let order = read_load_order(&[base, plugin(&dir.path().join("Patch.esp"), &changes)]).unwrap();
        let found: Vec<(&str, &str)> = order.infos.values().map(|i| (i.text.as_str(), i.source.as_str())).collect();
        assert_eq!(found, [("New.", "Morrowind.esm"), ("Added.", "Patch.esp")]);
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
    #[case::no_condition(0xff, "", None, "")]
    #[case::rank_in_the_faction_of_the_speaker(3, "", Some(3), "")]
    #[case::rank_in_a_faction(0, "Mages Guild", Some(0), "mages guild")]
    fn reads_the_rank_condition_of_the_player(
        dir: TempDir,
        #[case] byte: u8,
        #[case] pc_faction: &str,
        #[case] rank: Option<u8>,
        #[case] faction: &str,
    ) {
        let mut data = [0u8; 12];
        data[10] = byte;
        let (id, dnam) = (z("1"), z(pc_faction));
        let mut subs: Vec<(&[u8], &[u8])> = vec![(b"INAM", &id), (b"DATA", &data), (b"NAME", b"Hi.")];
        if !pc_faction.is_empty() {
            subs.push((b"DNAM", &dnam));
        }
        let path = plugin(&dir.path().join("a.esp"), &[dial("t", 0), record(b"INFO", &subs)]);
        let order = read_load_order(&[path]).unwrap();
        assert_eq!((order.infos["1"].pc_rank, order.infos["1"].pc_faction.as_str()), (rank, faction));
    }

    #[rstest]
    fn reads_where_the_actors_can_be(dir: TempDir) {
        let npcs = ["inside", "outside", "spawned", "placed_by_script", "traveller", "follower", "nowhere"];
        let mut records: Vec<Vec<u8>> = npcs.iter().map(|n| npc(n, "Nord", false, "", "")).collect();
        records.extend([
            record(b"REGN", &[(b"NAME", &z("Bitter Coast Region")), (b"FNAM", &z("Bitter Coast Region"))]),
            cell("Seyda Neen, Census and Excise Office", None, "", &["inside", "chair"]),
            cell("Seyda Neen", Some((-2, -9)), "Bitter Coast Region", &[]),
            cell("", Some((-3, -9)), "Bitter Coast Region", &["outside"]),
            cell("", Some((-5, -9)), "", &[]),
            record(b"LEVC", &[(b"CNAM", &z("Spawned"))]),
            script(
                "move_it",
                "begin move_it\n\"Traveller\"->AiTravel 1 2 3\nPlaceAtPC \"placed_by_script\" 1 1 1\nend",
            ),
            dial("follow me", 0),
            info("1", "Lead on.", -1, &[(b"ONAM", "Follower"), (b"BNAM", "AiFollow player 0 0 0 0")]),
        ]);
        let order = read_load_order(&[plugin(&dir.path().join("a.esp"), &records)]).unwrap();
        assert_eq!(order.cells["inside"], HashSet::from(["seyda neen, census and excise office".to_string()]));
        // the next cells: the named cell and the region of the cells without a name
        assert_eq!(
            order.cells["outside"],
            HashSet::from(["seyda neen".to_string(), "bitter coast region".to_string()])
        );
        assert!(!order.cells.contains_key("chair"));
        let in_world: Vec<&str> = npcs.iter().copied().filter(|n| order.in_world(n)).collect();
        assert_eq!(in_world, ["inside", "outside", "spawned", "placed_by_script", "traveller"]);
        let can_be_in = |actor: &str, cell: &str| order.can_be_in(actor, cell);
        assert!(can_be_in("inside", "seyda neen"));
        assert!(!can_be_in("inside", "balmora"));
        assert!(can_be_in("outside", "bitter coast"));
        assert!(can_be_in("traveller", "balmora"));
        assert!(can_be_in("follower", "balmora"));
        assert!(can_be_in("spawned", "balmora"));
    }

    #[rstest]
    #[case::player_teleport("Player->PositionCell 0 0 0 0 \"Mournhold\"", &[])]
    #[case::self_teleport("PositionCell, 0, 0, 0, 0, \"Mournhold\"", &["runner"])]
    #[case::follows_an_actor("\"Her Guard\"->AiFollow \"King Hlaalu Helseth\" 0 0 0 0", &[])]
    #[case::follows_the_player("AiFollow player 0 0 0 0", &["runner"])]
    #[case::follow_cell("\"Her Guard\"->AiFollowCell player \"Vivec\" 0 0 0 0", &["her guard"])]
    #[case::travel_outside("if ( x == 1 )\n  guard_1->AITravel 1 2 3\nendif", &["guard_1"])]
    #[case::travel_inside("\"King Hlaalu Helseth\"->AiTravel 1 2 3", &[])]
    #[case::position_inside("Position 1 2 3 0", &[])]
    #[case::place_at_pc("PlaceAtPC \"Spawned One\" 1 128 1", &["spawned one"])]
    #[case::place_item_cell("PlaceItemCell, \"x\", \"Balmora\", 0, 0, 0, 0", &["x"])]
    #[case::no_movement("\"king hlaalu helseth\"->Disable\nGetDistance player", &[])]
    fn movement_commands_move_their_subject(#[case] text: &str, #[case] expected: &[&str]) {
        let mut moved = HashMap::new();
        moved_by(text, &["runner".to_string()], "script s", &HashSet::from(["guard_1".to_string()]), &mut moved);
        assert_eq!(moved.keys().cloned().collect::<HashSet<_>>(), expected.iter().map(|e| e.to_string()).collect());
        assert!(moved.values().all(|s| s == "script s"));
    }

    #[rstest]
    fn a_started_script_moves_its_target(dir: TempDir) {
        let records = [
            npc("helseth", "Dark Elf", false, "", ""),
            npc("guard", "Dark Elf", false, "", ""),
            script("go", "begin go\nPositionCell 0 0 0 0 \"Mournhold\"\nend"),
            script("start", "begin start\n\"Guard\"->StartScript go\nPlayer->PositionCell 0 0 0 0 \"x\"\nend"),
            dial("t", 0),
            info("1", "Come.", -1, &[(b"ONAM", "Helseth"), (b"BNAM", "Player->PositionCell 0 0 0 0 \"Palace\"")]),
        ];
        let order = read_load_order(&[plugin(&dir.path().join("a.esp"), &records)]).unwrap();
        assert_eq!(order.moving, HashSet::from(["guard".to_string()]));
        assert_eq!(order.move_sources["guard"], "script go");
    }

    #[rstest]
    fn reads_the_names_and_the_ranks(dir: TempDir) {
        let mut npdt = vec![0u8; 52];
        npdt[46] = 2;
        let mut auto = vec![0u8; 12];
        auto[4] = 1;
        let ranked = |actor: &str, npdt: &[u8]| {
            record(b"NPC_", &[(b"NAME", &z(actor)), (b"RNAM", &z("Nord")), (b"ANAM", &z("Guild")), (b"NPDT", npdt)])
        };
        let records = [
            record(b"RACE", &[(b"NAME", &z("Dark Elf")), (b"FNAM", &z("Dunmer"))]),
            record(b"CLAS", &[(b"NAME", &z("Trader Service")), (b"FNAM", &z("Trader"))]),
            record(
                b"FACT",
                &[
                    (b"NAME", &z("Guild")),
                    (b"FNAM", &z("Fighters Guild")),
                    (b"RNAM", &z("Associate")),
                    (b"RNAM", &z("Apprentice")),
                ],
            ),
            ranked("full", &npdt),
            ranked("auto", &auto),
            record(b"NPC_", &[(b"NAME", &z("free")), (b"RNAM", &z("Nord")), (b"NPDT", &auto)]),
        ];
        let order = read_load_order(&[plugin(&dir.path().join("a.esp"), &records)]).unwrap();
        assert_eq!(order.names.races["dark elf"], "Dunmer");
        assert_eq!(order.names.classes["trader service"], "Trader");
        assert_eq!(order.names.factions["guild"], "Fighters Guild");
        assert_eq!(order.names.ranks["guild"], ["Associate", "Apprentice"]);
        let ranks: Vec<Option<u8>> = ["full", "auto", "free"].iter().map(|a| order.npcs[*a].rank).collect();
        assert_eq!(ranks, [Some(2), Some(1), None]);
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
