# Security policy

## Report a vulnerability

Do not open a public issue for a vulnerability.
Use the "Report a vulnerability" function of GitHub (private vulnerability reporting).
We reply in 7 days.

## Supported versions

Only the latest release gets security fixes.

## Security design

mwpipe downloads and extracts files from the internet, and it keeps a Nexus API key. [README.md](README.md),
"Input and secrets", gives the controls for the keys, the archives, the downloads and the container. These
controls are not in the README:

- With more TTS servers (`[[tts.servers]]`), each key has the name of one server (`name=key`), and mwpipe
  sends it only to that server. A key without a name goes only to the first server.
- The voices step keeps each output file inside `GeneratedVoices/`, also for IDs from plugins. The names of
  the reference files have only letters, digits, `_` and `-`.
- mwpipe reads at most 64 MiB for one file of a BSA, and decodes at most 120 s of one clip.
- TLS uses rustls with aws-lc-rs and the certificate verifier of the platform. The key exchange prefers the
  post-quantum hybrid X25519MLKEM768.
- CI runs `cargo audit`. Release images are signed and have a provenance attestation (README.md, "Releases").

## Recommendations for users

1. Keep the API key in `secrets/nexus_api_key` with mode `0600`, or let mwpipe prompt for it.
2. Do not put the key into `.env` or into the shell history.
3. Use a release image and verify its signature (see [README.md](README.md), "Releases").
4. Update mwpipe regularly.
