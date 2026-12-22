//! The speakers of a target directory. VoV looks for the files of a line in `creature`, `creature/<actor>` or
//! `<race>/<sex>/...` below Sound/Vo/AIV. The directory stays a `Dir` in the plan and in the files on the disk:
//! `Target` is only its meaning.

use super::Dir;
use super::cloning::group_name;

/// The directory of the creatures, and the entry for all creatures in `[voices]`.
pub const CREATURE: &str = "creature";

/// The speakers of a target directory (the parts below Sound/Vo/AIV, without the file name).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Target<'a> {
    /// All creatures, or the creature with this actor ID.
    Creature(Option<&'a String>),
    /// The NPCs of a race and sex.
    Npc {
        race: &'a String,
        sex: &'a String,
        /// The actor ID of an actor directory, or the faction of a faction directory. A rank directory of the
        /// player has more parts after this one.
        owner: Option<&'a String>,
    },
}

impl<'a> Target<'a> {
    /// The speakers of a directory. None if VoV does not look for files in it.
    pub fn of(dir: &'a [String]) -> Option<Target<'a>> {
        match dir {
            [first, rest @ ..] if first == CREATURE => Some(Target::Creature(rest.first())),
            [race, sex, rest @ ..] => Some(Target::Npc { race, sex, owner: rest.first() }),
            _ => None,
        }
    }

    /// The part of the directory that can be an actor ID.
    pub fn actor(&self) -> Option<&'a String> {
        match *self {
            Target::Creature(actor) => actor,
            Target::Npc { owner, .. } => owner,
        }
    }

    /// The entry in `[voices]` for the group of the speakers: "creature" or "race/sex".
    pub fn group(&self) -> String {
        match self {
            Target::Creature(_) => CREATURE.to_string(),
            Target::Npc { race, sex, .. } => group_name(race, sex),
        }
    }
}

/// The directory of a creature.
pub fn creature_dir(actor: &str) -> Dir {
    vec![CREATURE.to_string(), actor.to_string()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case::all_creatures("creature", Some(("creature", None)))]
    #[case::creature("creature/mudcrab", Some(("creature", Some("mudcrab"))))]
    #[case::group("nord/m", Some(("nord/m", None)))]
    #[case::actor("nord/m/fargoth", Some(("nord/m", Some("fargoth"))))]
    #[case::rank("nord/m/fargoth/hlaalu/1", Some(("nord/m", Some("fargoth"))))]
    #[case::other("nord", None)]
    fn a_directory_has_a_group_and_an_actor(#[case] path: &str, #[case] expected: Option<(&str, Option<&str>)>) {
        let dir: Dir = path.split('/').map(String::from).collect();
        let found = Target::of(&dir).map(|t| (t.group(), t.actor().cloned()));
        assert_eq!(found, expected.map(|(group, actor)| (group.to_string(), actor.map(String::from))));
    }
}
