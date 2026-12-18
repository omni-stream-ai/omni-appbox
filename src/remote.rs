use crate::local::Result;
use crate::runtime::validate_name;
use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const HOSTS_FILE: &str = "remote-hosts";

pub fn run(args: &[String]) -> Result<()> {
    run_with(args, &config_dir()?, OsStr::new("ssh"))
}

fn run_with(args: &[String], config_dir: &Path, ssh: &OsStr) -> Result<()> {
    if args.first().map(String::as_str) != Some("remote") {
        return Err(usage().into());
    }

    match args.get(1).map(String::as_str) {
        None | Some("help" | "-h" | "--help") if args.len() <= 2 => {
            println!("{}", usage());
            Ok(())
        }
        Some("hosts") if args.len() == 2 => {
            for host in authorized_hosts(config_dir)? {
                println!("{host}");
            }
            Ok(())
        }
        Some("check") if args.len() == 3 => {
            run_text(config_dir, ssh, &args[2], &["appbox", "platform", "check"])
        }
        Some("check") if args.len() == 4 && matches!(args[3].as_str(), "android" | "vm") => {
            run_text(
                config_dir,
                ssh,
                &args[2],
                &["appbox", "platform", "check", args[3].as_str()],
            )
        }
        Some("start") if (5..=6).contains(&args.len()) => {
            validate_name("project", &args[3])?;
            validate_target(&args[4])?;
            if let Some(profile) = args.get(5) {
                validate_name("profile", profile)?;
            }
            let mut command = vec![
                "appbox".to_owned(),
                "start".to_owned(),
                args[3].clone(),
                args[4].clone(),
            ];
            if let Some(profile) = args.get(5) {
                command.push(profile.clone());
            }
            start_session(config_dir, ssh, &args[2], &command)
        }
        Some("list") if args.len() == 3 => run_text(config_dir, ssh, &args[2], &["appbox", "list"]),
        Some("takeover") if args.len() == 4 => {
            validate_session(&args[3])?;
            start_session(
                config_dir,
                ssh,
                &args[2],
                &["appbox".to_owned(), "takeover".to_owned(), args[3].clone()],
            )
        }
        Some("stop") if args.len() == 4 => {
            validate_session(&args[3])?;
            run_text(
                config_dir,
                ssh,
                &args[2],
                &["appbox", "stop", args[3].as_str()],
            )
        }
        Some("screenshot") if args.len() == 5 => {
            screenshot(config_dir, ssh, &args[2], &args[3], Path::new(&args[4]))
        }
        Some("control") if args.len() >= 5 => control(config_dir, ssh, args),
        _ => Err(usage().into()),
    }
}

fn usage() -> &'static str {
    "usage: appbox remote hosts | check HOST [android|vm] | start HOST PROJECT_ID URL_OR_ABS_STATIC_DIR [PROFILE_NAME] | list HOST | takeover HOST SESSION_ID | stop HOST SESSION_ID | screenshot HOST SESSION_ID OUTPUT | control HOST SESSION_ID click X Y | control HOST SESSION_ID type TEXT | control HOST SESSION_ID record|finish|snapshot|events"
}

fn config_dir() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("XDG_CONFIG_HOME") {
        let path = PathBuf::from(path);
        if !path.is_absolute() {
            return Err("XDG_CONFIG_HOME must be an absolute path".into());
        }
        return Ok(path);
    }
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("no HOME")?);
    if !home.is_absolute() {
        return Err("HOME must be an absolute path".into());
    }
    Ok(home.join(".config"))
}

