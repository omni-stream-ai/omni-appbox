#!/usr/bin/env bash
set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
case "$(uname -s)" in
    Darwin)
        if ! command -v limactl >/dev/null; then
            echo 'AppBox requires Linux. Install Lima and start the appbox VM (see README.md).' >&2
            exit 1
        fi
        # Lima by default shares the macOS home directory read-only.
        exec limactl shell --workdir / appbox bash "$root/install.sh"
        ;;
    Linux) ;;
    *) echo 'AppBox requires Linux. On Windows use install.ps1 with WSL 2.' >&2; exit 1 ;;
esac

if [[ -f "$HOME/.cargo/env" ]]; then
    # shellcheck source=/dev/null
    source "$HOME/.cargo/env"
fi
for tool in cargo rustc cc; do
    if ! command -v "$tool" >/dev/null; then
        echo "Missing $tool. Install stable Rust and a C toolchain in Linux (see README.md)." >&2
        exit 1
    fi
done

prefix=${CARGO_HOME:-$HOME/.cargo}
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/appbox/target}
cargo install --locked --path "$root" --root "$prefix"
"$prefix/bin/appbox" --help >/dev/null
printf 'Installed %s/bin/appbox in Linux.\n' "$prefix"
# shellcheck disable=SC2016 # Print the literal PATH reference for the next shell.
printf 'In the Linux shell, run:\n  export PATH=%q:"$PATH"\n  appbox doctor\n' "$prefix/bin"
