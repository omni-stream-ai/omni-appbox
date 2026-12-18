use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const IMAGE: &str = "appbox-browser:dev";
const LABEL_MANAGED: &str = "io.appbox.managed";
const LABEL_KIND: &str = "io.appbox.kind";
const LABEL_PROJECT: &str = "io.appbox.project";
const LABEL_PROFILE: &str = "io.appbox.profile";
const LABEL_SESSION: &str = "io.appbox.session";

static SESSION_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn run(args: &[String]) -> Result<(), String> {
    let command = args.first().map(String::as_str).ok_or_else(usage)?;
    match command {
        "start" => start(&args[1..]),
        "list" => {
            expect_arity(&args[1..], 0, "list")?;
            list()
        }
        "stop" => {
            expect_arity(&args[1..], 1, "stop SESSION_ID")?;
            stop(&args[1])
        }
        "screenshot" => {
            expect_arity(&args[1..], 2, "screenshot SESSION_ID OUTPUT")?;
            screenshot(&args[1], Path::new(&args[2]))
        }
        "click" => {
            expect_arity(&args[1..], 3, "click SESSION_ID X Y")?;
            click(&args[1], &args[2], &args[3])
        }
        "type" => {
            expect_arity(&args[1..], 2, "type SESSION_ID TEXT")?;
            type_text(&args[1], &args[2])
        }
        _ => Err(usage()),
    }
}

fn usage() -> String {
    "usage: appbox start PROJECT_ID ABS_STATIC_DIR [PROFILE_NAME] | list | stop SESSION_ID | screenshot SESSION_ID OUTPUT | click SESSION_ID X Y | type SESSION_ID TEXT".to_string()
}

fn expect_arity(args: &[String], wanted: usize, syntax: &str) -> Result<(), String> {
    if args.len() == wanted {
        Ok(())
    } else {
        Err(format!("usage: appbox {syntax}"))
    }
}

