#!/usr/bin/env python3
"""Calculate the cost of the voices step from the estimate in the JSON output of mwpipe.

Usage: scripts/voices-cost.py PRICE [JSON]

PRICE is the price for one hour of all the TTS servers that you pay for, together (for example 0.22 for one rented
GPU at 0.22 USD/hr). JSON is the stdout of `mwpipe --json voices` or `mwpipe --dry-run --json voices`; without
JSON, the script reads stdin. For example:

  ./mwpipe.sh --dry-run --json voices | scripts/voices-cost.py 0.22

The JSON has an estimate only after a run measured the rate of the model (see docs/voices-guide.md).

Needs Python 3.9 or later, and no other packages.
"""

from __future__ import annotations

import argparse
import json
import logging
import re
import sys

LOG = logging.getLogger("voices-cost")
ALL_SOURCES = "(all sources)"


def price(text: str) -> float:
    """A price: a number without a sign (argparse type)."""
    if not re.fullmatch(r"\d+(\.\d*)?|\.\d+", text):
        raise ValueError(text)
    return float(text)


def table(rows: list[list[str]], right: list[bool]) -> str:
    """The rows as a table: each column has the width of its longest value, the numbers align on the right."""
    widths = [max(len(row[i]) for row in rows) for i in range(len(right))]
    lines = []
    for row in rows:
        cells = [cell.rjust(w) if r else cell.ljust(w) for cell, w, r in zip(row, widths, right)]
        lines.append("  ".join(cells).rstrip())
    return "\n".join(lines)


def report(estimate: dict, cost: float) -> str:
    """The rate, and the hours and the cost for each source and in total."""
    rate = estimate["rate"]
    text = (
        f"rate: {rate['seconds_per_text']:.2f} s for each text + {rate['seconds_per_character'] * 100:.1f} s for "
        f"each 100 characters ({rate['texts']} texts measured with {', '.join(rate['servers'])})"
    )
    rows = [["source", "hours", "texts", "characters", "cost"]]
    for item in estimate["sources"] + [dict(estimate, source=ALL_SOURCES)]:
        hours = float(item["hours"])
        rows.append([item["source"], f"{hours:.1f}", str(item["texts"]), str(item["characters"]), f"{hours * cost:.2f}"])
    return text + "\n" + table(rows, [False, True, True, True, True])


def main() -> None:
    """Print the rate and the estimate with its cost."""
    logging.basicConfig(format="%(name)s: %(message)s", level=logging.INFO)
    parser = argparse.ArgumentParser(
        prog="voices-cost.py",
        description="Calculate the cost of the voices step from the estimate in the JSON output of mwpipe.",
    )
    parser.add_argument("price", type=price, metavar="PRICE", help="the price for one hour of all TTS servers")
    parser.add_argument(
        "json", nargs="?", default="-", metavar="JSON", help="the stdout of mwpipe --json (default: stdin)"
    )
    args = parser.parse_args()

    try:
        stream = sys.stdin if args.json == "-" else open(args.json, encoding="utf-8")
    except OSError as err:
        LOG.error("cannot read %s: %s", args.json, err.strerror)
        sys.exit(1)
    try:
        with stream:
            data = json.load(stream)
    except (ValueError, UnicodeDecodeError) as err:
        LOG.error("the input is not the JSON of mwpipe --json: %s", err)
        sys.exit(1)
    voices = data.get("voices") if isinstance(data, dict) else None
    estimate = voices.get("estimate") if isinstance(voices, dict) else None
    if not isinstance(estimate, dict):
        LOG.error(
            "no estimate in the JSON: all texts are in the cache, or no run measured the rate of the model "
            "(see docs/voices-guide.md)"
        )
        sys.exit(1)
    try:
        print(report(estimate, args.price))
    except (KeyError, TypeError, ValueError) as err:
        LOG.error("the estimate in the JSON is not complete: %s", err)
        sys.exit(1)


if __name__ == "__main__":
    main()
