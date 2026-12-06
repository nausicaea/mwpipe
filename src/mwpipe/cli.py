"""Command-line interface. For help, run `mwpipe --help` or `docker compose run --rm mwpipe --help`."""

from __future__ import annotations

import argparse
import json
import logging
import os
import sys
from pathlib import Path

from mwpipe import __version__
from mwpipe.nexus import NexusClient, parse_collection_ref
from mwpipe.pipeline import ALL_STEPS, DEFAULT_STEPS, POSTPROCESS_STEPS, Pipeline
from mwpipe.publish import build_collection
from mwpipe.settings import Settings, read_api_key
from mwpipe.util import PipelineError, log


def _steps(text: str) -> list[str]:
    steps = [s.strip() for s in text.split(",") if s.strip()]
    unknown = set(steps) - set(ALL_STEPS)
    if unknown:
        raise argparse.ArgumentTypeError(f"unknown steps: {', '.join(sorted(unknown))}")
    return steps


def _add_install_options(parser: argparse._ActionsContainer) -> None:
    """The options of the install pipeline. `run` and `build-collection --install` use them."""
    parser.add_argument("--clean", action="store_true", help="also run tes3cmd clean on the plugins of the collection")
    parser.add_argument("--check-textures", action="store_true",
                        help="also report textures that meshes use and nothing provides (the textures step)")
    parser.add_argument("--lowercase-dds", action="store_true", help="change *.DDS texture names to lower case")
    parser.add_argument("--sort", choices=["auto", "collection", "plox"], default="auto",
                        help="auto: keep the load order of the collection, and use plox only if the collection "
                             "has no load order or the overrides add plugins; collection: never sort; "
                             "plox: always sort (only this mode applies plox_rules)")
    parser.add_argument("--enlightened-flames", action="store_true",
                        help="do the Lumenaire candle conversion (this needs the Enlightened Flames textures)")
    parser.add_argument("--delta-skip", default="Cell,Dialogue,DialogueInfo",
                        help="record types that delta_plugin does not merge (default: %(default)s)")


def _install_steps(args: argparse.Namespace) -> list[str]:
    """The default steps, with the optional steps that the flags select."""
    return DEFAULT_STEPS + (["clean"] if args.clean else []) + (["textures"] if args.check_textures else [])


def _pipeline_options(args: argparse.Namespace) -> dict:
    """The Pipeline arguments that _add_install_options() sets."""
    return {"lowercase_dds": args.lowercase_dds, "sort_mode": args.sort, "enlightened_flames": args.enlightened_flames,
            "delta_skip": [s for s in args.delta_skip.split(",") if s]}


def build_parser() -> argparse.ArgumentParser:
    """Return the argument parser. It has the sub-commands run, postprocess, dedupe-downloads and build-collection."""
    p = argparse.ArgumentParser(
        prog="mwpipe",
        description="Install a Nexus Mods collection for OpenMW. Then run the post-processing tools.",
        epilog="These environment variables are equivalent to the path flags: OPENMW_DATA_DIR, OPENMW_CONFIG_DIR, "
               "OPENMW_CONFIG, MORROWIND_DATA_FILES, MODS_DIR, DOWNLOADS_DIR, GENERATED_DIR, "
               "MWPIPE_CACHE_DIR, MWPIPE_STATE_DIR, MWPIPE_CONFIG_DIR. "
               "API key: use the Docker secret nexus_api_key, NEXUS_API_KEY_FILE or NEXUS_API_KEY.")
    p.add_argument("--version", action="version", version=f"%(prog)s {__version__}")
    p.add_argument("-v", "--verbose", action="store_true")
    p.add_argument("--dry-run", action="store_true", help="show the changes, but do not write them")
    p.add_argument("--extract-limit", type=float, metavar="GIB",
                   help="maximum extracted size of one archive, in GiB (default: $MWPIPE_EXTRACT_LIMIT or 10)")

    paths = p.add_argument_group("paths (override environment variables)")
    for flag in ("data-dir", "openmw-cfg", "morrowind-data", "mods-dir", "generated-dir",
                 "cache-dir", "state-dir", "config-dir", "downloads-dir"):
        paths.add_argument(f"--{flag}", type=Path, metavar="PATH")

    auth = p.add_argument_group("Nexus authentication (do not give the key itself as an argument)")
    auth.add_argument("--api-key-file", type=Path, metavar="PATH")
    auth.add_argument("--api-key-stdin", action="store_true", help="read the key from the first line of stdin")

    sub = p.add_subparsers(dest="command", required=True)
    run = sub.add_parser("run", help="complete pipeline: fetch, download, install, configure, post-process")
    run.add_argument("collection", nargs="?", default=os.environ.get("MWPIPE_COLLECTION"),
                     help="collection URL, nxm://.../collections/... link, or slug[@revision] "
                          "(default: $MWPIPE_COLLECTION, or the last fetched collection)")
    run.add_argument("--steps", type=_steps, default=None, help=f"comma-separated list of these steps: {','.join(ALL_STEPS)}")
    run.add_argument("--skip", type=_steps, default=[], help="steps to omit")
    run.add_argument("--include-optional", action="store_true", help="install the mods that are marked optional")
    run.add_argument("--allow-missing", action="store_true", help="continue if some archives are missing")
    _add_install_options(run)

    post = sub.add_parser("postprocess", help=f"run only these steps on the existing openmw.cfg: {', '.join(POSTPROCESS_STEPS)}")
    post.add_argument("--sort", choices=["auto", "collection", "plox"], default="auto")
    post.add_argument("--enlightened-flames", action="store_true")

    sub.add_parser("dedupe-downloads", help="remove identical archives from the downloads directory "
                                            "(this command obeys --dry-run)")

    build = sub.add_parser("build-collection", help="change a list of mod URLs into a Nexus collection and upload it",
                           description="Download the mods and sort their plugins with plox. Then upload the "
                                       "result as a draft collection on the account of the API key.")
    build.add_argument("modlist", help="file with one mod URL on each line ('#' starts a comment), or - for stdin")
    build.add_argument("--name", help="collection name, 3 to 36 characters (default: the file name of the mod list)")
    build.add_argument("--summary", default="", help="short summary, maximum 255 characters")
    build.add_argument("--description", default="")
    build.add_argument("--game", help="Nexus game domain (default: the domain in the URLs)")
    build.add_argument("--collection", "--collection-id", dest="collection_id", metavar="COLLECTION",
                       help="add a new revision to this collection and do not create a new collection. Give the numeric "
                            "ID, the slug (qheyjt), the slug and a revision (qheyjt@1) or the collection URL. "
                            "The name comes from that collection, unless you give --name")
    build.add_argument("--no-upload", action="store_true", help="build the files and write them, but do not upload them")
    build.add_argument("--output-dir", type=Path, metavar="PATH",
                       help="output directory for collection.json, the bundle and load-order.txt (default: <state>/builds/<name>/out)")
    build.add_argument("--allow-missing", action="store_true", help="omit the mods that mwpipe cannot resolve")
    build.add_argument("--install", action="store_true",
                       help="do not upload. Install the built collection into your setup (ModData and openmw.cfg) "
                            "with the steps of 'run', to test the mod list. The install options below apply only "
                            "with --install")
    _add_install_options(build.add_argument_group("install options (with --install)"))
    return p


