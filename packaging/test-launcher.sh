#!/usr/bin/env bash
# Exercise installation and argument forwarding without provisioning a Lima VM.
set -euo pipefail
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
rustc --edition 2024 packaging/launcher.rs -o "$work/launcher"
cat > "$work/limactl" <<'MOCK'
#!/usr/bin/env bash
set -eu
[[ "$1 $2 $3 $4" == 'shell --workdir / appbox' ]]
shift 4
exec "$@"
MOCK
chmod +x "$work/limactl"
export HOME="$work" PATH="$work:$PATH"
launcher --install-runtime
cmp dist/appbox "$HOME/.local/lib/appbox/appbox"
launcher --help >/dev/null
mkdir "$work/static site"
launcher project save demo "$work/static site"
if launcher invalid-command; then
    echo 'Expected non-zero guest exit code' >&2
    exit 1
fi
