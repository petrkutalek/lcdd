#!/usr/bin/env bash
# Clears temporary image retention on the panel: fills the whole display with
# black and white in turn through the lcdd HTTP API (docs/HW-TESTING.md §8.12).
#
# usage: tools/retention_exercise.sh [-u URL] [-p SECONDS] [-d MINUTES]
#   -u URL      daemon address                   (default http://127.0.0.1:8523)
#   -p SECONDS  time each color is shown         (default 2)
#   -d MINUTES  total duration, 0 = until Ctrl-C (default 30)
#
# Needs curl. Each fill changes every pixel, so each one is a full redraw
# (about 1.25 s on the serial line); a shorter period than that has no effect.
set -eu

url=http://127.0.0.1:8523
period=2
duration=30

usage() {
    sed -n '5,8p' "$0" | sed 's/^# \{0,1\}//' >&2
    exit 2
}

while getopts 'u:p:d:h' opt; do
    case $opt in
        u) url=${OPTARG%/} ;;
        p) period=$OPTARG ;;
        d) duration=$OPTARG ;;
        *) usage ;;
    esac
done
shift $((OPTIND - 1))
(($# == 0)) || usage
[[ $period =~ ^[0-9]+(\.[0-9]+)?$ ]] || usage
[[ $duration =~ ^[0-9]+$ ]] || usage

# fill COLOR: fills the whole display and waits until it is sent to the device
fill() {
    curl -fsS -o /dev/null --max-time 30 -H 'Content-Type: application/json' \
        -d "{\"x\":0,\"y\":0,\"w\":320,\"h\":480,\"color\":\"$1\"}" "$url/fill"
}

trap 'echo; echo "stopped after $((SECONDS / 60)) min $((SECONDS % 60)) s, $cycles cycles"; exit 0' INT TERM

cycles=0
end=$((duration * 60))
echo "black/white every ${period} s on $url, $( ((duration)) && echo "for $duration min" || echo "until Ctrl-C")"
while ((duration == 0 || SECONDS < end)); do
    for color in 000000 ffffff; do
        # a failed request (daemon down, device unplugged: 503) is reported, not fatal
        fill "$color" || echo "fill $color failed; continuing" >&2
        sleep "$period"
    done
    cycles=$((cycles + 1))
    if ((cycles % 30 == 0)); then
        echo "$((SECONDS / 60)) min, $cycles cycles"
    fi
done
echo "done after $((SECONDS / 60)) min, $cycles cycles"
