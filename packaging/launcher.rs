//! Native host CLI. Only the bundled worker runs inside Linux.
use std::env;
use std::io::{self, Write};
use std::process::{Command, Stdio};

const RUNTIME: &[u8] = include_bytes!("../dist/appbox");
const INSTALL: &str = r#"
set -eu
dir="$HOME/.local/lib/appbox"
mkdir -p "$dir"
tmp=$(mktemp "$dir/runtime.XXXXXXXX")
trap 'rm -f "$tmp"' EXIT
cat > "$tmp"
[ "$(wc -c < "$tmp")" -eq "$1" ]
chmod 755 "$tmp"
"$tmp" --help >/dev/null
mv -f "$tmp" "$dir/appbox"
"#;

fn guest() -> Command {
    #[cfg(windows)]
    let mut cmd = {
        let mut cmd = Command::new("wsl.exe");
        cmd.arg("--distribution")
            .arg(env::var_os("APPBOX_WSL_DISTRO").unwrap_or_else(|| "Debian".into()))
            .arg("--exec");
        cmd
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut cmd = Command::new("limactl");
        cmd.args(["shell", "--workdir", "/", "appbox"]);
        cmd
    };
    cmd.args(["sh", "-c"]);
    cmd
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let status = if args == ["--install-runtime"] {
        // Keep stdout off the terminal so Lima does not allocate a PTY for binary data.
        let mut child = guest()
            .arg(INSTALL)
            .arg("install")
            .arg(RUNTIME.len().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let result = child.stdin.take().unwrap().write_all(RUNTIME);
        let status = child.wait()?;
        if status.success() {
            result?;
            eprintln!("Installed AppBox in Linux. Run appbox doctor to check the browser.");
        }
        status
    } else {
        guest()
            .arg(r#"exec "$HOME/.local/lib/appbox/appbox" "$@""#)
            .arg("appbox")
            .args(args)
            .status()?
    };
    std::process::exit(status.code().unwrap_or(1));
}
