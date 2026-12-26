#!/bin/sh

# Find text lines that invoke a sample in `Sounrd/Vo/Misc/...` in a specific plugin file.

set -xe

export LC_ALL=C

tr -cd '\n -~' < "$1" | \
    #awk '{ l = tolower($0) } match(l, /begin [ ]*[a-z0-9_"]+/) { script = substr($0, RSTART, RLENGTH) } i = index(l, "vo\\misc\\dagoth") { print script " | " substr($0, i > 60 ? i - 60 : 1, 300) }'
    awk "{ l = tolower(\$0) } match(l, /begin [ ]*[a-z0-9_\"]+/) { script = substr(\$0, RSTART, RLENGTH) } i = index(l, \"vo\\\\misc\\\\$2\") { print script \" | \" substr(\$0, i > 60 ? i - 60 : 1, 300) }"

