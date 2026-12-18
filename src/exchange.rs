use crate::local::{Result, root};
use crate::runtime::validate_name;
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const GIB: u64 = 1024 * 1024 * 1024;
pub(crate) const PROJECT_LIMIT: u64 = 2 * GIB;
const TOTAL_LIMIT: u64 = 4 * GIB;
pub(crate) const FILE_LIMIT: u64 = 512 * 1024 * 1024;
const TTL: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_FILES: usize = 200;

pub fn run(args: &[String]) -> Result<()> {
    match args {
        [cmd, project] if cmd == "list" => list_command(project),
        [cmd, project] if cmd == "clear" => {
            clear(project)?;
            Ok(())
        }
        [cmd, project] if cmd == "path" => {
            println!("{}", project_dir(project)?.display());
            Ok(())
        }
        [cmd, project, source, rest @ ..] if cmd == "put" => {
            let (name, overwrite) = match rest {
                [] => (None, false),
                [flag] if flag == "--force" => (None, true),
                [name] if name != "--force" => (Some(name.as_str()), false),
                [name, flag] if flag == "--force" && name != "--force" => {
                    (Some(name.as_str()), true)
                }
                _ => {
                    return Err(
                        "usage: appbox exchange put PROJECT SOURCE [NAME] [--force]".into(),
                    );
                }
            };
            let item = put(project, Path::new(source), name, overwrite)?;
            println!("{}", item["name"].as_str().unwrap_or_default());
            Ok(())
        }
        [cmd, project, name, output] if cmd == "get" => {
            let (_, mut input, _) = open(project, name)?;
            let output = Path::new(output);
            if let Some(parent) = output
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                fs::create_dir_all(parent)?;
            }
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(output)?;
            std::io::copy(&mut input, &mut file)?;
            file.sync_all()?;
            Ok(())
        }
        [cmd, project, name] if cmd == "remove" => {
            remove(project, name)?;
            Ok(())
        }
        _ => Err("usage: appbox exchange list|clear|path PROJECT | put PROJECT SOURCE [NAME] [--force] | get PROJECT NAME OUTPUT | remove PROJECT NAME".into()),
    }
}

fn list_command(project: &str) -> Result<()> {
    println!("NAME\tSIZE\tMODIFIED");
    for item in list(project)? {
        println!(
            "{}\t{}\t{}",
            item["name"].as_str().unwrap_or("-"),
            item["size"].as_u64().unwrap_or_default(),
            item["modified"].as_u64().unwrap_or_default()
        );
    }
    Ok(())
}

pub(crate) fn project_dir(project: &str) -> Result<PathBuf> {
    validate_name("project", project).map_err(|error| error.to_string())?;
    Ok(root()?.join("exchange").join(project))
}

pub(crate) fn ensure_project_dir(project: &str) -> Result<PathBuf> {
    let directory = project_dir(project)?;
    fs::create_dir_all(&directory)?;
    Ok(directory)
}

pub(crate) fn list(project: &str) -> Result<Vec<Value>> {
    let directory = project_dir(project)?;
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut items = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.starts_with('.') || validate_file_name(&name).is_err() {
            continue;
        }
        let metadata = match fs::symlink_metadata(entry.path()) {
            Ok(metadata) if metadata.file_type().is_file() => metadata,
            _ => continue,
        };
        items.push(json!({
            "name": name,
            "size": metadata.len(),
            "modified": modified_seconds(&metadata),
        }));
    }
    items.sort_by(|left, right| right["name"].as_str().cmp(&left["name"].as_str()));
    Ok(items)
}

pub(crate) fn put(
    project: &str,
    source: &Path,
    name: Option<&str>,
    overwrite: bool,
) -> Result<Value> {
    let name = match name {
        Some(name) => {
            validate_file_name(name)?;
            name.to_owned()
        }
        None => source
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("source file name must be UTF-8")?
            .to_owned(),
    };
    validate_file_name(&name)?;
    let metadata = fs::symlink_metadata(source)
        .map_err(|error| format!("cannot access {}: {error}", source.display()))?;
    if !metadata.file_type().is_file() {
        return Err("exchange source must be a regular file".into());
    }
    if metadata.len() > FILE_LIMIT {
        return Err(format!(
            "exchange file must be at most {} MiB",
            FILE_LIMIT / (1024 * 1024)
        )
        .into());
    }
    let mut input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(source)?;
    put_reader(project, &name, &mut input, metadata.len(), overwrite)
}