def main(argv: list[str] | None = None) -> int:
    """Run the command in `argv` (default: sys.argv).

    Return the exit code: 0 for success, 1 for a PipelineError, 130 for a keyboard interrupt."""
    args = build_parser().parse_args(argv)
    logging.basicConfig(level=logging.DEBUG if args.verbose else logging.INFO,
                        format="%(levelname).1s %(message)s", stream=sys.stderr)
    try:
        settings = Settings.from_args(args)
        key_holder: dict[str, str] = {}
        if args.api_key_stdin:
            key_holder["key"] = read_api_key(None, from_stdin=True)

        def client() -> NexusClient:
            nexus = NexusClient(key_holder.get("key") or read_api_key(args.api_key_file, False))
            user = nexus.user()
            log.info("Nexus account: %s", user.get("name"))
            return nexus

        if args.command == "postprocess":
            Pipeline(settings, sort_mode=args.sort, enlightened_flames=args.enlightened_flames
                     ).run(POSTPROCESS_STEPS, None)
            return 0

        if args.command == "dedupe-downloads":
            merged = Pipeline(settings).dedupe_downloads()
            log.info("%d duplicate(s) %s", len(merged), "found" if settings.dry_run else "removed")
            return 0

        if args.command == "build-collection":
            if args.modlist == "-" and args.api_key_stdin:
                raise PipelineError("--api-key-stdin and a mod list on stdin both read stdin. Use a key file.")
            text = sys.stdin.read() if args.modlist == "-" else Path(args.modlist).read_text(encoding="utf-8")
            name = args.name
            if not name and not args.collection_id:
                name = "collection" if args.modlist == "-" else Path(args.modlist).stem
            result = build_collection(
                settings, client(), text, name=name, summary=args.summary, description=args.description,
                game=args.game, collection_id=args.collection_id, upload=not args.no_upload,
                output_dir=args.output_dir, allow_missing=args.allow_missing,
                install_steps=[st for st in _install_steps(args) if st != "fetch"] if args.install else None,
                pipeline_options=_pipeline_options(args))
            log.info("%s", json.dumps(result, indent=2))
            return 0

        steps = args.steps or _install_steps(args)
        steps = [s for s in steps if s not in args.skip]
        ref = parse_collection_ref(args.collection) if args.collection else None
        if ref is None and "fetch" in steps:
            steps.remove("fetch")  # reuse the collection fetched last time
        pipeline = Pipeline(
            settings, client_factory=client, include_optional=args.include_optional,
            allow_missing=args.allow_missing, **_pipeline_options(args))
        pipeline.run(steps, ref)
        log.info("done")
        return 0
    except PipelineError as err:
        log.error("%s", err)
        return 1
    except KeyboardInterrupt:
        return 130
