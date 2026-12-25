# Security policy

## Report a vulnerability

Do not open a public issue for a vulnerability.
Use the "Report a vulnerability" function of GitHub (private vulnerability reporting).
We reply in 7 days.

## Supported versions

Only the latest release gets security fixes.

## Recommendations for users

1. Keep the API key in `secrets/nexus_api_key` with mode `0600`, or let mwpipe prompt for it.
2. Do not put the key into `.env` or into the shell history.
3. Use a release image and [verify it](#verify-a-release-image).
4. Update mwpipe regularly.

## Security design

mwpipe downloads and extracts files from the internet, and it keeps a Nexus API key. These are the controls.

### Keys and network

- A key comes from a file, a Docker secret, an environment variable, stdin or a prompt (see
  [Settings and keys](docs/user-guide.md#settings-and-keys)). No flag accepts a key.
- mwpipe sends the Nexus key only to `api.nexusmods.com`. It sends a TTS key only to its server in `voices.toml`: a key
  with a name (`name=key`) to the server with that name, and a key without a name to the first server.
- mwpipe follows a redirect only to HTTPS. It does not send a key again after a redirect to a different host.
- Error messages and log messages do not show the query of a URL, because the query can contain a token.
- TLS uses rustls with aws-lc-rs and the certificate verifier of the platform. The key exchange prefers the
  post-quantum hybrid X25519MLKEM768.

### Downloads and archives

- Archives, `collection.json` and FOMOD files are not trusted. mwpipe removes symlinks. It sets the permissions of all
  files and folders before it examines them. The install stops if an archive has a hard link or a special file (for
  example, a named pipe), or if mwpipe cannot read a folder.
- The install stops if one of these paths tries to leave its folder: an archive entry, a FOMOD source or destination, a
  replicate-mode path, a bundled file name, or a data folder of a mod (`+` lines and the `mwpipe` key of
  `collection.json`).
- mwpipe verifies each download by MD5 when the collection gives one.
- An archive or a FOMOD install can have a maximum of 1 000 000 files and folders.
- The extracted size of one archive, a FOMOD or replicate-mode install and the size of one download have a limit
  (10 GiB by default, `--extract-limit`). A download stops when it gets no data for 120 seconds.
- mwpipe refuses a FOMOD file whose XML has more than 100 levels, because it could use all of the stack.
- The image has the official 7-Zip. Outside Docker, mwpipe does not use p7zip, because p7zip can write through a
  symlink in an archive. It uses bsdtar instead.
- An answer of the Nexus or LocalAI API has a limit of 64 MiB.
- mwpipe ignores a BSA with an incorrect table or a file name of more than 260 bytes, and gives a warning. The names in a
  damaged BSA can overlap and use all the memory. mwpipe also removes such a BSA from `openmw.cfg`, because the tools and
  OpenMW read the archives in it. mwpipe does not examine the archive formats of newer games.
- A download or a bundled file does not replace a different file with the same name in the downloads folder.
- The log, the error messages, the questions and the tables show control characters as escapes (for example `\u{1b}`).
  Thus a name in a collection or a plugin cannot change the text on the terminal.
- mwpipe does not write a file name with a line break into `openmw.cfg`.
- tes3cmd (`--clean`) gets each plugin name after `--`, so a name that starts with `-` is not an option. mwpipe does not
  clean a plugin with `*` or `?` in its name, because tes3cmd reads such a name as a pattern.

### Voices step

- The step keeps each output file inside `GeneratedVoices/`, also for IDs from plugins. The names of the reference
  files have only letters, digits, `_` and `-`.
- The voice `original` gives clips of the game voices to the TTS service only with `VOICE_CLONING_CONSENT=yes`.
- mwpipe reads at most 64 MiB for one file of a BSA, and decodes at most 120 s of one clip.
- `voices preview` escapes the texts and names from plugins in its `index.html`. Its file names have only ASCII
  letters, digits, `-` and `_`. It removes files only from a folder that has a page of `voices preview`.
- The optional TTS server of `compose.yaml` has no key, and it cannot use one. Thus `compose.yaml` does not publish its
  port. The other containers of the project, and programs on a Linux host, can reach it. The images are pinned by
  digest, and `docker/tts/start.sh` starts the server only if the model has the pinned SHA-256.
- On a rented GPU, `docker/tts/gate.py` is the only program that accepts requests for audio.cpp from the network. It needs
  a random key for each request and permits only four routes ([ADR-0024](docs/adr/0024-audio-cpp-on-a-rented-gpu.md)).
- `scripts/voice-designer.html` puts names, texts and server answers into the page only as text. Its Content Security
  Policy permits no file from the network. The page sends its token only to the server that the user enters, and
  removes a used token if the user enters a different server. The browser keeps the token only if the user selects this.

### Container and image

- The container runs as your user. With rootful Docker, `mwpipe.sh` uses your UID and GID. With rootless Docker or
  rootless Podman, it uses container UID 0, because that UID is your host user (all other container UIDs are
  subordinate IDs from `/etc/subuid`).
- The root filesystem is read-only. The container has no capabilities, and `no-new-privileges` is set. Only the mounted
  folders are writable.
- The `Dockerfile` pins each tool by git commit or by SHA-256. CI runs `cargo audit`.

## Verify a release image

The release images (`ghcr.io/nausicaea/mwpipe:X.Y.Z`) are signed with [cosign](https://github.com/sigstore/cosign)
(keyless) and have a provenance attestation. The source images (`X.Y.Z-source`) have the same. The images of `main` have only the attestation.

To verify the signature:

```sh
cosign verify ghcr.io/nausicaea/mwpipe:X.Y.Z \
  --certificate-identity https://github.com/nausicaea/mwpipe/.github/workflows/docker.yml@refs/tags/vX.Y.Z \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

To verify the provenance attestation:

```sh
gh attestation verify oci://ghcr.io/nausicaea/mwpipe:X.Y.Z --repo nausicaea/mwpipe
```