fn authorized_hosts(config_dir: &Path) -> Result<Vec<String>> {
    let path = config_dir.join("appbox").join(HOSTS_FILE);
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                format!(
                    "no authorized remote hosts; add SSH aliases to {}",
                    path.display()
                )
            } else {
                format!("cannot inspect {}: {error}", path.display())
            }
        })?;
    let metadata = file.metadata()?;
    if !metadata.file_type().is_file() {
        return Err(format!("{} must be a regular file", path.display()).into());
    }
    if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o022 != 0 {
        return Err(format!(
            "{} must be owned by the current user and not writable by group or others",
            path.display()
        )
        .into());
    }

    let mut hosts = Vec::new();
    for (line_number, line) in BufReader::new(file).lines().enumerate() {
        let line = line?;
        let host = line.trim();
        if host.is_empty() || host.starts_with('#') {
            continue;
        }
        validate_host_alias(host)
            .map_err(|error| format!("{}:{}: {error}", path.display(), line_number + 1))?;
        if hosts.iter().any(|configured| configured == host) {
            return Err(format!(
                "{}:{}: duplicate SSH alias {host}",
                path.display(),
                line_number + 1
            )
            .into());
        }
        hosts.push(host.to_owned());
    }
    if hosts.is_empty() {
        return Err(format!("{} contains no SSH aliases", path.display()).into());
    }
    Ok(hosts)
}

fn validate_host_alias(host: &str) -> Result<()> {
    Ok(validate_name("SSH alias", host)?)
}

fn authorized_host<'a>(config_dir: &Path, requested: &'a str) -> Result<&'a str> {
    validate_host_alias(requested)?;
    if authorized_hosts(config_dir)?
        .iter()
        .any(|host| host == requested)
    {
        Ok(requested)
    } else {
        Err(format!(
            "SSH alias {requested} is not authorized in {}",
            config_dir.join("appbox").join(HOSTS_FILE).display()
        )
        .into())
    }
}

fn validate_target(target: &str) -> Result<()> {
    if target.starts_with("http://") || target.starts_with("https://") {
        let url = url::Url::parse(target)?;
        if !url.username().is_empty() || url.password().is_some() {
            return Err("credentials in URL unsupported".into());
        }
    } else if !Path::new(target).is_absolute() {
        return Err("start requires an HTTP(S) URL or an absolute worker path".into());
    }
    Ok(())
}

fn validate_session(session: &str) -> Result<()> {
    validate_name("session", session)?;
    if !session.starts_with("local-") {
        return Err("remote session ID must start with local-".into());
    }
    Ok(())
}

fn shell_quote(argument: &str) -> String {
    format!("'{}'", argument.replace('\'', "'\\''"))
}

fn shell_command(arguments: &[String]) -> String {
    arguments
        .iter()
        .map(|argument| shell_quote(argument))
        .collect::<Vec<_>>()
        .join(" ")
}

fn execute_ssh(ssh: &OsStr, host: &str, command: &str) -> Result<Output> {
    let output = Command::new(ssh)
        .args([
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "ServerAliveInterval=5",
            "-o",
            "ServerAliveCountMax=2",
        ])
        .arg(host)
        .arg(command)
        .output()?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if detail.is_empty() {
            return Err(format!("SSH command on {host} failed with {}", output.status).into());
        }
        return Err(format!("SSH command on {host} failed: {detail}").into());
    }
    Ok(output)
}

fn run_remote(config_dir: &Path, ssh: &OsStr, host: &str, arguments: &[String]) -> Result<Output> {
    let host = authorized_host(config_dir, host)?;
    execute_ssh(ssh, host, &shell_command(arguments))
}

fn run_text(config_dir: &Path, ssh: &OsStr, host: &str, arguments: &[&str]) -> Result<()> {
    let command = arguments
        .iter()
        .map(|part| (*part).to_owned())
        .collect::<Vec<_>>();
    let output = run_remote(config_dir, ssh, host, &command)?;
    std::io::stdout().write_all(&output.stdout)?;
    Ok(())
}

fn start_session(config_dir: &Path, ssh: &OsStr, host: &str, command: &[String]) -> Result<()> {
    let output = run_remote(config_dir, ssh, host, command)?;
    let session = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    validate_session(&session).map_err(|_| "remote appbox returned an invalid session ID")?;
    println!("{session}");
    Ok(())
}

