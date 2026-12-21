# Security policy

## Report a vulnerability

Do not open a public issue for a vulnerability.
Use the "Report a vulnerability" function of GitHub (private vulnerability reporting).
We reply in 7 days.

## Supported versions

Only the latest release gets security fixes.

## Security design

mwpipe downloads and extracts files from the internet, and it keeps a Nexus API key. A summary of the
controls (the details are in [README.md](README.md), "Input and secrets"):

- The API key comes from a file, a Docker secret, an environment variable, stdin or a prompt. No flag
  accepts the key. mwpipe sends the key only to `api.nexusmods.com`. It does not send the key again after a
  redirect to a different host, and it follows redirects only to HTTPS.
- The optional key of a TTS service (voices step) comes from `TTS_API_KEY_FILE`, the Docker secret `tts_api_key`
  or `TTS_API_KEY`, never from `voices.toml` or a flag. mwpipe sends it only to the configured endpoint, and not again after a redirect to
  a different host. With more servers (`[[tts.servers]]`), each key has the name of one server (`name=key`),
  and mwpipe sends it only to that server. A key without a name goes only to the first server. The step keeps each output file inside `GeneratedVoices/`, also for IDs from plugins.
- `voices preview` escapes the texts and names from plugins in its `index.html`. Its file names have only ASCII
  letters, digits, `-` and `_`. It removes files only from a folder that has a page of `voices preview`.
- The voice `original` gives clips of the game voices to the TTS service only with `VOICE_CLONING_CONSENT=yes`.
  The names of the reference files have only letters, digits, `_` and `-`, also for IDs from plugins. mwpipe
  reads at most 64 MiB for one file of a BSA, and decodes at most 120 s of one clip.
- TLS uses rustls with aws-lc-rs and the certificate verifier of the platform. The key exchange prefers the
  post-quantum hybrid X25519MLKEM768.
- Archives, `collection.json` and FOMOD files are not trusted. mwpipe removes symlinks. The install stops if
  an archive entry, a FOMOD path, a replicate-mode path, a bundled file name or a data folder of a mod tries
  to leave its folder.
- The extracted size of one archive has a limit (10 GiB by default, `--extract-limit`). The same limit
  applies to the size of one download. A download stops when it gets no data for 120 seconds.
- Error messages do not show the query of a URL (it can contain a token).
- mwpipe verifies each download by MD5 when the collection gives one.
- mwpipe does not write a file name with a line break into `openmw.cfg`.
- Outside Docker, mwpipe does not use p7zip, because p7zip can write through a symlink in an archive.
- The container runs as the user, with a read-only root filesystem, no capabilities and
  `no-new-privileges`. Only the mounted folders are writable.
- The `Dockerfile` pins each tool by git commit or by SHA-256. CI runs `cargo audit`.
- Release images are signed with cosign (keyless) and have a provenance attestation (see README.md, "Releases").

## Recommendations for users

1. Keep the API key in `secrets/nexus_api_key` with mode `0600`, or let mwpipe prompt for it.
2. Do not put the key into `.env` or into the shell history.
3. Use a release image and verify its signature (see [README.md](README.md), "Releases").
4. Update mwpipe regularly.