fn start(args: &[String]) -> Result<(), String> {
    if !(2..=3).contains(&args.len()) {
        return Err("usage: appbox start PROJECT_ID ABS_STATIC_DIR [PROFILE_NAME]".to_string());
    }

    let project = &args[0];
    validate_name("project ID", project)?;
    let static_dir = canonical_static_dir(Path::new(&args[1]))?;
    let profile = args.get(2).map(String::as_str);
    if let Some(profile) = profile {
        validate_name("profile name", profile)?;
    }

    let seccomp_args = seccomp_args(
        std::env::var_os("APPBOX_DOCKER_SECCOMP_PROFILE")
            .as_deref()
            .map(Path::new),
        std::env::var("APPBOX_DOCKER_SECCOMP").as_deref() == Ok("unconfined"),
    )?;
    let session = new_session_id();
    let profile_label = profile.unwrap_or("temporary");
    let (container_name, profile_mount) = match profile {
        Some(profile) => {
            let volume = profile_volume_name(project, profile);
            ensure_profile_volume(&volume, project, profile)?;
            (
                profile_container_name(project, profile),
                ProfileMount::Volume(volume),
            )
        }
        None => (format!("appbox-session-{session}"), ProfileMount::Temporary),
    };

    let mut create_args = build_create_args(
        &session,
        project,
        profile_label,
        &container_name,
        &static_dir,
        &profile_mount,
    );
    create_args.splice(create_args.len() - 1..create_args.len() - 1, seccomp_args);
    let output = docker(&create_args)?;
    let container_id = stdout_text(&output, "docker create")?;
    validate_container_id(&container_id)?;

    let start_result = docker(&["start".to_string(), container_id.clone()]).and_then(|_| {
        for _ in 0..60 {
            let status = docker(&[
                "inspect".into(),
                "--format".into(),
                "{{.State.Running}}".into(),
                container_id.clone(),
            ])?;
            if status.stdout.starts_with(b"false") {
                break;
            }
            if docker(&[
                "exec".into(),
                container_id.clone(),
                "xdotool".into(),
                "search".into(),
                "--onlyvisible".into(),
                "--class".into(),
                "chromium".into(),
            ])
            .is_ok()
            {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        let logs = docker(&[
            "logs".into(),
            "--tail".into(),
            "6".into(),
            container_id.clone(),
        ])?;
        let log_text = format!(
            "{}\n{}",
            String::from_utf8_lossy(&logs.stdout),
            String::from_utf8_lossy(&logs.stderr)
        );
        Err(format!(
            "Chromium did not become ready: {}",
            explain_chromium_start_failure(&log_text)
        ))
    });
    if let Err(start_error) = start_result {
        let cleanup = docker(&["rm".to_string(), "-f".to_string(), container_id.clone()]);
        return match cleanup {
            Ok(_) => Err(start_error),
            Err(cleanup_error) => Err(format!(
                "{start_error}; cleanup of container {container_id} also failed: {cleanup_error}"
            )),
        };
    }

    println!("{session}");
    Ok(())
}

pub(crate) fn canonical_static_dir(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err("ABS_STATIC_DIR must be an absolute path".to_string());
    }
    let canonical = fs::canonicalize(path)
        .map_err(|error| format!("cannot access static directory {}: {error}", path.display()))?;
    let metadata = fs::metadata(&canonical).map_err(|error| {
        format!(
            "cannot inspect static directory {}: {error}",
            canonical.display()
        )
    })?;
    if !metadata.is_dir() {
        return Err(format!(
            "static path is not a directory: {}",
            canonical.display()
        ));
    }
    Ok(canonical)
}

enum ProfileMount {
    Temporary,
    Volume(String),
}

fn build_create_args(
    session: &str,
    project: &str,
    profile_label: &str,
    container_name: &str,
    static_dir: &Path,
    profile_mount: &ProfileMount,
) -> Vec<String> {
    let mut args = vec![
        "create".to_string(),
        "--name".to_string(),
        container_name.to_string(),
        "--label".to_string(),
        format!("{LABEL_MANAGED}=true"),
        "--label".to_string(),
        format!("{LABEL_KIND}=session"),
        "--label".to_string(),
        format!("{LABEL_SESSION}={session}"),
        "--label".to_string(),
        format!("{LABEL_PROJECT}={project}"),
        "--label".to_string(),
        format!("{LABEL_PROFILE}={profile_label}"),
        "--hostname".into(),
        "appbox".into(),
        "--network".to_string(),
        "none".to_string(),
        "--memory".to_string(),
        "4g".to_string(),
        "--cpus".to_string(),
        "2".to_string(),
        "--pids-limit".to_string(),
        "512".to_string(),
        "--user".to_string(),
        "1000:1000".to_string(),
        "--env".to_string(),
        "DISPLAY=:99".to_string(),
        "--env".to_string(),
        "HOME=/profile".to_string(),
        "--cap-drop".to_string(),
        "ALL".to_string(),
        "--read-only".to_string(),
        "--init".to_string(),
        "--mount".to_string(),
        format!(
            "type=bind,src={},dst=/project,readonly",
            static_dir.display()
        ),
        "--tmpfs".to_string(),
        "/tmp:rw,nosuid,nodev,size=256m,mode=1777".to_string(),
    ];

    match profile_mount {
        ProfileMount::Temporary => {
            args.push("--tmpfs".to_string());
            args.push("/profile:rw,nosuid,nodev,mode=0700,uid=1000,gid=1000".to_string());
        }
        ProfileMount::Volume(volume) => {
            args.push("--mount".to_string());
            args.push(format!("type=volume,src={volume},dst=/profile"));
        }
    }
    if std::env::var("APPBOX_TRUSTED_STATIC").as_deref() == Ok("1") {
        eprintln!("Warning: Chromium sandbox disabled for trusted offline content only");
        args.extend([
            "--security-opt".into(),
            "no-new-privileges".into(),
            "--env".into(),
            "APPBOX_TRUSTED_STATIC=1".into(),
        ]);
    }
    args.push(IMAGE.to_string());
    args
}

fn seccomp_args(path: Option<&Path>, unconfined: bool) -> Result<Vec<String>, String> {
    let Some(path) = path else {
        return if unconfined {
            eprintln!(
                "Warning: Docker seccomp is unconfined for this explicit AppBox Docker session"
            );
            Ok(vec!["--security-opt".into(), "seccomp=unconfined".into()])
        } else {
            Ok(Vec::new())
        };
    };
    if unconfined {
        return Err(
            "APPBOX_DOCKER_SECCOMP and APPBOX_DOCKER_SECCOMP_PROFILE cannot be used together"
                .into(),
        );
    }
    if !path.is_absolute() {
        return Err("APPBOX_DOCKER_SECCOMP_PROFILE must be an absolute path".into());
    }
    let metadata = fs::metadata(path).map_err(|error| {
        format!(
            "cannot access Docker seccomp profile {}: {error}",
            path.display()
        )
    })?;
    if !metadata.is_file() {
        return Err(format!(
            "Docker seccomp profile is not a regular file: {}",
            path.display()
        ));
    }
    eprintln!(
        "Using explicit Docker seccomp profile {} for this AppBox session",
        path.display()
    );
    let path = path
        .to_str()
        .ok_or("Docker seccomp profile path must be UTF-8")?;
    Ok(vec!["--security-opt".into(), format!("seccomp={path}")])
}

fn ensure_profile_volume(volume: &str, project: &str, profile: &str) -> Result<(), String> {
    let args = vec![
        "volume".to_string(),
        "create".to_string(),
        "--label".to_string(),
        format!("{LABEL_MANAGED}=true"),
        "--label".to_string(),
        format!("{LABEL_KIND}=profile"),
        "--label".to_string(),
        format!("{LABEL_PROJECT}={project}"),
        "--label".to_string(),
        format!("{LABEL_PROFILE}={profile}"),
        volume.to_string(),
    ];
    docker(&args)?;

    let format = format!(
        "{{{{index .Labels \"{LABEL_MANAGED}\"}}}}|{{{{index .Labels \"{LABEL_KIND}\"}}}}|{{{{index .Labels \"{LABEL_PROJECT}\"}}}}|{{{{index .Labels \"{LABEL_PROFILE}\"}}}}"
    );
    let inspect = docker(&[
        "volume".to_string(),
        "inspect".to_string(),
        "--format".to_string(),
        format,
        volume.to_string(),
    ])?;
    let actual = stdout_text(&inspect, "docker volume inspect")?;
    let expected = format!("true|profile|{project}|{profile}");
    if actual != expected {
        return Err(format!(
            "profile volume {volume} exists but is not owned by this AppBox project/profile"
        ));
    }
    Ok(())
}

fn list() -> Result<(), String> {
    let ids = managed_container_ids(None)?;
    println!("SESSION_ID\tPROJECT_ID\tPROFILE\tSTATUS");
    for id in ids {
        let format = format!(
            "{{{{index .Config.Labels \"{LABEL_SESSION}\"}}}}\t{{{{index .Config.Labels \"{LABEL_PROJECT}\"}}}}\t{{{{index .Config.Labels \"{LABEL_PROFILE}\"}}}}\t{{{{.State.Status}}}}"
        );
        let output = docker(&["inspect".to_string(), "--format".to_string(), format, id])?;
        println!("{}", stdout_text(&output, "docker inspect")?);
    }
    Ok(())
}

fn stop(session: &str) -> Result<(), String> {
    let id = resolve_session(session)?;
    let stop_result = docker(&[
        "stop".to_string(),
        "--time".to_string(),
        "10".to_string(),
        id.clone(),
    ]);
    let remove_result = docker(&["rm".to_string(), "-f".to_string(), id.clone()]);
    match (stop_result, remove_result) {
        (_, Ok(_)) => Ok(()),
        (Ok(_), Err(remove_error)) => Err(remove_error),
        (Err(stop_error), Err(remove_error)) => Err(format!(
            "{stop_error}; removal of container {id} also failed: {remove_error}"
        )),
    }
}

fn screenshot(session: &str, output_path: &Path) -> Result<(), String> {
    let id = resolve_session(session)?;
    let output = docker(&[
        "exec".to_string(),
        "--user".to_string(),
        "1000:1000".to_string(),
        "--env".to_string(),
        "DISPLAY=:99".to_string(),
        id,
        "import".to_string(),
        "-window".to_string(),
        "root".to_string(),
        "png:-".to_string(),
    ])?;
    if !output.status.success() {
        return Err(command_failure("docker exec import", &output));
    }
    fs::write(output_path, &output.stdout)
        .map_err(|error| format!("cannot write screenshot {}: {error}", output_path.display()))
}

fn click(session: &str, x: &str, y: &str) -> Result<(), String> {
    let x = parse_coordinate("X", x)?;
    let y = parse_coordinate("Y", y)?;
    let id = resolve_session(session)?;
    docker(&[
        "exec".to_string(),
        "--user".to_string(),
        "1000:1000".to_string(),
        "--env".to_string(),
        "DISPLAY=:99".to_string(),
        id,
        "xdotool".to_string(),
        "mousemove".to_string(),
        x.to_string(),
        y.to_string(),
        "click".to_string(),
        "1".to_string(),
    ])?;
    Ok(())
}

fn type_text(session: &str, text: &str) -> Result<(), String> {
    let id = resolve_session(session)?;
    docker(&[
        "exec".to_string(),
        "--user".to_string(),
        "1000:1000".to_string(),
        "--env".to_string(),
        "DISPLAY=:99".to_string(),
        id,
        "xdotool".to_string(),
        "type".to_string(),
        "--clearmodifiers".to_string(),
        "--delay".to_string(),
        "0".to_string(),
        "--".to_string(),
        text.to_string(),
    ])?;
    Ok(())
}

fn parse_coordinate(label: &str, value: &str) -> Result<u32, String> {
    value
        .parse::<u32>()
        .map_err(|_| format!("{label} must be a non-negative integer"))
}

fn resolve_session(session: &str) -> Result<String, String> {
    validate_name("session ID", session)?;
    let ids = managed_container_ids(Some(session))?;
    let id = match ids.as_slice() {
        [] => return Err(format!("unknown session: {session}")),
        [id] => id.clone(),
        _ => {
            return Err(format!(
                "multiple managed containers claim session {session}"
            ));
        }
    };

    let format = format!(
        "{{{{index .Config.Labels \"{LABEL_MANAGED}\"}}}}|{{{{index .Config.Labels \"{LABEL_KIND}\"}}}}|{{{{index .Config.Labels \"{LABEL_SESSION}\"}}}}"
    );
    let output = docker(&[
        "inspect".to_string(),
        "--format".to_string(),
        format,
        id.clone(),
    ])?;
    let actual = stdout_text(&output, "docker inspect")?;
    if actual != format!("true|session|{session}") {
        return Err(format!(
            "container {id} no longer matches managed session {session}"
        ));
    }
    Ok(id)
}

fn managed_container_ids(session: Option<&str>) -> Result<Vec<String>, String> {
    let mut args = vec![
        "ps".to_string(),
        "-a".to_string(),
        "--filter".to_string(),
        format!("label={LABEL_MANAGED}=true"),
        "--filter".to_string(),
        format!("label={LABEL_KIND}=session"),
    ];
    if let Some(session) = session {
        args.push("--filter".to_string());
        args.push(format!("label={LABEL_SESSION}={session}"));
    }
    args.push("--no-trunc".to_string());
    args.push("--format".to_string());
    args.push("{{.ID}}".to_string());
    let output = docker(&args)?;
    let text = stdout_text_allow_empty(&output, "docker ps")?;
    let mut ids = Vec::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        validate_container_id(line)?;
        ids.push(line.to_string());
    }
    Ok(ids)
}

