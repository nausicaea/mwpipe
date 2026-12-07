# ADR 0003: Do not use umo

## Status

Accepted. Date: 2026-12-07.

## Context

umo is the automatic mod list installer of Modding-OpenMW.com. The maintainer used umo before mwpipe and
found these problems:

1. **The `nxm://` handler.** `umo setup` registers umo as the handler for `nxm://` and `momw://` links. On
   macOS, terminal programs cannot handle a protocol, so umo needs a separate `umo.app`. This gives a bad user
   experience. (With Nexus Premium, umo does not use the handler for downloads. But the setup still installs
   it.)
2. **A fragile installation.** The installation of umo and its tools pack broke easily on the maintainer's
   computers.
3. **A format that only Modding-OpenMW.com uses.** umo moves the mod lists away from Nexus Mods into a format
   of the Modding-OpenMW.com website. It is hard to extend and change these lists, and you cannot share the
   result as a Nexus collection.
4. **Customisation.** The customisation options of umo were difficult to use.

## Decision

Do not use umo, and do not copy its design:

- mwpipe registers no protocol handler. It takes a URL or an `nxm://` link as an argument.
- mwpipe needs only Docker on the host.
- mwpipe uses Nexus collections and plain-text mod lists (`modlists/`), which git can compare.
- mwpipe uses `config/overrides.json` and the lines of a mod list for customisation.

## Consequences

- The mod lists of Modding-OpenMW.com are maintained by a community, not by one person. mwpipe does not get
  this benefit directly. To get it, mwpipe can import these lists into its own format.
