#!/usr/bin/env python3
"""Write the names, the licences and the licence texts of the crates in a Rust program.

Usage: cargo metadata --locked --format-version 1 --filter-platform TARGET | third-party.py PROGRAM

PROGRAM is the name of the package that makes the binary. The output (stdout) has a list of the crates that cargo
links into the binary, and then each licence text with the crates that have it. Build dependencies, test dependencies
and proc macros are not in the binary, thus they are not in the output.

The Dockerfile uses this script for mwpipe, delta_plugin and plox (ADR-0021). It stops if a crate gives no licence
and has no licence file.

Needs Python 3.9 or later, and no other packages.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

LICENSE_FILE = re.compile(r"(licen[cs]e|copying|copyright|notice|unlicense)", re.I)
CODE = {".rs", ".py", ".toml", ".c", ".h", ".hbs", ".sh"}


def linked_packages(metadata: dict, program: str) -> list[dict]:
    """The packages that cargo links into the binary of the package `program`, without `program`."""
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    roots = [i for i in metadata["workspace_members"] if packages[i]["name"] == program]
    if len(roots) != 1:
        sys.exit(f"third-party: the workspace has {len(roots)} packages with the name {program}")
    seen, queue = set(roots), list(roots)
    while queue:
        for dep in nodes[queue.pop()]["deps"]:
            normal = any(kind["kind"] is None for kind in dep["dep_kinds"])
            macro = any("proc-macro" in target["kind"] for target in packages[dep["pkg"]]["targets"])
            if normal and not macro and dep["pkg"] not in seen:
                seen.add(dep["pkg"])
                queue.append(dep["pkg"])
    return sorted((packages[i] for i in seen - set(roots)), key=lambda p: (p["name"], p["version"]))


def license_texts(package: dict) -> list[str]:
    """The texts of the licence files in the folder of a package, and one folder below it (for example C sources)."""
    root = Path(package["manifest_path"]).parent
    files = {f for pattern in ("*", "*/*", "*/*/*") for f in root.glob(pattern) if LICENSE_FILE.match(f.name)}
    if package.get("license_file"):
        files.add(root / package["license_file"])
    files = {f for f in files if f.is_file() and f.suffix not in CODE}
    return [f.read_text(encoding="utf-8", errors="replace").strip() for f in sorted(files)]


def main() -> None:
    parser = argparse.ArgumentParser(description="Write the licences of the crates in a Rust program.")
    parser.add_argument("program", help="the name of the package that makes the binary")
    program = parser.parse_args().program

    texts: dict[str, list[str]] = {}
    no_text = []
    print(f"Third-party crates in the program {program}\n")
    for package in linked_packages(json.load(sys.stdin), program):
        name = f"{package['name']} {package['version']}"
        found = license_texts(package)
        if not package["license"] and not found:
            sys.exit(f"third-party: {name} gives no licence and has no licence file")
        print(f"- {name}: {package['license'] or 'see the licence file'}")
        print(f"  authors: {', '.join(package['authors']) or 'not given'}")
        print(f"  source: https://crates.io/crates/{package['name']}/{package['version']}"
              if (package["source"] or "").startswith("registry+") else f"  source: {package['source']}")
        for text in found:
            texts.setdefault(text, []).append(name)
        if not found:
            no_text.append(name)
    if no_text:
        print("\nThese crates have no licence file. The list above has their licence. For the standard texts, see the")
        print(f"other crates below and /usr/share/licenses/common: {', '.join(no_text)}")
    for text, names in texts.items():
        print(f"\n{'=' * 100}\n{', '.join(names)}\n{'=' * 100}\n\n{text}")


if __name__ == "__main__":
    main()