fn docker(args: &[String]) -> Result<Output, String> {
    let output = Command::new("docker")
        .args(args)
        .output()
        .map_err(|error| format!("failed to run docker: {error}"))?;
    if output.status.success() {
        Ok(output)
    } else {
        Err(command_failure("docker", &output))
    }
}

fn command_failure(program: &str, output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let message = stderr.trim();
    if message.is_empty() {
        format!("{program} failed with {}", output.status)
    } else {
        format!("{program} failed: {message}")
    }
}

fn explain_chromium_start_failure(logs: &str) -> String {
    let trimmed = logs.trim();
    if logs.contains("Failed to move to new namespace")
        || logs.contains("No usable sandbox")
        || logs.contains("Zygote process exited prematurely")
    {
        return format!(
            "Chromium sandbox could not initialize. Check the Docker seccomp profile, user namespaces, and the setuid chrome-sandbox helper. AppBox does not disable the sandbox automatically. Logs: {trimmed}"
        );
    }
    trimmed.to_string()
}

fn stdout_text(output: &Output, operation: &str) -> Result<String, String> {
    let text = stdout_text_allow_empty(output, operation)?;
    if text.is_empty() {
        Err(format!("{operation} returned no output"))
    } else {
        Ok(text)
    }
}

fn stdout_text_allow_empty(output: &Output, operation: &str) -> Result<String, String> {
    if !output.status.success() {
        return Err(command_failure(operation, output));
    }
    let text = std::str::from_utf8(&output.stdout)
        .map_err(|_| format!("{operation} returned non-UTF-8 text"))?;
    Ok(text.trim().to_string())
}

