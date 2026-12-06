"""Change a mod list to a Nexus collection.

  resolve   change each Nexus URL to a mod name, version and file ID (v3 API); other HTTPS URLs stay "direct"
  download  every archive into the downloads cache (the cache uses the MD5, so a new run is fast)
  install   into a scratch openmw.cfg in the build directory (not into your real openmw.cfg)
  sort      plox sorts the plugins. The result is the load order of the collection
  bundle    collection.json (with the load order) in an archive
  upload    upload session, finalise, then create the collection (or a new revision of a collection)
  install   (--install, in place of upload) the steps of `mwpipe run` on collection.json, into the real setup

The code creates the collection as a draft revision. The order of the mods in the list is the
data directory order. Later entries override earlier entries (OpenMW data= semantics).
"""

from __future__ import annotations

import dataclasses
import shutil
import subprocess
import urllib.parse
import zipfile
from dataclasses import dataclass
from pathlib import Path

from mwpipe.modlist import ModEntry, Pick, parse_mod_list
from mwpipe.nexus import NexusClient, download, filename_from_url, parse_collection_ref
from mwpipe.pipeline import BASE_MASTERS, Pipeline, _plugins_by_name, collection_dir_name
from mwpipe.settings import Settings
from mwpipe.util import PipelineError, load_json, log, save_json

COLLECTION_SCHEMA_VORTEX = 1  # GraphQL docs: 1 = Vortex, 2 = Wabbajack
DEFAULT_GAME = "morrowind"
NAME_LIMITS = (3, 36)         # enforced by the v3 spec
SUMMARY_LIMIT = 255
GENERIC_SEGMENTS = {"download", "raw", "-", ""}
MAGIC_SUFFIX = ((b"PK\x03\x04", ".zip"), (b"7z\xbc\xaf\x27\x1c", ".7z"), (b"Rar!", ".rar"))


@dataclass
class ListedMod:
    """A mod of a mod list after resolution: the list entry with the name, version, file ID and archive."""
    entry: ModEntry
    name: str
    version: str
    author: str | None = None
    adult: bool = False
    file_id: int | None = None
    size: int | None = None
    archive: Path | None = None
    md5: str | None = None
    data: list[str] = dataclasses.field(default_factory=list)   # archive folders picked by "+ url | folder" lines
    fomod: list[tuple] = dataclasses.field(default_factory=list)  # (step, group, option) from "+ url | a > b > c"

    @property
    def choices(self) -> dict | None:
        """The picks in the Vortex collection.json format (names only; the code does not know the Vortex option index)."""
        steps: dict[str, dict[str, list]] = {}
        for step, group, option in self.fomod:
            steps.setdefault(step, {}).setdefault(group, []).append({"name": option})
        if not steps:
            return None
        return {"type": "fomod", "options": [
            {"name": step, "groups": [{"name": group, "choices": options} for group, options in groups.items()]}
            for step, groups in steps.items()]}

    @property
    def override_key(self) -> str:
        """The key that collection.Mod uses to find the overrides of this mod."""
        return f"{self.entry.mod_id}-{self.file_id}" if self.entry.is_nexus else self.name

    @property
    def cache_key(self) -> str:
        e = self.entry
        return f"{e.game}/{e.mod_id}/{self.file_id}" if e.is_nexus else e.url


# -- resolving and downloading ---------------------------------------------------------------------
def direct_name(url: str) -> str:
    """A readable name for a URL that is not Nexus: the project in a GitLab or GitHub path, or else the file stem."""
    parts = urllib.parse.urlsplit(url)
    segments = [urllib.parse.unquote(s) for s in parts.path.split("/") if s]
    if "-" in segments and segments.index("-") > 0:
        return segments[segments.index("-") - 1]
    if segments and segments[-1] not in GENERIC_SEGMENTS:
        return Path(segments[-1]).stem
    return parts.hostname or "download"


def _file_choices_hint(client: NexusClient, entry: ModEntry, mod_name: str, picked: int) -> None:
    """Write a hint if a line has no file_id, the code used the primary file, and the mod has other current files."""
    files = [f for f in client.mod_files(entry.game, entry.mod_id)
             if f.get("category_name") in ("MAIN", "OPTIONAL") and f.get("file_id") is not None]
    if len(files) < 2:
        return
    names = [f.get("name") or f.get("file_name") or "file" for f in files]

    def label(f: dict) -> str:  # files sharing a display name are told apart by their file name or version
        name = f.get("name") or f.get("file_name") or "file"
        if names.count(name) > 1:
            extra = f.get("file_name") or f.get("version")
            if extra and extra != name:
                name = f"{name} [{extra}]"
        return f"{name} ({f['file_id']})"

    primary = next((label(f) for f in files if f["file_id"] == picked), str(picked))
    shown = ", ".join(label(f) for f in files[:6]) + (f", and {len(files) - 6} more" if len(files) > 6 else "")
    log.info("%s (mod %d): no file_id given, using the primary file %s; the mod offers %d files: %s. "
             "Add ?file_id=N to select one or more files.", mod_name, entry.mod_id, primary, len(files), shown)


