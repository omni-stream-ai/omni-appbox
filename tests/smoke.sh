#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
cli=./target/debug/appbox
tmp=$(mktemp -d)
export XDG_STATE_HOME="$tmp"
session=
desktop=
cleanup() {
    if [[ -n "$desktop" ]]; then "$cli" stop "$desktop"; fi
    if [[ -n "$session" ]]; then "$cli" stop "$session"; fi
    rm -r -- "$tmp"
}
trap cleanup EXIT
site="$PWD/examples/counter"
capture() {
    "$cli" screenshot "$1" "$tmp/$2.png"
    magick "$tmp/$2.png" -crop 320x80+40+40 +repage -depth 8 RGB:"$tmp/$2.rgb"
}
session=$("$cli" start smoke "$site" test)
if "$cli" start smoke "$site" test; then exit 1; fi
"$cli" list | grep "$session" | grep headless
capture "$session" initial
"$cli" click "$session" 100 80
capture "$session" clicked
if cmp -s "$tmp/initial.rgb" "$tmp/clicked.rgb"; then
    echo "Counter didn't change" >&2
    exit 1
fi
"$cli" click "$session" 100 180
"$cli" type "$session" hello
desktop=$("$cli" takeover "$session")
display=$("$cli" list | awk -v id="$desktop" '$1==id && $4=="desktop" {print $5}')
test -n "$display"
capture "$desktop" fresh
"$cli" click "$desktop" 100 80
capture "$desktop" desktop_clicked
if cmp -s "$tmp/fresh.rgb" "$tmp/desktop_clicked.rgb"; then exit 1; fi
"$cli" stop "$desktop"
test ! -e "/tmp/.X${display#:}-lock"
test ! -e "$tmp/appbox/$desktop"
desktop=
"$cli" stop "$session"
session=$("$cli" start smoke "$site" test)
capture "$session" restored
cmp "$tmp/clicked.rgb" "$tmp/restored.rgb"
"$cli" stop "$session"
test ! -e "$tmp/appbox/$session"
session=
echo "Smoke test passed"
