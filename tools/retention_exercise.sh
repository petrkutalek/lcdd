#!/usr/bin/env bash
# Clears temporary image retention on the panel: fills the whole display with
# black and white in turn through the lcdd HTTP API (docs/HW-TESTING.md §8.12).
#
# usage: tools/retention_exercise.sh [-u URL] [-p SECONDS] [-d MINUTES]
#   -u URL      daemon address                   (default http://127.0.0.1:8523)
#   -p SECONDS  time each color is shown         (default 2)
#   -d MINUTES  total duration, 0 = until Ctrl-C (default 30)
#
# Needs only bash: all requests go over one keep-alive HTTP/1.1 connection
# (bash /dev/tcp), which is opened again when the daemon has closed it. Each
# fill changes every pixel, so each one is a full redraw (about 1.25 s on the
# serial line); a shorter period than that has no effect.
set -eu
# byte counts for Content-Length and the response body
export LC_ALL=C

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
# http://HOST[:PORT], HOST a name, an IPv4 address or a bracketed IPv6 address
[[ $url =~ ^http://([A-Za-z0-9.-]+|\[[0-9A-Fa-f:.]+\])(:([0-9]+))?$ ]] || usage
authority=${url#http://}
host=${BASH_REMATCH[1]}
host=${host#[}
host=${host%]}
port=${BASH_REMATCH[3]:-80}

# a write to a connection the daemon has closed fails instead of ending the script
trap '' PIPE

# exchange BODY: one POST /fill on file descriptor 3; prints the status code.
# Fails if the connection is closed or broken.
exchange() {
    local body=$1 line status length=0 reply
    printf 'POST /fill HTTP/1.1\r\nHost: %s\r\nContent-Type: application/json\r\nContent-Length: %d\r\n\r\n%s' \
        "$authority" "${#body}" "$body" >&3 2>/dev/null || return 1
    IFS= read -r -t 30 line <&3 || return 1
    status=${line#HTTP/1.1 }
    status=${status%% *}
    [[ $status =~ ^[0-9]{3}$ ]] || return 1
    while IFS= read -r -t 30 line <&3; do
        line=${line%$'\r'}
        [[ -z $line ]] && break
        if [[ ${line,,} =~ ^content-length:\ *([0-9]+) ]]; then
            length=${BASH_REMATCH[1]}
        fi
    done
    ((length == 0)) || read -r -N "$length" -t 30 reply <&3 || return 1
    echo "$status"
}

# fill COLOR: fills the whole display and waits until it is sent to the device
fill() {
    local body="{\"x\":0,\"y\":0,\"w\":320,\"h\":480,\"color\":\"$1\"}" status attempt
    for attempt in 1 2; do
        if [[ -z $connected ]]; then
            exec 3<>"/dev/tcp/$host/$port" || return 1
            connected=1
        fi
        if status=$(exchange "$body"); then
            [[ $status == 200 ]] && return 0
            echo "HTTP $status" >&2
            return 1
        fi
        # closed by the daemon (idle timeout, restart): once more on a new connection
        exec 3>&-
        connected=""
    done
    return 1
}

trap 'echo; echo "stopped after $((SECONDS / 60)) min $((SECONDS % 60)) s, $cycles cycles"; exit 0' INT TERM

connected=""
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