def resolve(client: NexusClient, entries: list[ModEntry], allow_missing: bool) -> list[ListedMod]:
    mods: list[ListedMod] = []
    problems: list[str] = []
    for entry in entries:
        if not entry.is_nexus:
            mods.append(ListedMod(entry, direct_name(entry.url), "unknown"))
            continue
        try:
            page = client.mod(entry.game, entry.mod_id)
            file_id = entry.file_id
            if file_id is None:
                main = page.get("main_file_version")
                if not main:
                    raise PipelineError("it has no main file that you can download (no file passed the security scan)")
                file_id = int(main["game_scoped_id"])
                _file_choices_hint(client, entry, page["name"], file_id)
            version = client.file_version(entry.game, file_id)
            mods.append(ListedMod(entry, page["name"], version.get("version") or page.get("version") or "unknown",
                                  page.get("author"), bool(page.get("adult_content")), file_id,
                                  version.get("size_in_bytes")))
            log.info("resolved %s %s (file %d)", page["name"], mods[-1].version, file_id)
        except PipelineError as err:  # includes ApiError (404, 403, 451 for adult mods, ...)
            problems.append(f"- {entry.url}: {err}")
    if problems:
        report = "Could not resolve:\n" + "\n".join(problems)
        if not allow_missing:
            raise PipelineError(report + "\nCorrect the list, or use --allow-missing to omit these mods.")
        log.warning("%s\nleaving them out", report)
    return mods


def _sniff_suffix(path: Path) -> Path:
    """Direct downloads often end in '/download'. Give the archive its real name."""
    head = path.read_bytes()[:8] if path.stat().st_size else b""
    for magic, suffix in MAGIC_SUFFIX:
        if head.startswith(magic):
            return path.rename(path.with_name(path.name + suffix))
    return path


def _existing(downloads: Path, names: list[str], size: int | None) -> Path | None:
    """The first of `names` that is in the downloads directory already (with the correct size, if the size is known)."""
    for name in names:
        path = downloads / name
        if path.is_file() and (size is None or path.stat().st_size == size):
            return path
    return None


def _direct_candidates(downloads: Path, stem: str) -> list[str]:
    """Earlier downloads of a direct URL: '<stem>' or '<stem>.<suffix>' (the code finds the suffix later)."""
    if not downloads.is_dir():
        return []
    return sorted(f.name for f in downloads.iterdir()
                  if f.is_file() and f.suffix != ".part" and (f.name == stem or f.name.startswith(stem + ".")))


def fetch_archives(pipe: Pipeline, client: NexusClient, mods: list[ListedMod], index_file: Path,
                   legacy_index: Path | None = None) -> None:
    """Set `archive` and `md5` for every mod. Download only the files that are not in the downloads cache.

    The index (mod to file) is in the cache directory. All collections use it. If the index is
    missing or old, the code adopts the files in the downloads directory by name and size. If a new
    download is identical to an existing file, the code merges it into that file.
    """
    index = {**(load_json(legacy_index, {}) if legacy_index else {}), **load_json(index_file, {})}
    downloads = pipe.s.downloads_dir
    for mod in mods:
        record = index.get(mod.cache_key)
        if record and (path := downloads / record["file"]).is_file():
            digest = pipe._md5(path)
            if digest == record["md5"]:
                mod.archive, mod.md5 = path, digest
                continue
        e = mod.entry
        if e.is_nexus:
            client.require_premium()
            url = client.file_url(e.game, e.mod_id, mod.file_id)
            name = filename_from_url(url, f"{e.mod_id}-{mod.file_id}.archive")
            prefixed = f"{e.mod_id}-{mod.file_id}-{name}"  # older versions renamed on a name clash
            found = _existing(downloads, [name, prefixed], mod.size)
            if found:
                log.info("already downloaded: %s", found.name)
            elif (downloads / name).exists():  # same name, other content: keep both
                name = prefixed
        else:
            url = e.url
            ids = [s for s in urllib.parse.urlsplit(url).path.split("/") if s.isdigit()]
            name = "-".join([mod.name, *ids[:1]])
            names = _direct_candidates(downloads, name)
            found = downloads / names[0] if names else None
            if found:
                log.info("already downloaded: %s", found.name)
        if found:
            dest = found
        else:
            dest = downloads / name
            download(url, dest)
            if not e.is_nexus:
                dest = _sniff_suffix(dest)
            twins = pipe.dedupe_downloads(only=dest)  # same bytes under another name: keep one copy
            if twins:
                dest = twins[0][1]
        mod.archive, mod.md5 = dest, pipe._md5(dest)
        index[mod.cache_key] = {"file": dest.name, "md5": mod.md5}
        save_json(index_file, index)


