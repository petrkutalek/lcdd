#!/usr/bin/env bash
# Tests the bash completions in contrib/bash-completion/ without a terminal.
# Needs bash 4.3+ and the bash-completion package.
# usage: bash tests/completion.sh [path/to/bash_completion]
set -u

bc=${1:-/usr/share/bash-completion/bash_completion}
dir=$(cd "$(dirname "$0")/../contrib/bash-completion" && pwd)
# shellcheck source=/dev/null
source "$bc" || exit 2
source "$dir/lcdd" || exit 2
source "$dir/lcdd-mcp" || exit 2

fails=0

# Splits LINE the way readline does with the default COMP_WORDBREAKS (blanks
# separate words, every ':' is a word of its own), calls the completion
# function FUNC for the cursor at the end of LINE and prints COMPREPLY sorted,
# one entry per line.
complete_line() {
    local func=$1 line=$2 w part
    local -a words=()
    for w in $line; do
        while [[ $w == *:* ]]; do
            part=${w%%:*}
            [[ -n $part ]] && words+=("$part")
            words+=(":")
            w=${w#*:}
        done
        [[ -n $w ]] && words+=("$w")
    done
    [[ $line == *' ' || ${line: -1} == ':' ]] && words+=("")
    COMP_LINE=$line
    COMP_POINT=${#line}
    COMP_WORDS=("${words[@]}")
    COMP_CWORD=$((${#words[@]} - 1))
    COMPREPLY=()
    "$func" "${words[0]}" "${words[COMP_CWORD]}" "${words[COMP_CWORD - 1]}"
    printf '%s\n' "${COMPREPLY[@]}" | LC_ALL=C sort
}

# expect FUNC LINE EXPECTED...: the completions of LINE are exactly EXPECTED
expect() {
    local func=$1 line=$2
    shift 2
    local got want
    got=$(complete_line "$func" "$line")
    want=$(if (($#)); then printf '%s\n' "$@" | LC_ALL=C sort; fi)
    if [[ $got != "$want" ]]; then
        printf 'FAIL: %s\n  want: %s\n  got:  %s\n' "$line" "$(echo $want)" "$(echo $got)"
        fails=$((fails + 1))
    fi
}

expect _lcdd 'lcdd --' --brightness --listen --background --initial-power --on-exit --stall-file --help --version
expect _lcdd 'lcdd --b' --brightness --background
expect _lcdd 'lcdd --brightness 30 --' --listen --background --initial-power --on-exit --stall-file
expect _lcdd 'lcdd --initial-power ' off on first-image splash
expect _lcdd 'lcdd --initial-power f' first-image
expect _lcdd 'lcdd --on-exit ' off keep
expect _lcdd 'lcdd --on-exit off --' --brightness --listen --background --initial-power --stall-file
expect _lcdd 'lcdd --listen 127' 127.0.0.1:8523
expect _lcdd 'lcdd --listen 127.0.0.1:' 8523
expect _lcdd 'lcdd --background '
expect _lcdd 'lcdd --brightness 10' 10 100
expect _lcdd 'lcdd be' bench
expect _lcdd 'lcdd us' usb-reset
expect _lcdd 'lcdd usb-reset --' --method --stall-file
expect _lcdd 'lcdd usb-reset --method ' port authorized
expect _lcdd 'lcdd usb-reset --method a' authorized
expect _lcdd 'lcdd usb-reset --method port --' --stall-file
expect _lcdd 'lcdd usb-reset --stall-file /run/lcdd/stalled --' --method
expect _lcdd 'lcdd usb-reset --stall-file /run/lcdd/stalled '
expect _lcdd 'lcdd bench --stall-file '
expect _lcdd 'lcdd usb-reset --brightness '
expect _lcdd 'lcdd --method '
expect _lcdd 'lcdd bench --method '
expect _lcdd 'lcdd bench --' --brightness
expect _lcdd 'lcdd probe --' --brightness
expect _lcdd 'lcdd probe --brightness 5 --'
expect _lcdd 'lcdd probe --brightness 1' 10 100
expect _lcdd 'lcdd bench --initial-power '
expect _lcdd 'lcdd bench --on-exit '
expect _lcdd 'lcdd bench --listen '
expect _lcdd 'lcdd bench --background '
expect _lcdd 'lcdd --version '
expect _lcdd 'lcdd --help '
expect _lcdd_mcp 'lcdd-mcp --' --daemon --help --version
expect _lcdd_mcp 'lcdd-mcp --daemon ' '127.0.0.1:8523' '[::1]:8523'
expect _lcdd_mcp 'lcdd-mcp --daemon 127.0.0.1:' 8523
expect _lcdd_mcp 'lcdd-mcp --daemon 127.0.0.1:8523 '
expect _lcdd_mcp 'lcdd-mcp --h' --help
expect _lcdd_mcp 'lcdd-mcp --help '

# device paths: file names, also with ':' as in /dev/serial/by-path/ names
tmp=$(mktemp -d) || exit 2
trap 'rm -rf "$tmp"' EXIT
touch "$tmp/pci-0000:00:14.0-usb-0:4:1.0" "$tmp/other"
expect _lcdd "lcdd $tmp/p" "$tmp/pci-0000:00:14.0-usb-0:4:1.0"
expect _lcdd "lcdd $tmp/pci-0000:00:14" "14.0-usb-0:4:1.0"
expect _lcdd "lcdd --listen 0.0.0.0:8523 $tmp/o" "$tmp/other"
expect _lcdd "lcdd bench $tmp/o" "$tmp/other"
# no second device; options may follow the device
expect _lcdd "lcdd $tmp/other "
expect _lcdd "lcdd $tmp/other --" --brightness --listen --background --initial-power --on-exit --stall-file
expect _lcdd "lcdd usb-reset $tmp/other --" --method
expect _lcdd "lcdd --stall-file $tmp/o" "$tmp/other"
expect _lcdd "lcdd usb-reset --stall-file $tmp/o" "$tmp/other"

if ((fails)); then
    echo "$fails completion test(s) failed"
    exit 1
fi
echo "completion tests passed"
