#!/bin/sh
set -eu

export DISPLAY="${DISPLAY:-:99}"
export HOME="${HOME:-/profile}"

mkdir -p "$HOME"

Xvfb "$DISPLAY" -screen 0 1280x720x24 -nolisten tcp -ac &
xvfb_pid=$!

python3 -m http.server 8000 --bind 127.0.0.1 --directory /project &
server_pid=$!

cleanup() {
    kill "$server_pid" "$xvfb_pid" 2>/dev/null || true
    wait "$server_pid" 2>/dev/null || true
    wait "$xvfb_pid" 2>/dev/null || true
}
trap cleanup EXIT INT TERM

ready=0
for _ in 1 2 3 4 5 6 7 8 9 10; do
    if python3 - <<'PY'
import urllib.request
urllib.request.urlopen("http://127.0.0.1:8000/", timeout=0.5).read(1)
PY
    then
        ready=1
        break
    fi
    sleep 0.2
done

if [ "$ready" -ne 1 ]; then
    echo "static file server did not become ready" >&2
    exit 1
fi

set --
if [ "${APPBOX_TRUSTED_STATIC:-0}" = 1 ]; then
    set -- --no-sandbox
fi
exec chromium "$@" --window-position=0,0 --window-size=1280,720 \
    --kiosk \
    --no-first-run \
    --no-default-browser-check \
    --disable-dev-shm-usage \
    --disable-gpu \
    --user-data-dir="$HOME/chromium" \
    http://127.0.0.1:8000