def apply_picks(picks: list[Pick], mods: list[ListedMod]) -> None:
    """Give each `+` line to the file that it names. This needs the resolved file IDs. A list line without
    file_id means the primary file of the mod."""
    problems = []
    for pick in picks:
        found = [m for m in mods if pick.applies_to(m.entry.game, m.entry.mod_id, m.file_id, m.entry.url)]
        if not found:
            ids = [str(m.file_id) for m in mods if pick.ref.is_nexus
                   and (m.entry.game, m.entry.mod_id) == (pick.ref.game, pick.ref.mod_id)]
            if ids:  # the mod is there, but not that file
                problems.append(f"line {pick.line}: file {pick.ref.file_id} of that mod is not in the list "
                                f"(it has {', '.join(ids)}): {pick.ref.url}")
            else:
                log.warning("line %d: '+' of a mod that is not in the collection is ignored: %s", pick.line, pick.ref.url)
            continue
        if pick.folder:
            found[0].data.append(pick.folder)
        else:
            found[0].fomod.append(pick.option)
    if problems:
        raise PipelineError("Invalid mod list:\n  " + "\n  ".join(problems))


# -- manifests -------------------------------------------------------------------------------------
def v3_manifest(info: dict, mods: list[ListedMod], game: str) -> dict:
    """The `collection_manifest` object of the v3 API (snake_case, no load order fields)."""
    entries = []
    for m in mods:
        source = {"type": "nexus" if m.entry.is_nexus else "direct", "md5": m.md5,
                  "update_policy": "exact", "logical_filename": m.archive.name}
        if m.entry.is_nexus:
            source |= {"mod_id": str(m.entry.mod_id), "file_id": str(m.file_id)}
        else:
            source["url"] = m.entry.url
        mod = {"name": m.name, "version": m.version, "optional": False, "domain_name": game, "source": source}
        if m.author:
            mod["author"] = m.author
        entries.append(mod)
    return {"info": {k: v for k, v in info.items() if v}, "mods": entries}


def vortex_manifest(info: dict, mods: list[ListedMod], game: str, load_order: list[str],
                    disabled: list[str] = ()) -> dict:
    """collection.json as it is in a collection bundle (camelCase, with the plox load order).

    `mwpipe run` reads this format. If a loadOrder is present, it keeps the order without changes.
    """
    camel = {"author": "author", "author_url": "authorUrl", "name": "name", "summary": "summary",
             "description": "description", "domain_name": "domainName"}
    entries = []
    for m in mods:
        source = {"type": "nexus" if m.entry.is_nexus else "direct", "md5": m.md5,
                  "updatePolicy": "exact", "logicalFilename": m.archive.name}
        if m.entry.is_nexus:
            source |= {"modId": m.entry.mod_id, "fileId": m.file_id}
        else:
            source["url"] = m.entry.url
        entry = {"name": m.name, "version": m.version, "optional": False, "domainName": game,
                 "author": m.author or "", "source": source}
        if m.data:  # not part of Vortex's format; mwpipe reads it back, other tools ignore unknown keys
            entry["mwpipe"] = {"data": m.data}
        if m.choices:
            entry["choices"] = m.choices
        entries.append(entry)
    return {"info": {camel[k]: v for k, v in info.items() if v}, "mods": entries, "modRules": [],
            "loadOrder": [{"id": n, "name": n, "enabled": True} for n in load_order]
                         + [{"id": n, "name": n, "enabled": False} for n in disabled]}


