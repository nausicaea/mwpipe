# Writing rules (ASD-STE100)

We write all documentation in ASD-STE100 Simplified Technical English.
These are the most important rules for this project.

## Words

1. Use the approved words of the STE dictionary when possible.
2. Use one word for one meaning. For example, always use "collection", not "modpack" or "mod set".
3. Use technical names (for example "OpenMW", "FOMOD", "delta_plugin") without change.
4. Do not use phrasal verbs ("set up" → "prepare", "find out" → "examine").

## Sentences

1. Write a maximum of 20 words in a procedural sentence.
2. Write a maximum of 25 words in a descriptive sentence.
3. Use the active voice.
4. Write one instruction in each sentence.
5. Use the imperative in procedures ("Run the pipeline.").
6. Put a warning or a caution before the related instruction.

## Paragraphs and procedures

1. Write one topic in each paragraph.
2. Write a maximum of 6 sentences in a paragraph.
3. Number the steps of a procedure.
4. Start the title of a procedure with "Procedure:".

## Terms of this project

| Term | Meaning |
| --- | --- |
| Collection | A Nexus Mods collection: a list of mods with versions and install choices. |
| Revision | One published version of a collection. |
| Mod list | A text file in `modlists/` that `build-collection` makes into a collection. |
| Data folder | A folder of a mod that OpenMW reads (a `data=` line in `openmw.cfg`). |
| Plugin | An `.esm`, `.esp` or `.omwaddon` file (a `content=` line in `openmw.cfg`). |
| Load order | The order of the plugins in `openmw.cfg`. |