fn put_reader(
    project: &str,
    name: &str,
    input: &mut impl Read,
    size: u64,
    overwrite: bool,
) -> Result<Value> {
    let directory = ensure_project_dir(project)?;
    sweep_project(project)?;
    let target = directory.join(name);
    if !overwrite && fs::symlink_metadata(&target).is_ok() {
        return Err(format!("exchange file already exists: {name}").into());
    }
    let temporary = directory.join(format!(".{name}.{}.part", crate::local::unique()?));
    let result = (|| -> Result<()> {
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        let copied = std::io::copy(&mut input.take(size + 1), &mut output)?;
        if copied != size {
            return Err("exchange source changed while it was copied".into());
        }
        output.sync_all()?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    if let Err(error) = commit(project, name, &temporary, size, overwrite) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    exchange_item(name, size)
}

fn commit(project: &str, name: &str, temporary: &Path, size: u64, overwrite: bool) -> Result<()> {
    let directory = project_dir(project)?;
    let target = directory.join(name);
    let _lock = lock_root()?;
    if !overwrite && fs::symlink_metadata(&target).is_ok() {
        return Err(format!("exchange file already exists: {name}").into());
    }
    make_room(project, size, &[temporary, &target])?;
    fs::rename(temporary, &target)?;
    File::open(&directory)?.sync_all()?;
    Ok(())
}

fn lock_root() -> Result<File> {
    let directory = root()?.join("exchange");
    fs::create_dir_all(&directory)?;
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(directory.join(".lock"))?;
    lock.lock()?;
    Ok(lock)
}

fn exchange_item(name: &str, size: u64) -> Result<Value> {
    Ok(json!({
        "name": name,
        "size": size,
        "modified": SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    }))
}

pub(crate) fn put_stream(
    project: &str,
    name: &str,
    input: &mut impl Read,
    overwrite: bool,
) -> Result<Value> {
    validate_file_name(name)?;
    let directory = ensure_project_dir(project)?;
    sweep_project(project)?;
    let target = directory.join(name);
    if !overwrite && fs::symlink_metadata(&target).is_ok() {
        return Err(format!("exchange file already exists: {name}").into());
    }
    let temporary = directory.join(format!(".{name}.{}.part", crate::local::unique()?));
    let result = (|| -> Result<u64> {
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        let mut limited = input.take(FILE_LIMIT + 1);
        let size = std::io::copy(&mut limited, &mut output)?;
        if size > FILE_LIMIT {
            return Err(format!(
                "exchange file must be at most {} MiB",
                FILE_LIMIT / (1024 * 1024)
            )
            .into());
        }
        output.sync_all()?;
        Ok(size)
    })();
    let size = match result {
        Ok(size) => size,
        Err(error) => {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
    };
    if let Err(error) = commit(project, name, &temporary, size, overwrite) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    exchange_item(name, size)
}

pub(crate) fn open(project: &str, name: &str) -> Result<(PathBuf, File, u64)> {
    open_optional(project, name)?.ok_or_else(|| format!("exchange file not found: {name}").into())
}

pub(crate) fn open_optional(project: &str, name: &str) -> Result<Option<(PathBuf, File, u64)>> {
    validate_file_name(name)?;
    let path = project_dir(project)?.join(name);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!("cannot access exchange file {name}: {error}").into());
        }
    };
    if !metadata.file_type().is_file() || metadata.len() > FILE_LIMIT {
        return Err("invalid exchange file".into());
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)?;
    Ok(Some((path, file, metadata.len())))
}

pub(crate) fn remove(project: &str, name: &str) -> Result<()> {
    validate_file_name(name)?;
    let path = project_dir(project)?.join(name);
    let metadata = fs::symlink_metadata(&path)
        .map_err(|error| format!("cannot access exchange file {name}: {error}"))?;
    if !metadata.file_type().is_file() {
        return Err("exchange entry must be a regular file".into());
    }
    fs::remove_file(path)?;
    Ok(())
}