def make_bundle(out_dir: Path) -> Path:
    """Pack out_dir/collection.json. Use .7z (the Vortex format) if 7-Zip is available. Otherwise use .zip."""
    seven = shutil.which("7z")
    bundle = out_dir / ("collection.7z" if seven else "collection.zip")
    for stale in ("collection.7z", "collection.zip"):
        (out_dir / stale).unlink(missing_ok=True)
    if seven:
        result = subprocess.run([seven, "a", "-t7z", "-bso0", "-bsp0", bundle.name, "collection.json"],
                                cwd=out_dir, capture_output=True, text=True)
        if result.returncode != 0:
            raise PipelineError(f"7z failed: {result.stderr.strip()[-300:]}")
    else:
        with zipfile.ZipFile(bundle, "w", zipfile.ZIP_DEFLATED) as zf:
            zf.write(out_dir / "collection.json", "collection.json")
    return bundle


# -- collection names ------------------------------------------------------------------------------
def known_collection_name(settings: Settings, client: NexusClient, game: str, ref: str) -> str:
    """The name of an existing collection, from the Nexus API or from an earlier run."""
    record = load_json(settings.state_dir / "collections.json", {})
    name = client.collection_name(game, ref) or record.get(ref, {}).get("name")
    if not name:
        raise PipelineError(f"Cannot find the name of collection {ref!r}. Use --name one time. mwpipe then remembers it. "
                            "(--collection-id takes the numeric id.)")
    log.info("collection %s is named %r", ref, name)
    return name


def resolve_collection_id(client: NexusClient, game: str, ref: str) -> tuple[str, str | None]:
    """Return (numeric ID, name) of an existing collection.

    `ref` is a numeric ID, a slug (`qheyjt`), a slug and revision (`qheyjt@1`) or a collection URL.
    For a numeric ID, the name is None: known_collection_name() finds it.
    """
    ref = ref.strip()
    if ref.isdigit():
        return ref, None
    parsed = parse_collection_ref(ref, game)
    info = client.collection_info(parsed)
    if info["game"] != game:
        raise PipelineError(f"Collection {info['slug']} is for {info['game']}, but the mod list is for {game}. "
                            "Use --game to select the game.")
    log.info("collection %s (%r, revision %s) has the ID %s", info["slug"], info["name"], info["revision"], info["id"])
    return info["id"], info["name"]


# -- orchestration -----------------------------------------------------------------------------
def install_build(settings: Settings, client: NexusClient, manifest: Path, current: dict,
                  steps: list[str], pipeline_options: dict) -> None:
    """Install a built collection.json into the real setup of the user, as `mwpipe run` installs a fetched collection.

    The file becomes the current collection. Thus a later `mwpipe run` without a collection uses it again.
    """
    target = settings.state_dir / "collections" / f"modlist-{current['slug']}"
    target.mkdir(parents=True, exist_ok=True)
    shutil.copy2(manifest, target / "collection.json")
    pipe = Pipeline(settings, client_factory=lambda: client, **pipeline_options)
    save_json(pipe.current_file, {**current, "dir": str(target.relative_to(settings.state_dir))})
    pipe.run(steps, None)


