use crate::local::{Result, root, unique};
use crate::runtime::validate_name;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Map, Value, json};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::Path;

const USAGE: &str = "usage: appbox team add NAME PROJECT ROLE | list | revoke NAME";
const TOKEN_PREFIX: &str = "abx_team_";

pub fn run(args: &[String]) -> Result<()> {
    match args {
        [team, action, name, project, role] if team == "team" && action == "add" => {
            let token = add(&root()?.join("team"), name, project, role)?;
            writeln!(io::stdout().lock(), "{token}")?;
        }
        [team, action] if team == "team" && action == "list" => {
            list(&root()?.join("team"), &mut io::stdout().lock())?;
        }
        [team, action, name] if team == "team" && action == "revoke" => {
            revoke(&root()?.join("team"), name)?;
        }
        [team, action] if team == "team" && matches!(action.as_str(), "--help" | "-h") => {
            println!("{USAGE}");
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

pub fn authenticate(token: &str) -> Result<Option<(String, String, String)>> {
    if !valid_token(token) {
        return Ok(None);
    }
    authenticate_in(&root()?.join("team"), token)
}

fn valid_token(token: &str) -> bool {
    token.strip_prefix(TOKEN_PREFIX).is_some_and(|secret| {
        secret.len() == 43
            && secret
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    })
}

fn authenticate_in(dir: &Path, token: &str) -> Result<Option<(String, String, String)>> {
    let members = read_members(dir)?;
    Ok(members.iter().find_map(|(name, member)| {
        (member["token"] == token).then(|| {
            (
                name.clone(),
                member["project_id"].as_str().unwrap().to_owned(),
                member["role"].as_str().unwrap().to_owned(),
            )
        })
    }))
}

fn validate_member(name: &str, project: &str, role: &str) -> Result<()> {
    validate_name("member name", name)?;
    validate_name("project", project)?;
    if !matches!(role, "viewer" | "controller" | "operator") {
        return Err("team role must be viewer, controller, or operator".into());
    }
    Ok(())
}

fn add(dir: &Path, name: &str, project: &str, role: &str) -> Result<String> {
    validate_member(name, project, role)?;
    let _lock = lock_members(dir)?;
    let mut members = read_members(dir)?;
    if members.contains_key(name) {
        return Err(format!("team member already exists: {name}").into());
    }

    let mut secret = [0u8; 32];
    File::open("/dev/urandom")?.read_exact(&mut secret)?;
    let token = format!("{TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(secret));
    members.insert(
        name.to_owned(),
        json!({ "project_id": project, "role": role, "token": token }),
    );
    write_members(dir, &members)?;
    Ok(token)
}

fn revoke(dir: &Path, name: &str) -> Result<()> {
    validate_name("member name", name)?;
    let _lock = lock_members(dir)?;
    let mut members = read_members(dir)?;
    if members.remove(name).is_none() {
        return Err(format!("unknown team member: {name}").into());
    }
    write_members(dir, &members)
}

fn list(dir: &Path, output: &mut impl Write) -> Result<()> {
    let members = read_members(dir)?;
    writeln!(output, "NAME\tPROJECT_ID\tROLE")?;
    for (name, member) in members {
        writeln!(
            output,
            "{name}\t{}\t{}",
            member["project_id"].as_str().unwrap(),
            member["role"].as_str().unwrap(),
        )?;
    }
    Ok(())
}

fn owned_and_private(metadata: &fs::Metadata) -> bool {
    metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o077 == 0
}

fn private_dir_exists(dir: &Path) -> Result<bool> {
    match fs::symlink_metadata(dir) {
        Ok(metadata) if metadata.is_dir() && owned_and_private(&metadata) => Ok(true),
        Ok(_) => Err("team directory must be private and owned by the current user".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn check_private_file(file: &File) -> Result<()> {
    let metadata = file.metadata()?;
    if !metadata.is_file() || !owned_and_private(&metadata) {
        return Err(
            "team configuration files must be private and owned by the current user".into(),
        );
    }
    Ok(())
}

fn lock_members(dir: &Path) -> Result<File> {
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    if !private_dir_exists(dir)? {
        return Err("team directory disappeared".into());
    }
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join("members.lock"))?;
    check_private_file(&lock)?;
    lock.lock()?;
    Ok(lock)
}

fn read_members(dir: &Path) -> Result<Map<String, Value>> {
    if !private_dir_exists(dir)? {
        return Ok(Map::new());
    }
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join("members.json"))
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(error) => return Err(error.into()),
    };
    check_private_file(&file)?;
    let members: Map<String, Value> = serde_json::from_reader(io::BufReader::new(file))
        .map_err(|_| "invalid team configuration")?;
    for (name, member) in &members {
        let project = member["project_id"]
            .as_str()
            .ok_or("invalid team project")?;
        let role = member["role"].as_str().ok_or("invalid team role")?;
        validate_member(name, project, role)?;
        if !member["token"].as_str().is_some_and(valid_token) {
            return Err("invalid team token".into());
        }
    }
    Ok(members)
}

fn write_members(dir: &Path, members: &Map<String, Value>) -> Result<()> {
    let temporary = dir.join(format!(".members-{}.tmp", unique()?));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let result = (|| {
        serde_json::to_writer_pretty(&mut file, members)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        fs::rename(&temporary, dir.join("members.json"))?;
        File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::PathBuf;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("appbox-team-test-{}", unique().unwrap()));
            DirBuilder::new().mode(0o700).create(&path).unwrap();
            Self(path)
        }

        fn team(&self) -> PathBuf {
            self.0.join("team")
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn grant_lifecycle_and_listing() {
        let dir = TestDir::new();
        let team = dir.team();
        assert_eq!(authenticate_in(&team, "").unwrap(), None);
        let alice = add(&team, "alice", "demo", "viewer").unwrap();
        let bob = add(&team, "bob", "demo", "controller").unwrap();
        let clara = add(&team, "clara", "other", "operator").unwrap();
        assert!(valid_token(&alice));
        assert_ne!(alice, bob);
        assert_ne!(bob, clara);
        assert_eq!(
            authenticate_in(&team, &alice).unwrap(),
            Some(("alice".into(), "demo".into(), "viewer".into()))
        );
        assert_eq!(
            authenticate_in(&team, &clara).unwrap(),
            Some(("clara".into(), "other".into(), "operator".into()))
        );
        assert!(add(&team, "alice", "other", "operator").is_err());
        let mut output = Vec::new();
        list(&team, &mut output).unwrap();
        assert_eq!(
            output,
            b"NAME\tPROJECT_ID\tROLE\nalice\tdemo\tviewer\nbob\tdemo\tcontroller\nclara\tother\toperator\n"
        );
        revoke(&team, "alice").unwrap();
        assert_eq!(authenticate_in(&team, &alice).unwrap(), None);
        assert!(authenticate_in(&team, &bob).unwrap().is_some());
        assert!(revoke(&team, "alice").is_err());
        let replacement = add(&team, "alice", "demo", "viewer").unwrap();
        assert_ne!(replacement, alice);
        assert_eq!(authenticate_in(&team, &alice).unwrap(), None);
    }

    #[test]
    fn rejects_invalid_grants() {
        let dir = TestDir::new();
        let team = dir.team();
        assert!(add(&team, "../alice", "demo", "viewer").is_err());
        assert!(add(&team, "alice", "demo/other", "viewer").is_err());
        assert!(add(&team, "alice", "demo", "owner").is_err());
        assert!(!team.exists());
    }

    #[test]
    fn rejects_public_files_and_symlinks() {
        let dir = TestDir::new();
        let team = dir.team();
        let token = add(&team, "alice", "demo", "viewer").unwrap();
        let members = team.join("members.json");
        assert_eq!(fs::metadata(&team).unwrap().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&members).unwrap().mode() & 0o777, 0o600);
        fs::set_permissions(&members, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(authenticate_in(&team, &token).is_err());
        assert!(revoke(&team, "alice").is_err());
        fs::set_permissions(&members, fs::Permissions::from_mode(0o600)).unwrap();
        let elsewhere = dir.0.join("elsewhere");
        fs::rename(&members, &elsewhere).unwrap();
        symlink(&elsewhere, &members).unwrap();
        assert!(authenticate_in(&team, &token).is_err());
        fs::remove_file(&members).unwrap();
        fs::rename(&elsewhere, &members).unwrap();
        fs::set_permissions(&team, fs::Permissions::from_mode(0o750)).unwrap();
        assert!(authenticate_in(&team, &token).is_err());
    }

    #[test]
    fn concurrent_additions_keep_both_grants() {
        let dir = TestDir::new();
        let team = dir.team();
        let (alice, bob) = std::thread::scope(|scope| {
            let alice = scope.spawn(|| add(&team, "alice", "demo", "viewer").unwrap());
            let bob = scope.spawn(|| add(&team, "bob", "other", "operator").unwrap());
            (alice.join().unwrap(), bob.join().unwrap())
        });
        assert!(authenticate_in(&team, &alice).unwrap().is_some());
        assert!(authenticate_in(&team, &bob).unwrap().is_some());
    }
}