pub(crate) fn clear(project: &str) -> Result<()> {
    let directory = project_dir(project)?;
    match fs::symlink_metadata(&directory) {
        Ok(metadata) if metadata.file_type().is_dir() => fs::remove_dir_all(&directory)?,
        Ok(_) => return Err("exchange project path must be a directory".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

pub(crate) fn sweep() -> Result<()> {
    let root = root()?.join("exchange");
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some(project) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if validate_name("project", &project).is_err() || !entry.file_type()?.is_dir() {
            continue;
        }
        files.extend(project_files(&project, &entry.path())?);
        sweep_project(&project)?;
    }
    files.sort_by_key(|item| item.modified);
    let mut total = files.iter().map(|item| item.size).sum::<u64>();
    for item in files {
        if total <= TOTAL_LIMIT {
            break;
        }
        if item.temporary {
            continue;
        }
        if fs::symlink_metadata(&item.path).is_ok_and(|metadata| metadata.file_type().is_file()) {
            fs::remove_file(&item.path)?;
            total = total.saturating_sub(item.size);
        }
    }
    Ok(())
}

pub(crate) fn sweep_project(project: &str) -> Result<()> {
    let directory = project_dir(project)?;
    let mut files = match project_files(project, &directory) {
        Ok(files) => files,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    files.sort_by_key(|item| item.modified);
    let mut total = files.iter().map(|item| item.size).sum::<u64>();
    let mut count = files.iter().filter(|item| !item.temporary).count();
    for item in files {
        let expired = item.modified.elapsed().is_ok_and(|elapsed| elapsed > TTL);
        let over = !item.temporary && (total > PROJECT_LIMIT || count > MAX_FILES);
        if !expired && !over {
            continue;
        }
        if fs::symlink_metadata(&item.path).is_ok_and(|metadata| metadata.file_type().is_file()) {
            fs::remove_file(&item.path)?;
            total = total.saturating_sub(item.size);
            if !item.temporary {
                count = count.saturating_sub(1);
            }
        }
    }
    Ok(())
}

fn make_room(project: &str, size: u64, exclude: &[&Path]) -> Result<()> {
    let directory = project_dir(project)?;
    let mut files = match project_files(project, &directory) {
        Ok(files) => files,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error.into()),
    };
    files.retain(|item| !exclude.contains(&item.path.as_path()));
    let mut total = files.iter().map(|item| item.size).sum::<u64>();
    let mut count = files.iter().filter(|item| !item.temporary).count();
    if total.saturating_add(size) <= PROJECT_LIMIT && count < MAX_FILES {
        return make_global_room(size, exclude);
    }
    files.sort_by_key(|item| item.modified);
    for item in files {
        if total.saturating_add(size) <= PROJECT_LIMIT && count < MAX_FILES {
            break;
        }
        if item.temporary {
            continue;
        }
        if fs::symlink_metadata(&item.path).is_ok_and(|metadata| metadata.file_type().is_file()) {
            fs::remove_file(&item.path)?;
            total = total.saturating_sub(item.size);
            count = count.saturating_sub(1);
        }
    }
    if total.saturating_add(size) > PROJECT_LIMIT {
        return Err(format!(
            "project exchange quota exceeded ({} bytes used, {} bytes allowed)",
            total, PROJECT_LIMIT
        )
        .into());
    }
    make_global_room(size, exclude)
}

fn make_global_room(size: u64, exclude: &[&Path]) -> Result<()> {
    let mut files = all_project_files(exclude)?;
    let mut total = files.iter().map(|item| item.size).sum::<u64>();
    if total.saturating_add(size) <= TOTAL_LIMIT {
        return Ok(());
    }
    files.sort_by_key(|item| item.modified);
    for item in files {
        if total.saturating_add(size) <= TOTAL_LIMIT {
            break;
        }
        if item.temporary {
            continue;
        }
        if fs::symlink_metadata(&item.path).is_ok_and(|metadata| metadata.file_type().is_file()) {
            fs::remove_file(&item.path)?;
            total = total.saturating_sub(item.size);
        }
    }
    if total.saturating_add(size) > TOTAL_LIMIT {
        return Err(format!(
            "global exchange quota exceeded ({} bytes used, {} bytes allowed)",
            total, TOTAL_LIMIT
        )
        .into());
    }
    Ok(())
}

fn all_project_files(exclude: &[&Path]) -> Result<Vec<ProjectFile>> {
    let root = root()?.join("exchange");
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some(project) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if validate_name("project", &project).is_err() || !entry.file_type()?.is_dir() {
            continue;
        }
        files.extend(project_files(&project, &entry.path())?);
    }
    files.retain(|item| !exclude.contains(&item.path.as_path()));
    Ok(files)
}

struct ProjectFile {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
    temporary: bool,
}

fn project_files(project: &str, directory: &Path) -> std::io::Result<Vec<ProjectFile>> {
    validate_name("project", project)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
    let mut files = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let metadata = match fs::symlink_metadata(entry.path()) {
            Ok(metadata) if metadata.file_type().is_file() => metadata,
            _ => continue,
        };
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let temporary = name.starts_with('.') && name.ends_with(".part");
        if !temporary && validate_file_name(&name).is_err() {
            continue;
        }
        files.push(ProjectFile {
            path: entry.path(),
            size: metadata.len(),
            modified: metadata.modified().unwrap_or(UNIX_EPOCH),
            temporary,
        });
    }
    Ok(files)
}

pub(crate) fn validate_file_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 128
        || name.starts_with('.')
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.chars().any(char::is_control)
    {
        return Err(
            "exchange file name must be 1-128 characters without paths or control characters"
                .into(),
        );
    }
    Ok(())
}

fn modified_seconds(metadata: &fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exchange_names_and_listing_are_restricted() -> Result<()> {
        for name in ["../x", ".lock", "a/b", "a\\b", "", "bad\n"] {
            assert!(validate_file_name(name).is_err(), "{name}");
        }
        assert!(validate_file_name("report.pdf").is_ok());
        assert!(validate_file_name("中文 文件.txt").is_ok());

        let root =
            std::env::temp_dir().join(format!("appbox-exchange-{}", crate::local::unique()?));
        fs::create_dir_all(&root)?;
        fs::write(root.join("keep.txt"), b"hello")?;
        fs::write(root.join(".download.part"), b"partial")?;
        fs::create_dir(root.join("nested"))?;
        std::os::unix::fs::symlink(root.join("keep.txt"), root.join("link.txt"))?;
        let files = project_files("demo", &root)?;
        assert_eq!(files.len(), 2);
        assert!(files.iter().any(|item| item.temporary));
        assert!(!files.iter().any(|item| item.path.ends_with("link.txt")));
        let _ = fs::remove_dir_all(root);
        Ok(())
    }
}
