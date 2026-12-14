#!/bin/sh
# Calculate the cost of the voices step from the estimate in the log of mwpipe.
#
# Usage: scripts/voices-cost.sh PRICE [LOG]
#
# PRICE is the price for one hour of all the TTS servers that you pay for, together (for example 0.22 for one
# rented GPU at 0.22 USD/hr). LOG is a log of `mwpipe voices` or `mwpipe --dry-run voices`; without LOG, the
# script reads stdin. For example:
#
#   ./mwpipe.sh --dry-run voices 2>&1 | scripts/voices-cost.sh 0.22
#
# The log has an estimate only after a run measured the rate of the model (see docs/voices-guide.md).
set -eu

usage() {
    echo "Usage: $0 PRICE [LOG]" >&2
    exit 2
}

[ $# -ge 1 ] && [ $# -le 2 ] || usage
price=$1
case $price in
    '' | *[!0-9.]* | *.*.* | .) usage ;;
esac
log=${2:--}
[ "$log" = - ] || [ -r "$log" ] || { echo "$0: cannot read $log" >&2; exit 1; }

awk -v price="$price" '
    /voices: (rate|estimate):/ {
        sub(/^.*voices: /, "")
        if ($1 == "rate:") { print; next }
        for (i = 2; i <= NF; i++) {
            if ($i == "hours") {
                printf "%s -> cost %.2f\n", $0, $(i - 1) * price
                found = 1
                break
            }
        }
    }
    /no estimate of the time/ { sub(/^.*voices: /, ""); print > "/dev/stderr"; missing = 1 }
    END { if (!found) { if (!missing) print "No estimate in the log." > "/dev/stderr"; exit 1 } }
' "$log"