fn control(config_dir: &Path, ssh: &OsStr, args: &[String]) -> Result<()> {
    validate_session(&args[3])?;
    let action = args[4].as_str();
    let action_args = &args[5..];
    match (action, action_args) {
        ("click", [x, y]) if x.parse::<u32>().is_ok() && y.parse::<u32>().is_ok() => {}
        ("type", [_]) => {}
        ("record" | "finish" | "snapshot" | "events", []) => {}
        _ => return Err("invalid remote control action".into()),
    }

    let mut command = vec!["appbox".to_owned(), action.to_owned(), args[3].clone()];
    command.extend_from_slice(action_args);
    let output = run_remote(config_dir, ssh, &args[2], &command)?;
    std::io::stdout().write_all(&output.stdout)?;
    Ok(())
}

fn screenshot(
    config_dir: &Path,
    ssh: &OsStr,
    host: &str,
    session: &str,
    output_path: &Path,
) -> Result<()> {
    validate_session(session)?;
    let host = authorized_host(config_dir, host)?;
    let command = format!(
        r#"umask 077
dir=$(mktemp -d /tmp/appbox-screenshot.XXXXXXXXXX) || exit 1
trap 'rm -f -- "$dir/screen.png"; rmdir -- "$dir"' EXIT
trap 'exit 1' HUP INT TERM
appbox screenshot {} "$dir/screen.png" && cat -- "$dir/screen.png""#,
        shell_quote(session)
    );
    let bytes = execute_ssh(ssh, host, &command)?.stdout;
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("remote appbox did not return a PNG screenshot".into());
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(output_path)?;
    file.write_all(&bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let count = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "appbox-remote-test-{}-{timestamp}-{count}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn configure_host(root: &Path, host: &str) {
        let appbox_dir = root.join("appbox");
        fs::create_dir_all(&appbox_dir).unwrap();
        let hosts_file = appbox_dir.join(HOSTS_FILE);
        fs::write(hosts_file, format!("{host}\n")).unwrap();
        fs::set_permissions(
            appbox_dir.join(HOSTS_FILE),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }

    fn mock_ssh(path: &Path, capture: &Path) {
        let script = format!(
            "#!/bin/sh\nprintf '%s' \"${{11}}\" > {}\nprintf 'local-0123456789abcdef\\n'\n",
            shell_quote(capture.to_str().unwrap())
        );
        fs::write(path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn authorized_remote_start_quotes_arguments_through_mock_ssh() {
        let temp = TestDirectory::new();
        let ssh = temp.0.join("ssh-mock");
        let capture = temp.0.join("remote-command");
        configure_host(&temp.0, "test-worker");
        mock_ssh(&ssh, &capture);

        let target = "/srv/example/a'; printf unexpected; '";
        let args = vec![
            "remote".to_owned(),
            "start".to_owned(),
            "test-worker".to_owned(),
            "demo".to_owned(),
            target.to_owned(),
        ];
        run_with(&args, &temp.0, ssh.as_os_str()).unwrap();

        let command = fs::read_to_string(capture).unwrap();
        let expected = shell_command(&[
            "appbox".to_owned(),
            "start".to_owned(),
            "demo".to_owned(),
            target.to_owned(),
        ]);
        assert_eq!(command, expected);
        assert!(command.contains("'\\''"));
    }

    #[test]
    fn unauthorized_alias_is_rejected_before_mock_ssh_runs() {
        let temp = TestDirectory::new();
        let ssh = temp.0.join("ssh-mock");
        let capture = temp.0.join("remote-command");
        configure_host(&temp.0, "allowed-worker");
        mock_ssh(&ssh, &capture);

        let args = vec![
            "remote".to_owned(),
            "list".to_owned(),
            "other-worker".to_owned(),
        ];
        assert!(run_with(&args, &temp.0, ssh.as_os_str()).is_err());
        assert!(!capture.exists());
    }
}