def build_collection(settings: Settings, client: NexusClient, modlist: str, *, name: str | None,
                     summary: str = "", description: str = "", game: str | None = None,
                     collection_id: str | None = None, upload: bool = True,
                     output_dir: Path | None = None, allow_missing: bool = False,
                     install_steps: list[str] | None = None, pipeline_options: dict | None = None) -> dict:
    """Build a collection from a mod list. Then upload it, or (with install_steps) install it into the real setup."""
    if len(summary) > SUMMARY_LIMIT:
        raise PipelineError(f"The summary can have a maximum of {SUMMARY_LIMIT} characters.")
    parsed = parse_mod_list(modlist)
    entries = parsed.entries
    game = game or next((e.game for e in entries if e.is_nexus), DEFAULT_GAME)
    client.require_premium()  # downloads need it; fail before doing any work
    if collection_id:  # a slug or URL becomes the numeric ID that the upload needs
        collection_id, found_name = resolve_collection_id(client, game, collection_id)
        name = name or found_name
    if not name and collection_id:  # a new revision keeps the collection's own name
        name = known_collection_name(settings, client, game, collection_id)
    if not name:
        raise PipelineError("Use --name (or --collection-id, to use the name of an existing collection).")
    if not NAME_LIMITS[0] <= len(name) <= NAME_LIMITS[1]:
        raise PipelineError(f"The collection name must have {NAME_LIMITS[0]} to {NAME_LIMITS[1]} characters: {name!r}")
    mods = resolve(client, entries, allow_missing)
    if not mods:
        raise PipelineError("No mods are left for the collection.")

    slug = collection_dir_name(name)
    build_dir = settings.state_dir / "builds" / slug
    out_dir = output_dir or build_dir / "out"
    # A private pipeline with its own state, openmw.cfg and ModData. It does not change the real setup of the user
    # (including a ModData/<collection name> from `mwpipe run`).
    build_dir.mkdir(parents=True, exist_ok=True)
    apply_picks(parsed.picks, mods)
    chosen = {m.override_key: {"data": m.data} for m in mods if m.data}
    # the overrides.json of the user is not used
    save_json(build_dir / "overrides.json", {"disable": parsed.disabled, "plox_rules": parsed.rules, "mods": chosen})
    scratch = dataclasses.replace(settings, openmw_cfg=build_dir / "openmw.cfg", state_dir=build_dir,
                                  mods_dir=build_dir / "ModData", generated_dir=build_dir / "Generated",
                                  overrides_file=build_dir / "overrides.json", dry_run=False)
    pipe = Pipeline(scratch, client_factory=lambda: client, sort_mode="plox", plugins_only=True, show_options=True)
    scratch.ensure_dirs()
    pipe.check_morrowind_data()  # before the downloads: the load order needs Morrowind.esm
    out_dir.mkdir(parents=True, exist_ok=True)

    log.info("== download ==")
    fetch_archives(pipe, client, mods, settings.cache_dir / "archives.json", build_dir / "archives.json")

    draft_dir = build_dir / "draft"
    draft_dir.mkdir(parents=True, exist_ok=True)
    draft = vortex_manifest({"name": name}, mods, game, [])  # carries the '+' picks the install reads
    save_json(draft_dir / "collection.json", draft)
    save_json(pipe.current_file, {"slug": slug, "game": game, "revision": 0, "name": name,
                                  "dir": str(draft_dir.relative_to(build_dir))})
    log.info("== install, configure, sort (plox) ==")
    pipe.run(["install", "configure", "sort"], None)
    present = _plugins_by_name(pipe.load_cfg().data)
    for plugin in parsed.disabled:
        if plugin.lower() not in present:
            log.warning("'- %s' does not match a plugin of the listed mods (check the spelling)", plugin)
    # The base masters stay in the exported order, because a rule can put a plugin before Bloodmoon.esm.
    load_order = list(pipe.load_cfg().content)
    base = {m.lower() for m in BASE_MASTERS}
    plugin_count = sum(1 for c in load_order if c.lower() not in base)
    log.info("plox load order: %d plugins", plugin_count)

    user = client.user()
    info = {"author": user.get("name") or "unknown",
            "author_url": f"https://www.nexusmods.com/users/{user['user_id']}" if user.get("user_id") else "",
            "name": name, "summary": summary,
            "description": description or f"{len(mods)} mods for OpenMW, assembled with mwpipe. "
                                          "Plugins are sorted with plox.",
            "domain_name": game}
    manifest = v3_manifest(info, mods, game)
    collection_data = {"adult_content": any(m.adult for m in mods), "collection_manifest": manifest,
                       "collection_schema_id": COLLECTION_SCHEMA_VORTEX}
    save_json(out_dir / "collection.json", vortex_manifest(info, mods, game, load_order, parsed.disabled))
    save_json(out_dir / "collection-data.json", collection_data)
    (out_dir / "load-order.txt").write_text("\n".join(load_order) + "\n", encoding="utf-8")
    bundle = make_bundle(out_dir)
    result = {"mods": len(mods), "plugins": plugin_count, "disabled": parsed.disabled, "bundle": str(bundle), "output_dir": str(out_dir)}
    if install_steps is not None:
        log.info("== install into %s (no upload) ==", settings.openmw_cfg)
        install_build(settings, client, out_dir / "collection.json",
                      {"slug": slug, "game": game, "revision": 0, "name": name, "modlist": True},
                      install_steps, pipeline_options or {})
        return result | {"installed": str(settings.mods_dir / slug)}
    if not upload:
        log.info("--no-upload: mwpipe did not send anything. The files are in %s", out_dir)
        return result

    log.info("== upload ==")
    upload_id = client.upload_file(bundle, bundle.name)
    created = client.create_collection(upload_id, collection_data, collection_id)
    cid = collection_id or created["id"]
    known = load_json(settings.state_dir / "collections.json", {})
    known[str(created["id"])] = {"name": name, "slug": created.get("slug"), "game": game}
    save_json(settings.state_dir / "collections.json", known)
    result |= {"collection_id": cid, "revision": created.get("revision_number"),
               "status": created.get("revision_status")}
    if not collection_id:
        result["url"] = f"https://www.nexusmods.com/games/{game}/collections/{created['slug']}"
    return result