pub(crate) fn validate_name(kind: &str, value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > 64 {
        return Err(format!(
            "{kind} must be 1-64 characters from [A-Za-z0-9_.-]"
        ));
    }
    let mut bytes = value.bytes();
    let first = bytes.next().expect("checked non-empty");
    if !first.is_ascii_alphanumeric()
        || !bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
    {
        return Err(format!(
            "{kind} must start with an ASCII letter or digit and contain only [A-Za-z0-9_.-]"
        ));
    }
    Ok(())
}

fn validate_container_id(value: &str) -> Result<(), String> {
    if (12..=64).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err("docker returned an invalid container ID".to_string())
    }
}

fn profile_volume_name(project: &str, profile: &str) -> String {
    format!("appbox-profile-{}-{project}-{profile}", project.len())
}

fn profile_container_name(project: &str, profile: &str) -> String {
    format!(
        "appbox-profile-writer-{}-{project}-{profile}",
        project.len()
    )
}

fn new_session_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let count = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("s{nanos:x}{:x}{count:x}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_accept_docker_safe_components() {
        for value in ["demo", "Project_2", "profile.v1", "a-b"] {
            assert!(validate_name("name", value).is_ok(), "{value}");
        }
    }

    #[test]
    fn names_reject_unsafe_or_ambiguous_values() {
        for value in ["", "-bad", ".bad", "has/slash", "has space", "ümlaut"] {
            assert!(validate_name("name", value).is_err(), "{value}");
        }
        assert!(validate_name("name", &"a".repeat(65)).is_err());
    }

    #[test]
    fn container_ids_are_hex_and_bounded() {
        assert!(validate_container_id("0123456789ab").is_ok());
        assert!(validate_container_id(&"a".repeat(64)).is_ok());
        assert!(validate_container_id("short").is_err());
        assert!(validate_container_id("0123456789ag").is_err());
    }

    #[test]
    fn coordinates_reject_negative_and_non_numeric_values() {
        assert_eq!(parse_coordinate("X", "0").unwrap(), 0);
        assert_eq!(parse_coordinate("Y", "1920").unwrap(), 1920);
        assert!(parse_coordinate("X", "-1").is_err());
        assert!(parse_coordinate("X", "1.5").is_err());
    }

    #[test]
    fn temporary_create_is_isolated_and_read_only() {
        let args = build_create_args(
            "s123",
            "demo",
            "temporary",
            "appbox-session-s123",
            Path::new("/srv/site"),
            &ProfileMount::Temporary,
        );
        assert_has_pair(&args, "--network", "none");
        assert_has_pair(&args, "--user", "1000:1000");
        assert_has_pair(&args, "--env", "DISPLAY=:99");
        assert_has_pair(&args, "--memory", "4g");
        assert_has_pair(&args, "--cpus", "2");
        assert_has_pair(&args, "--pids-limit", "512");
        assert_has_pair(
            &args,
            "--mount",
            "type=bind,src=/srv/site,dst=/project,readonly",
        );
        assert_has_pair(
            &args,
            "--tmpfs",
            "/profile:rw,nosuid,nodev,mode=0700,uid=1000,gid=1000",
        );
        assert!(args.iter().any(|arg| arg == "--read-only"));
        assert!(!args.iter().any(|arg| arg == "no-new-privileges"));
        assert_eq!(args.last().unwrap(), IMAGE);
    }

    #[test]
    fn sandbox_failures_explain_runtime_requirements() {
        let message = explain_chromium_start_failure(
            "Failed to move to new namespace: Operation not permitted\nzygote exited",
        );
        assert!(message.contains("seccomp profile"));
        assert!(message.contains("does not disable the sandbox"));
    }

    #[test]
    fn seccomp_profile_paths_require_a_regular_absolute_file() {
        assert!(seccomp_args(Some(Path::new("relative.json")), false).is_err());
    }

    #[test]
    fn seccomp_profile_path_is_added_before_the_image() {
        let directory = std::env::temp_dir().join(format!(
            "appbox-seccomp-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).unwrap();
        let profile = directory.join("profile.json");
        fs::write(&profile, "{}").unwrap();
        let args = seccomp_args(Some(&profile), false).unwrap();
        assert_eq!(args[0], "--security-opt");
        assert!(args[1].starts_with("seccomp="));
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn persistent_create_uses_managed_volume_and_writer_name() {
        let args = build_create_args(
            "s123",
            "demo",
            "signed-in",
            &profile_container_name("demo", "signed-in"),
            Path::new("/srv/site"),
            &ProfileMount::Volume(profile_volume_name("demo", "signed-in")),
        );
        assert_has_pair(&args, "--name", "appbox-profile-writer-4-demo-signed-in");
        assert_has_pair(
            &args,
            "--mount",
            "type=volume,src=appbox-profile-4-demo-signed-in,dst=/profile",
        );
        assert!(!args.iter().any(|arg| arg.starts_with("/profile:rw")));
    }

    #[test]
    fn session_ids_are_valid_names_and_differ() {
        let first = new_session_id();
        let second = new_session_id();
        assert_ne!(first, second);
        assert!(validate_name("session ID", &first).is_ok());
        assert!(validate_name("session ID", &second).is_ok());
    }

    fn assert_has_pair(args: &[String], key: &str, value: &str) {
        assert!(
            args.windows(2)
                .any(|window| window[0] == key && window[1] == value),
            "missing {key} {value} in {args:?}"
        );
    }
}
