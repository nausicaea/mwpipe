## v1.21.1 (2026-12-25)

### Fix

- make the checks of archives and texts complete (#190)

## v1.21.0 (2026-12-24)

### Feat

- **voices**: make batches of lines, and use flash attention on all backends (#187)

## v1.20.1 (2026-12-23)

### Fix

- correct the script tests on macOS (#171)

## v1.20.0 (2026-12-23)

### Feat

- **voices**: add filters, a random seed and voices forget (#170)
- **voices**: select the voice files that only scripts play in [cloning.references] (#167)
- **voices**: run audio.cpp on a rented GPU behind a small access check (#161)
- **voices**: give an optional TTS server (audio.cpp with OmniVoice) in compose.yaml (#157)

### Fix

- **voices**: add silence at the end of each reference clip (#168)
- **voices**: keep the peak in the MP3 encoding, thus normalize is idempotent (#158)
- **install**: apply the size limit and the containment to all installs (#150)
- **voice-designer**: correct the findings of the JavaScript examination (#148)
- **compose**: pass GOCOVERIFY_ARGS and LUMENAIRE_ARGS into the container (#147)

## v1.19.0 (2026-12-22)

### BREAKING CHANGE

- The reference clip is part of the cache key of a cloned
voice. If voices.toml does not set reference_seconds, the voices step
makes all files of the voice "original" again. Set reference_seconds = 12
to keep the old files. If voices.toml does not set unique_min_seconds,
more characters get a voice of their own; set unique_min_seconds = 10 to
keep the old characters.

### Feat

- **voices**: add the setting language for the TTS server (#129)
- **voices**: add two values for %PCName and correct "a" and "an" (#128)
- **voices**: remove stage directions from the spoken text (#127)
- **voices**: add text overrides in voices.toml (#126)
- **voices**: add the pronunciation dictionary, global and for each speaker (#125)
- **voices**: add the command voices preview (#124)
- **voices**: report the lines whose text a mod changed (#122)
- write the reports on stdout (tables or --json) and the log on stderr (#121)
- **voices**: make reference_seconds = 6 the default (#119)
- **voices**: normalize the peak and encode the MP3 file one time with LAME (#115)

### Fix

- **image**: obey the licences of the contents, and publish their source code (#146)
- limit the size of an API answer, and correct two texts (#134)
- **voices**: give a warning about the files that VoV cannot find (#135)
- **bsa**: limit the length of the file names (#133)

### Refactor

- **voices**: divide read_load_order into one method for each record group (#136)
- **voices**: use an enum for the voice targets (#141)
- **voices**: use named structs, not tuples (#140)
- **voices**: divide pipeline/voices.rs into the step, the generation and the commands (#139)
- **voices**: divide generate.rs into four files (#138)
- remove repeated code for files, paths and settings (#137)
- **report**: give &mut Reports to the steps, without RefCell (#123)

## v1.18.0 (2026-12-18)

### BREAKING CHANGE

- In overrides.json and collection.json, a flag with the text
"false", "no" or another text that does not mean yes is now false. A list or
an object is now false.
- The first run after the update installs all mods again and
calculates the MD5 values of the archives again. Keys in overrides.json of
the form "<modId>-None" must change to "<modId>".

### Refactor

- use Rust rules for flags, texts, file stems and extensions (#98)
- use the formats of Rust in place of the Python formats (#97)

## v1.17.0 (2026-12-18)

### Feat

- **voices**: remove all LocalAI voice profiles with 'voices purge-profiles' (#96)

## v1.16.3 (2026-12-18)

### Fix

- **voices**: stop at a write error before the long run; add mwpipe.sh --detach (#95)

## v1.16.2 (2026-12-17)

### Fix

- **voices**: make the lines in groups when LocalAI allows no more voice profiles (#94)

## v1.16.1 (2026-12-17)

### Fix

- **scripts**: send a User-Agent from runpod-localai.py, and log the answers while it waits (#93)

## v1.16.0 (2026-12-17)

### Feat

- **localai**: pin the OmniVoice model and its backend in the LocalAI image (#91)

## v1.15.0 (2026-12-17)

### Feat

- **voices**: send a line again after a broken connection or a proxy error (#90)
- **scripts**: make a LocalAI pod on RunPod with runpod-localai.py, and write the host scripts in Python (#89)

### Fix

- **compose**: update the OCI image to v1.15.0

## v1.14.0 (2026-12-17)

### Feat

- **voices**: select the sources of the lines with plugins in [lines] (#88)

### Fix

- **compose**: update the OCI image to v1.14.0
- **docker**: show why LocalAI refuses the admin account in localai-guard.sh (#86)

## v1.13.0 (2026-12-17)

### Feat

- **docker**: add a LocalAI image that makes the admin account before it accepts connections (#85)

### Fix

- **compose**: bump the OCI version to v1.13.0

## v1.12.0 (2026-12-16)

### Feat

- **voices**: effect presets for creature voices in the voice designer (#84)
- **modlist**: add Kezyma's VoV scripts to Fetcher's Almanac (#81)

### Fix

- **compose**: update the OCI image to v1.12.0
- **voices**: voice designer fixes and Qwen3-TTS VoiceDesign as the default design model (#83)
- **voices**: send the voice description of audio.cpp models in params.instruct (#82)

## v1.11.0 (2026-12-15)

### Feat

- **voices**: designed voices for races and characters without voice files (#80)
- **voices**: the voice "skip", and keys for a race without a sex (#79)

### Fix

- **compose**: update the OCI image to v1.11.0

## v1.10.0 (2026-12-14)

### Feat

- **voices**: one data directory per source plugin, and a time and cost estimate (#78)

### Fix

- **compose**: update the OCI image to v1.10.0

## v1.9.0 (2026-12-14)

### BREAKING CHANGE

- remove the docker-compose service `localai` and the profile `tts`

### Feat

- **voices**: show the files to make in a dry run; short help layout for all commands (#77)

### Fix

- **compose**: remove the obsolete LocalAI testing service
- **compose**: update the OCI image to v1.9.0

## v1.8.0 (2026-12-13)

### BREAKING CHANGE

- remove support for the environment variable MWPIPE_IMAGE
- don't force-build the OCI image when the MWPIPE_IMAGE variable is not present

### Fix

- add more predictable OCI image pull behaviour (#74)

### Refactor

- split the large files and the complex functions by subject (#73)

## v1.7.1 (2026-12-11)

### Fix

- remove references to a hostname and replace them with a more descriptive name

## v1.7.0 (2026-12-10)

### Feat

- **cli**: make the voices step a command of its own (#70)
- **voices**: share the voice lines between more TTS servers (#69)
- **voices**: hand-picked reference clips, OmniVoice HQ and 12 s clips by default (#68)
- **voices**: make a short first run with the default settings (#67)
- **voices**: export and import the generated voices (#66)

## v1.6.1 (2026-12-09)

### Refactor

- split long functions and share the game path normalisation (#65)

## v1.6.0 (2026-12-09)

### Feat

- **voices**: add an optional step that makes Voices of Vvardenfell files (#36)
- **plox**: add --log-level warn flag to plox sort command (#63)
- **plox**: sort with mlox rules pinned to a commit (#62)

### Fix

- **tools**: stop plugin names from becoming tes3cmd options or patterns (#61)
- path checks, download limits and URL redaction from the security audit (#58)

## v1.5.1 (2026-12-08)

### Fix

- **docker**: use the official 7-Zip, which can extract RAR archives (#49)
- **install**: keep a picked data folder inside the archive (#45)
- **modlist**: replace the solstheim patch in distant seafloor with the correct version

### Refactor

- **nexus**: add the newtypes ModId and FileId (#56)
- **util**: split util.rs into one file for each concern (#55)
- **publish**: install a built collection without a Pipeline (#54)
- **pipeline**: split Pipeline into Workspace and DownloadCache (#53)
- **nexus**: remove the circular dependency on publish, and add ADR 0009 (#52)
- move the CLI into the binary and remove the library crate (#51)
- idiomatic Rust (lib crate, env_logger, thiserror, typed enums and paths, module folders) (#42)
- use typed serde structs in place of serde_json::Value (#41)
- rewrite mwpipe in Rust (#40)

## v1.5.0 (2026-12-06)

### Feat

- **modlist**: add Mutiny - Alternate Start to Fetcher's Almanac
- **modlist**: add groundcover plugins to Fetcher's Almanac
- **modlist**: add Solstheim - Tomb of the Snow Prince to Fetcher's Almanac
- **configure**: detect groundcover plugins and put them on groundcover= lines (#37)
- **modlist**: add Dynamic Actors to Fetcher's Almanac
- **modlist**: add Waters of Morrowind to Fetcher's Almanac
- **modlist**: add AATL_Data to Fetcher's Almanac
- **build-collection**: add --install to test a mod list in the real setup without an upload (#35)
- **build-collection**: find the collection to update by slug or URL (#34)

## v1.4.0 (2026-12-01)

### Feat

- **modlists**: rename red-dead-nwah to fetcher-s-almanac and add the Mournhold Undercity mod
- **docker**: sign release images with cosign (#30)
- **docker**: add OCI image labels to Docker builds (#28)
- **modlist**: rework the disposition and persuasion system (#24)
- **cli**: make the texture presence check opt-in via --check-textures (#21)
- add mod lists (#18)
- **build-collection**: pick data folders and FOMOD options with '+' lines (#6)
- add file selection hints when resolving mods without explicit file_id (#12)
- prune non-plugin files from build collections (#14)
- report textures that meshes use but no mod or BSA provides (#9)
- add support for plox order rules in mod lists (#4)

### Fix

- **openmw-cfg**: replace the ?userdata? path token for the tools (#32)
- **docker**: use container root with a rootless runtime (#31)
- **docker**: OCI version label from git describe; v prefix for release tags (#29)
- **security**: contain untrusted paths, limit extraction size, pin tool builds (#25)
- **overrides**: empty the overrides file again (#17)
- lowercase only the .dds extension and never overwrite a file (#8)
- give build-collection its own ModData instead of the real one (#13)
- download the collection archive on every run (#11)
- normalise leading slashes, trailing dots and absolute paths in the texture scan (#10)
- **overrides**: specify a load order rule for distant sea floor
- **overrides**: select the correct mod variants
- skip plugins with missing masters and Lua plugins in tes3cmd clean (#3)

### Refactor

- name the ModData subdirectory after the collection name instead of its Nexus slug (#2)

## 1.1.0 (2026-11-20)

### Feat

- **build-collection**: convert mod list to Nexus collection
- initial commit

### Fix

- **collection**: take the collection name from --collection-id; fix name clobbered by disabled plugins
- **download**: reuse downloaded archives across collections and merge duplicates
- **config**: restore file-based configs and let mod lists disable either/or plugins
- **docker-compose**: remove the unsupported mode parameter from the config entries
- **nexus**: percent-encode CDN download URLs and report download failures cleanly

### Refactor

- **config**: inline the config files for overrides and lumenaire into the docker compose file
- **state**: use named volumes for cache and state, compose configs for settings
- **state**: separate mwpipe's cache, state and config from OpenMW's data directory
