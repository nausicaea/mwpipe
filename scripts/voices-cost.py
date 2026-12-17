#!/usr/bin/env python3
"""Calculate the cost of the voices step from the estimate in the log of mwpipe.

Usage: scripts/voices-cost.py PRICE [LOG]

PRICE is the price for one hour of all the TTS servers that you pay for, together (for example 0.22 for one rented
GPU at 0.22 USD/hr). LOG is a log of `mwpipe voices` or `mwpipe --dry-run voices`; without LOG, the script reads
stdin. For example:

  ./mwpipe.sh --dry-run voices 2>&1 | scripts/voices-cost.py 0.22

The log has an estimate only after a run measured the rate of the model (see docs/voices-guide.md).

Needs Python 3.9 or later, and no other packages.
"""

from __future__ import annotations

import argparse
import logging
import re
import sys

LINE = re.compile(r"voices: ((rate|estimate):.*)$")
HOURS = re.compile(r"(\d+(?:\.\d+)?) hours\b")
LOG = logging.getLogger("voices-cost")


def price(text: str) -> float:
    """A price: a number without a sign (argparse type)."""
    if not re.fullmatch(r"\d+(\.\d*)?|\.\d+", text):
        raise ValueError(text)
    return float(text)


def main(argv: list[str]) -> int:
    """Print the rate and each estimate line with its cost, and return the exit code."""
    logging.basicConfig(format="%(name)s: %(message)s", level=logging.INFO)
    parser = argparse.ArgumentParser(
        prog="voices-cost.py",
        description="Calculate the cost of the voices step from the estimate in the log of mwpipe.",
    )
    parser.add_argument("price", type=price, metavar="PRICE", help="the price for one hour of all TTS servers")
    parser.add_argument("log", nargs="?", default="-", metavar="LOG", help="the log of mwpipe (default: stdin)")
    args = parser.parse_args(argv)

    try:
        stream = sys.stdin if args.log == "-" else open(args.log, encoding="utf-8", errors="replace")
    except OSError as err:
        LOG.error("cannot read %s: %s", args.log, err.strerror)
        return 1
    found = missing = False
    with stream:
        for line in stream:
            line = line.rstrip("\n")
            if "no estimate of the time" in line:
                LOG.warning("%s", line.split("voices: ", 1)[-1])
                missing = True
                continue
            match = LINE.search(line)
            if not match:
                continue
            text = match.group(1)
            if match.group(2) == "rate":
                print(text)
                continue
            hours = HOURS.search(text)
            if hours:
                print(f"{text} -> cost {float(hours.group(1)) * args.price:.2f}")
                found = True
    if found:
        return 0
    if not missing:
        LOG.error("no estimate in the log")
    return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
