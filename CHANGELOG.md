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
