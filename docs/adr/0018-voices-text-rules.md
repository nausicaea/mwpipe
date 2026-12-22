# ADR-0018: Prepare the spoken text with rules in voices.toml, and put the result in the cache key

- Status: Accepted
- Date: 2026-12-19

## Context

`src/voices/text.rs` prepares the text that the TTS service gets: it removes `@` and `#`, removes `%PCName`,
and replaces or removes the other macros. The cache key is the hash of the model, the voice and this prepared
text. The comparison with MVG (see [the research note](../design/morrowind-voice-generator.md)) found more rules
that make the speech better: a pronunciation dictionary, rules for each voice, the removal of stage directions,
a value for `%Global`, two forms of `%PCName`, the correction of "a" and "an", and text overrides.

MVG keeps the dictionary out of its cache key. Thus a change of the dictionary does not make the files again,
and the user must remove them by hand. ADR-0017 decides to implement these rules.

## Options

1. Keep the new rules out of the cache key, as MVG does.
2. Apply the new rules before the cache key, thus the key uses the text that the TTS service gets.

## Decision

We use option 2. A change of a rule changes the key only of the lines whose spoken text changes. Thus the next
run makes only these lines again, and the other lines stay in the cache. The subtitle in the game does not
change, because the step changes no plugin.

The step applies the rules in this order:

1. **Text overrides** (`[overrides]`): an original text → the text to speak. The key is the full text of the line
   as the plugin gives it. An empty value makes no file for the line. The log names each override that matches no
   line, for example after a mod changed the text.
2. **Markup and stage directions**: remove `@` and `#`, and remove each balanced span `(...)`, `[...]`, `*...*`,
   `<...>` and `{...}` with its text. An unbalanced character stays. A line that becomes empty, or that has no
   letter, gets no file.
3. **Macros** (`[macros]`), as now, with these additions:
   - `"%PCName,"` gives the form of address: the value for a name next to a comma ("Greetings, %PCName." →
     "Greetings, friend."). `"%PCName"` gives the value for a name in a sentence ("like %PCName helped me" →
     "like you helped me"). Without a value, the step removes the name, as now. If the name is between two
     commas, the step removes both commas ("You, %PCName, are" → "You are"), except after an
     interjection ("Ah, %PCName, it is you." → "Ah, it is you.") or a subordinate clause ("If you go, %PCName, you
     will die." → "If you go, you will die."). There, one comma stays.
   - No rule for `%Global`. The spike of ADR-0017 found only one macro that names a global variable
     (`%CrimeGoldTurnIn`, in 8 lines), and `[macros]` gives it a value already. The value of a global variable
     changes during the game, thus no fixed text can say it.
4. **"a" and "an"**: after a replacement, the step corrects the article before the new word ("A %PCRace" →
   "An outlander"). The first letter of the word decides, with a list of exceptions for the sound ("a union", "an
   honest"). If the new word has an article of its own, the article of the text goes.
5. **Pronunciation dictionary** (`[pronunciation.global]`): a word or a group of words → its spelling for the
   TTS service. The spelling is normal English text that the model reads aloud, for example `"Seyda Neen" =
   "Sayda Neen"`. It is not IPA: the request has only text, and the models of the guide are not known to
   read phonetic symbols as sounds. Do not use hyphens in a spelling, because a model can read a hyphen as a
   word break. The match is case-insensitive and for whole words only. A longer entry has priority over a
   shorter entry ("Dagoth Ur" before "Dagoth"), thus the order of the entries in the file is not important.
6. **Rules for each speaker** (`[pronunciation."<speaker>"]`, for example `[pronunciation."dark elf/m"]`): the same
   format. `<speaker>` is a key as in `[voices]` and `[actors]`: a race, `race/sex`, `creature` or an actor ID. It is
   never the name of a voice, thus the rules stay valid when the voice of a race changes. For the same words, the
   most specific entry applies: the actor, then `race/sex`, then the race (or `creature`), then `global`. The table
   of an actor applies only if the actor has files of its own.

The rules that are true only for English (the comma after a removed name, "a" and "an", the default words of
`[macros]`) are in `src/voices/english.rs`. The other rules do not depend on the language.

The example `voices.toml` has an empty `[pronunciation.global]` table with an example in a comment. mwpipe copies
no dictionary from another project.

## Consequences

- Good: A change of a rule makes again only the lines that it changes. The user does not remove files by hand.
- Good: The rules are text in `voices.toml`: `git diff` shows each change.
- Bad: A change of a common rule (for example the spelling of "Vivec") makes many lines again. A dry run shows the
  number of texts first.
- Bad (small): The rules for each speaker make the prepared text depend on the speaker. The step applies them to
  each job, not one time for each text. This is only text work in memory. If two speakers have the same voice but
  different spellings for a line, the step makes two texts instead of one.
- Bad: The removal of stage directions and the correction of "a" and "an" change some current texts with no
  setting. The first run after the update makes these lines again.
