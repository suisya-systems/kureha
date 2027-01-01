#!/bin/sh
# Start a finished `kureha` file once, on a machine of its kind, before it is released (kureha#362,
# docs/release.md, section 4). It shows that the file is the one it says it is, and that the
# isolation of the model's child process works in it.
#
#   sh scripts/release-check.sh <kureha> <the exact line of `kureha --version`>
#
# It connects to nothing outside the machine and calls no model: every start of the bot is ended by a money cap that is
# no amount, which kureha reads after the isolation and the network bound are proven. Everything it
# makes is in a folder of its own, removed at the end. The first step that fails is named on stderr,
# with exit status 1; 0 means that every step passed.
#
# That the start of the bot went through the network bound is shown by the line the bot says once
# the bound held a throwaway child, ahead of the cap that ends it (kureha#469).
set -eu
LC_ALL=C
export LC_ALL

if [ $# -ne 2 ]; then
    echo "usage: sh scripts/release-check.sh <kureha> <the exact line of kureha --version>" >&2
    exit 2
fi
case $1 in
/*) kureha=$1 ;;
*) kureha=$PWD/$1 ;;
esac
version=$2

# On macOS in /tmp when it may be written: the proof of the network bound makes a Unix socket in the
# temp folder kureha is given, and the path of one ends at 103 bytes. A Mac's own temp folder is too
# long for that with the folders made here in it.
work=
if [ "$(uname -s)" = Darwin ]; then
    work=$(mktemp -d /tmp/kureha-release-check.XXXXXX 2>/dev/null) || work=
fi
[ -n "$work" ] || work=$(mktemp -d "${TMPDIR:-/tmp}/kureha-release-check.XXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM
# The isolation goes by path, with no link in it.
work=$(cd "$work" && pwd -P)
mkdir "$work/home" "$work/store" "$work/tmp"
(umask 077 && echo "made-up-token" >"$work/token")

# What kureha says of itself (src/bot/isolate.rs and isolate_macos.rs, src/bot/mod.rs,
# src/main.rs). BOUND is searched as a pattern anchored at the line's start: it holds no character
# that means something else in one.
BOUND='kureha bot: モデルの子プロセスのネットワーク制限が、試しの子プロセスで効くことを確かめました'
NOT_ISOLATED='モデルの子プロセスを隔離'
NOT_STARTED='kureha bot を起動しません'
NO_MODEL='この起動ではモデルを動かしません'
CAP='KUREHA_MONEY_CAP_DAY'

# run <temp folder> <command> [NAME=value]: runs the file with a cleared environment and made-up
# settings. What it said goes to $work/said, its exit status to $status.
run() {
    status=0
    env -i PATH=/usr/bin:/bin HOME="$work/home" TMPDIR="$1" \
        KUREHA_DB="$work/store/kureha.db" \
        KUREHA_DISCORD_TOKEN_FILE="$work/token" \
        KUREHA_PERSON_ID=1 \
        KUREHA_MODEL='["/bin/echo"]' \
        KUREHA_MODEL_NO_TOOLS=/bin/echo \
        KUREHA_MONEY_CAP_DAY=much \
        ${3+"$3"} \
        "$kureha" "$2" >"$work/said" 2>&1 </dev/null || status=$?
}

says() {
    grep -qF -- "$1" "$work/said"
}

# The start was ended by the cap, the last thing it said.
ended_by_the_cap() {
    [ "$status" -ne 0 ] && tail -n 1 "$work/said" | grep -qF -- "$CAP"
}

# refuse <step> <what is wrong>
refuse() {
    echo "release-check: $1: $2. It ended with status $status and said:" >&2
    cat "$work/said" >&2
    exit 1
}

run "$work/tmp" --version
[ "$status" -eq 0 ] && printf '%s\n' "$version" | cmp -s - "$work/said" ||
    refuse version "the file does not say exactly \"$version\""

# The line of KUREHA_MODEL alone: that of KUREHA_MODEL_ENV begins the same up to the colon. Other
# lines fail here, since nothing is set up, and so does the command.
run "$work/tmp" doctor
grep -q '^ok   KUREHA_MODEL:' "$work/said" ||
    refuse doctor "the network bound of the model's child process is not shown to hold"

run "$work/tmp" bot
if says "$NOT_ISOLATED" || says "$NOT_STARTED"; then
    refuse bot "the model's child process cannot be shut in"
fi
says "$NO_MODEL" && refuse bot "it goes on without a model"
ended_by_the_cap || refuse bot "it was not ended by $CAP"
# Ahead of the last line, which is the cap's.
sed '$d' "$work/said" | grep -q -- "^$BOUND" ||
    refuse bot "it did not say, before the cap, that the network bound held"

# The two controls: a file that does not go through the isolation at all passes the step above.
run "$work/none" bot
says "$CAP" && refuse "control 1" "with no temp folder it still came past the isolation"
{ [ "$status" -ne 0 ] && grep -F -- "$NOT_ISOLATED" "$work/said" | grep -qF -- "$work/none"; } ||
    refuse "control 1" "with no temp folder it was not ended by the isolation"

run "$work/tmp" bot 'KUREHA_DESK=["/bin/echo"]'
says "$NO_MODEL" ||
    refuse "control 2" "with no folder for the look-ups it does not say that no model runs"
ended_by_the_cap || refuse "control 2" "it was not ended by $CAP"

echo "release-check: passed: $version"
