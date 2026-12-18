use crate::local::{Result, root};
use std::collections::HashSet;
use std::ffi::CString;
use std::fs::{self, File, Metadata, OpenOptions, TryLockError};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const GIB: u64 = 1024 * 1024 * 1024;
const NODE_QUOTA: u64 = 30 * GIB;
const PROJECT_QUOTA: u64 = 12 * GIB;
const MIN_FREE: u64 = GIB;
const SESSION_RESERVATION: u64 = GIB / 2;
const MAX_SESSIONS: usize = 2;
const CACHE_QUOTA: u64 = 10 * GIB;
const RECORDING_QUOTA: u64 = 6 * GIB;
const CACHE_RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const RECORDING_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);
const LEASE_GRACE: Duration = Duration::from_secs(60);
const CACHE_MARKER: &[u8] = b"appbox-cache-v1";
const ADMISSION_LOCK: &str = ".admission.lock";

// There is one local worker per process. An OS lock releases the slot even on a crash.
static RESERVATION: Mutex<Option<File>> = Mutex::new(None);

#[derive(Debug)]
struct StoragePressure(String);

impl std::fmt::Display for StoragePressure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for StoragePressure {}

pub fn run(args: &[String]) -> Result<()> {
    match args {
        [cmd] if cmd == "storage" => report(&root()?),
        [cmd] if cmd == "clean" => clean(&root()?, false),
        [cmd, flag] if cmd == "clean" && flag == "--apply" => clean(&root()?, true),
        _ => Err("usage: appbox storage | clean [--apply]".into()),
    }
}

pub fn admit(project: &str) -> Result<()> {
    let mut reservation = RESERVATION.lock().map_err(|_| "admission lock poisoned")?;
    let path = root()?;
    let slot = if reservation.is_none() {
        Some(reserve_with_cleanup(
            &path,
            MAX_SESSIONS,
            SESSION_RESERVATION,
            MIN_FREE,
            NODE_QUOTA,
        )?)
    } else {
        None
    };
    if enforce_project_quota(&path, project).is_err() {
        let _ = crate::exchange::sweep_project(project);
        clean_project_evidence(&path, project)?;
        enforce_project_quota(&path, project)?;
    }
    if let Some(slot) = slot {
        *reservation = Some(slot);
    }
    Ok(())
}

fn enforce_project_quota(root: &Path, project: &str) -> Result<u64> {
    enforce_project_quota_with_limit(root, project, PROJECT_QUOTA)
}

fn enforce_project_quota_with_limit(root: &Path, project: &str, limit: u64) -> Result<u64> {
    let usage = project_usage_at(root, project)?;
    let required = usage.total.saturating_add(SESSION_RESERVATION);
    if required > limit {
        return Err(StoragePressure(format!(
            "project storage quota exceeded ({required} bytes required, {limit} allowed for {project}; run appbox clean or remove exchange files)"
        ))
        .into());
    }
    Ok(usage.total)
}

fn reserve_with_cleanup(
    path: &Path,
    limit: usize,
    peak: u64,
    floor: u64,
    quota: u64,
) -> Result<File> {
    match reserve(path, limit, peak, floor, quota) {
        Err(error) if error.is::<StoragePressure>() => {
            sweep_at(path)?;
            reserve(path, limit, peak, floor, quota)
        }
        result => result,
    }
}

fn reserve(path: &Path, limit: usize, peak: u64, floor: u64, quota: u64) -> Result<File> {
    let root = open_dir(path)?;
    let path = fd_path(&root);
    let gate = lock_file(&path.join(ADMISSION_LOCK), true)?.ok_or("invalid admission lock")?;
    gate.lock()?;

    let mut active = 0;
    let mut slot = None;
    for index in 0..limit {
        let file = lock_file(&slot_path(&path, index), true)?.ok_or("invalid session slot")?;
        if try_lock(&file)? {
            if slot.is_none() {
                slot = Some(file);
            }
        } else {
            active += 1;
        }
    }
    let slot =
        slot.ok_or_else(|| format!("local session limit reached ({limit} concurrent sessions)"))?;

    // Reserve each peak in full throughout the worker lifetime, including in a crash window.
    let reserved = peak.saturating_mul((active + 1) as u64);
    let disk = disk_space(&root)?;
    let required = floor.saturating_add(reserved);
    if disk.available < required {
        return Err(StoragePressure(format!("insufficient free disk space for a local session ({} bytes available, {required} required)", disk.available)).into());
    }
    check_secondary_floors(&path, mount_id(&path)?)?;
    let used = usage(&path)?.total;
    if used.saturating_add(reserved) > quota {
        return Err(StoragePressure(format!(
            "local storage quota exceeded ({used} bytes used, {reserved} reserved, {quota} allowed)"
        ))
        .into());
    }
    Ok(slot)
}

fn slot_path(root: &Path, index: usize) -> PathBuf {
    root.join(format!(".admission-slot-{index}"))
}

pub fn check_writes() -> Result<()> {
    let base = root()?;
    let directory = open_dir(&base)?;
    let disk = disk_space(&directory)?;
    if disk.available < MIN_FREE {
        return Err("disk free-space floor reached".into());
    }
    check_secondary_floors(&base, mount_id(&fd_path(&directory))?)?;
    let stats = usage(&base)?;
    if stats.total >= NODE_QUOTA || stats.recordings >= RECORDING_QUOTA {
        return Err("evidence or node quota reached".into());
    }
    Ok(())
}

pub fn summary() -> Result<serde_json::Value> {
    let path = root()?;
    let stats = usage(&path)?;
    let disk = disk_space(&open_dir(&path)?)?;
    let recordings_disk = namespace_disk(&path, "recordings", &disk)?;
    let protected = protected_recordings(&path)?;
    let projects = project_names_at(&path)?
        .into_iter()
        .map(|project| {
            project_usage_at(&path, &project)
                .map(|usage| {
                    serde_json::json!({"project":project,"bytes":usage.total,
                        "limit":PROJECT_QUOTA,"profiles":usage.profiles,
                        "sessions":usage.sessions,"recordings":usage.recordings,
                        "exchange":usage.exchange})
                })
                .map_err(Into::into)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(
        serde_json::json!({"bytes":stats.total,"limit":NODE_QUOTA,"available":disk.available,
        "cache":stats.cache,"profiles":stats.profiles,"recordings":stats.recordings,
        "recordings_available":recordings_disk.available,"recordings_total":recordings_disk.total,
        "protected_recordings":protected,"recordings_limit":RECORDING_QUOTA,
        "sessions":stats.sessions,"concurrency":MAX_SESSIONS,
        "project_limit":PROJECT_QUOTA,"projects":projects}),
    )
}

pub(crate) fn evidence_pinned(id: &str) -> Result<bool> {
    if !session_id(id) {
        return Err("invalid evidence session ID".into());
    }
    let directory = open_dir(&root()?.join("recordings").join(id))?;
    Ok(metadata(&fd_path(&directory).join(".pinned"))?.is_some())
}

pub(crate) fn retain_evidence(project: &str, id: &str, pinned: bool) -> Result<()> {
    retain_evidence_at(&root()?, project, id, pinned)
}

fn retain_evidence_at(root: &Path, project: &str, id: &str, pinned: bool) -> Result<()> {
    if !session_id(id) {
        return Err("invalid evidence session ID".into());
    }
    let root = open_dir(root)?;
    // Cleanup takes the same directory lock before selecting and deleting evidence.
    root.lock()?;
    let recordings = open_dir(&fd_path(&root).join("recordings"))?;
    let directory = open_dir(&fd_path(&recordings).join(id))?;
    let path = fd_path(&directory);
    let lock = lock_file(&path.join(".lock"), false)?.ok_or("evidence lock is missing")?;
    if !try_lock(&lock)? {
        return Err("evidence is in use".into());
    }
    let report = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path.join(format!("{id}-report.json")))?;
    if !report.metadata()?.is_file() || report.metadata()?.len() > 4 * 1024 * 1024 {
        return Err("invalid evidence report".into());
    }
    let report: serde_json::Value = serde_json::from_reader(report.take(4 * 1024 * 1024))?;
    if report["id"] != id || report["project"] != project || report["ended"].as_u64().is_none() {
        return Err("only stopped evidence belonging to this project can be retained".into());
    }
    let marker = path.join(".pinned");
    match (pinned, metadata(&marker)?) {
        (true, None) => {
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&marker)?;
            file.sync_all()?;
        }
        (false, Some(_)) => fs::remove_file(&marker)?,
        _ => {}
    }
    directory.sync_all()?;
    Ok(())
}

fn protected_recordings(root: &Path) -> Result<u64> {
    let Some(directory) = open_optional_dir(&root.join("recordings"))? else {
        return Ok(0);
    };
    let path = fd_path(&directory);
    let mount = mount_id(&path)?;
    let mut total = 0_u64;
    let mut seen = HashSet::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if let Some(recording) = open_optional_dir(&entry.path())?
            && !Kind::Recording.eligible(&fd_path(&recording))?
        {
            total = total.saturating_add(scan(&fd_path(&recording), mount, &mut seen)?.bytes);
        }
    }
    Ok(total)
}
pub fn preview() -> Result<serde_json::Value> {
    let directory = Arc::new(open_dir(&root()?)?);
    let mount = mount_id(&fd_path(&directory))?;
    let candidates = cleanup_plan(&directory, mount, SystemTime::now())?;
    Ok(serde_json::Value::Array(candidates.iter().map(|item|
        serde_json::json!({"name":item.label,"bytes":item.bytes,"reason":item.reason})).collect()))
}

pub fn sweep() -> Result<()> {
    sweep_at(&root()?)
}

fn sweep_at(path: &Path) -> Result<()> {
    recover_partial_recordings(path)?;
    crate::exchange::sweep()?;
    clean_inner(path, true, false)
}

fn recover_partial_recordings(root: &Path) -> Result<()> {
    let recordings = root.join("recordings");
    if !recordings.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(&recordings)? {
        let entry = entry?;
        let name = entry.file_name();
        let android = name.to_str().is_some_and(|id| {
            id.strip_prefix("android-").is_some_and(|suffix| {
                suffix.len() == 16 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
        });
        if !entry.file_type()?.is_dir() || !(android || name.to_str().is_some_and(session_id)) {
            continue;
        }
        let session = root.join(entry.file_name());
        if let Some(lease) = lock_file(&session.join("lease"), false)?
            && !try_lock(&lease)?
        {
            continue;
        }
        let Some(lock) = lock_file(&entry.path().join(".lock"), false)? else {
            continue;
        };
        if !try_lock(&lock)? {
            continue;
        }
        for artifact in fs::read_dir(entry.path())? {
            let artifact = artifact?;
            if artifact.file_name() == crate::evidence::REPORT_RESERVE_NAME
                || artifact
                    .path()
                    .extension()
                    .is_some_and(|extension| extension == "part")
            {
                let _ = fs::remove_file(artifact.path());
            }
        }
    }
    Ok(())
}
fn report(root: &Path) -> Result<()> {
    let directory = open_dir(root)?;
    let path = fd_path(&directory);
    let usage = usage(&path)?;
    let disk = disk_space(&directory)?;
    let recordings_disk = namespace_disk(root, "recordings", &disk)?;
    let mut active = 0;
    for index in 0..MAX_SESSIONS {
        if let Some(slot) = lock_file(&slot_path(&path, index), false)?
            && !try_lock(&slot)?
        {
            active += 1;
        }
    }

    println!("AppBox storage {}", root.display());
    println!(
        "Filesystem: {} bytes used of {}, {} bytes available ({} byte free-space floor)",
        disk.used, disk.total, disk.available, MIN_FREE
    );
    let recordings_mount = open_optional_dir(&root.join("recordings"))?
        .map(|directory| mount_id(&fd_path(&directory)))
        .transpose()?
        .unwrap_or(mount_id(&path)?);
    if recordings_mount != mount_id(&path)? {
        println!(
            "Recordings filesystem: {} bytes used of {}, {} bytes available ({} byte free-space floor)",
            recordings_disk.used,
            recordings_disk.total,
            recordings_disk.available,
            minimum_free_for_volume(recordings_disk.total)
        );
    }
    println!("Local data: {} / {} bytes", usage.total, NODE_QUOTA);
    println!(
        "Sessions: {} bytes, {active} / {MAX_SESSIONS} slots in use ({SESSION_RESERVATION} bytes reserved per slot)",
        usage.sessions
    );
    println!("Profiles: {} bytes", usage.profiles);
    println!("Project limit: {PROJECT_QUOTA} bytes");
    for name in project_names_at(root)? {
        let project = project_usage_at(root, &name)?;
        println!(
            "Project {name}: {} / {} bytes (profiles {}, sessions {}, recordings {}, exchange {})",
            project.total,
            PROJECT_QUOTA,
            project.profiles,
            project.sessions,
            project.recordings,
            project.exchange
        );
    }
    println!(
        "Recordings: {} / {} bytes",
        usage.recordings, RECORDING_QUOTA
    );
    println!(
        "Protected evidence: {} bytes (included in recording and node quotas)",
        protected_recordings(root)?
    );
    println!("Cache: {} / {} bytes", usage.cache, CACHE_QUOTA);
    println!("Other: {} bytes", usage.other);
    Ok(())
}

#[derive(Default)]
struct Usage {
    total: u64,
    sessions: u64,
    profiles: u64,
    recordings: u64,
    cache: u64,
    other: u64,
}

fn usage(root: &Path) -> io::Result<Usage> {
    let mount = mount_id(root)?;
    let mut usage = Usage::default();
    let mut seen = HashSet::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let item_mount = if matches!(name.to_str(), Some("recordings" | "cache"))
            && entry.file_type()?.is_dir()
        {
            mount_id(&entry.path())?
        } else {
            mount
        };
        let stats = scan(&entry.path(), item_mount, &mut seen)?;
        let category = match name.to_str() {
            Some("profiles") => &mut usage.profiles,
            Some("recordings") => &mut usage.recordings,
            Some("cache") => &mut usage.cache,
            Some(id) if session_id(id) => &mut usage.sessions,
            _ => &mut usage.other,
        };
        *category = category.saturating_add(stats.bytes);
        usage.total = usage.total.saturating_add(stats.bytes);
    }
    Ok(usage)
}

#[derive(Default)]
struct ProjectUsage {
    total: u64,
    profiles: u64,
    sessions: u64,
    recordings: u64,
    exchange: u64,
}

fn project_usage_at(root: &Path, project: &str) -> io::Result<ProjectUsage> {
    let mount = mount_id(root)?;
    let mut usage = ProjectUsage::default();
    let mut seen = HashSet::new();
    for (namespace, slot) in [("profiles", 0_u8), ("exchange", 1_u8)] {
        let path = root.join(namespace).join(project);
        let bytes = scan(&path, mount, &mut seen)?.bytes;
        usage.total = usage.total.saturating_add(bytes);
        match slot {
            0 => usage.profiles = usage.profiles.saturating_add(bytes),
            _ => usage.exchange = usage.exchange.saturating_add(bytes),
        }
    }
    let recordings = root.join("recordings");
    if let Ok(entries) = fs::read_dir(&recordings) {
        for entry in entries {
            let entry = entry?;
            let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !session_id(&id) || !entry.file_type()?.is_dir() {
                continue;
            }
            if report_project(&entry.path().join(format!("{id}-report.json")))?
                != Some(project.to_owned())
            {
                continue;
            }
            let bytes = scan(&entry.path(), mount, &mut seen)?.bytes;
            usage.recordings = usage.recordings.saturating_add(bytes);
            usage.total = usage.total.saturating_add(bytes);
            let session = root.join(&id);
            let bytes = scan(&session, mount, &mut seen)?.bytes;
            usage.sessions = usage.sessions.saturating_add(bytes);
            usage.total = usage.total.saturating_add(bytes);
        }
    }
    Ok(usage)
}

fn report_project(path: &Path) -> io::Result<Option<String>> {
    let Some(metadata) = metadata(path)? else {
        return Ok(None);
    };
    if !metadata.is_file() || metadata.len() > 4 * 1024 * 1024 {
        return Ok(None);
    }
    let Ok(report) = File::open(path).and_then(|file| {
        serde_json::from_reader::<_, serde_json::Value>(file.take(4 * 1024 * 1024))
            .map_err(io::Error::other)
    }) else {
        return Ok(None);
    };
    Ok(report["project"]
        .as_str()
        .filter(|project| crate::runtime::validate_name("project", project).is_ok())
        .map(str::to_owned))
}

fn project_names_at(root: &Path) -> io::Result<Vec<String>> {
    let mut names = HashSet::new();
    for namespace in ["profiles", "exchange"] {
        if let Ok(entries) = fs::read_dir(root.join(namespace)) {
            for entry in entries {
                let entry = entry?;
                if entry.file_type()?.is_dir()
                    && let Some(name) = entry.file_name().to_str()
                    && crate::runtime::validate_name("project", name).is_ok()
                {
                    names.insert(name.to_owned());
                }
            }
        }
    }
    if let Ok(entries) = fs::read_dir(root.join("recordings")) {
        for entry in entries {
            let entry = entry?;
            let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !session_id(&id) {
                continue;
            }
            if let Some(project) = report_project(&entry.path().join(format!("{id}-report.json")))?
            {
                names.insert(project);
            }
        }
    }
    let mut names = names.into_iter().collect::<Vec<_>>();
    names.sort();
    Ok(names)
}

pub(crate) fn project_usage(project: &str) -> Result<serde_json::Value> {
    let usage = project_usage_at(&root()?, project)?;
    Ok(serde_json::json!({
        "project": project,
        "bytes": usage.total,
        "limit": PROJECT_QUOTA,
        "profiles": usage.profiles,
        "sessions": usage.sessions,
        "recordings": usage.recordings,
        "exchange": usage.exchange,
    }))
}

fn clean_project_evidence(root: &Path, project: &str) -> Result<()> {
    let recordings_path = root.join("recordings");
    let Some(recordings) = open_optional_dir(&recordings_path)? else {
        return Ok(());
    };
    let mount = mount_id(&fd_path(&recordings))?;
    let directory = Arc::new(recordings);
    for entry in fs::read_dir(fd_path(&directory))? {
        let entry = entry?;
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !session_id(&id) || !entry.file_type()?.is_dir() {
            continue;
        }
        if report_project(&entry.path().join(format!("{id}-report.json")))?
            != Some(project.to_owned())
        {
            continue;
        }
        if let Some(candidate) = candidate(
            &directory,
            Path::new(&id),
            PathBuf::from(&id),
            mount,
            Kind::Recording,
        )? {
            let _ = candidate.remove(mount)?;
        }
    }
    Ok(())
}

fn minimum_free_for_volume(total: u64) -> u64 {
    (total / 10).clamp(1024 * 1024, MIN_FREE)
}

fn namespace_disk(root: &Path, namespace: &str, fallback: &Disk) -> io::Result<Disk> {
    let path = root.join(namespace);
    let Some(directory) = open_optional_dir(&path)? else {
        return Ok(Disk {
            used: fallback.used,
            total: fallback.total,
            available: fallback.available,
        });
    };
    disk_space(&directory)
}

fn check_secondary_floors(root: &Path, root_mount: u64) -> Result<()> {
    for namespace in ["recordings"] {
        let path = root.join(namespace);
        let Some(directory) = open_optional_dir(&path)? else {
            continue;
        };
        if mount_id(&fd_path(&directory))? == root_mount {
            continue;
        }
        let disk = disk_space(&directory)?;
        let floor = minimum_free_for_volume(disk.total);
        if disk.available < floor {
            return Err(StoragePressure(format!(
                "{namespace} filesystem free-space floor reached ({} bytes available, {floor} required)",
                disk.available
            ))
            .into());
        }
    }
    Ok(())
}

fn clean(root: &Path, apply: bool) -> Result<()> {
    if apply {
        recover_partial_recordings(root)?;
        crate::exchange::sweep()?;
    }
    clean_inner(root, apply, true)
}

fn clean_inner(root: &Path, apply: bool, verbose: bool) -> Result<()> {
    let directory = open_dir(root)?;
    // Serialize cleanup plans so concurrent quota passes do not evict the same budget twice.
    directory.lock()?;
    let directory = Arc::new(directory);
    let mount = mount_id(&fd_path(&directory))?;
    let now = SystemTime::now();
    let candidates = cleanup_plan(&directory, mount, now)?;
    let (mut count, mut bytes) = (0, 0_u64);
    let mut failures = Vec::new();

    for candidate in candidates {
        let action = if apply {
            match candidate.remove(candidate.mount) {
                Ok(true) => "Removed",
                Ok(false) => continue,
                Err(error) => {
                    failures.push(format!("{}: {error}", candidate.label.display()));
                    continue;
                }
            }
        } else {
            "Would remove"
        };
        count += 1;
        bytes = bytes.saturating_add(candidate.bytes);
        if verbose {
            println!(
                "{action}\t{}\t{} bytes\t{}",
                candidate.label.display(),
                candidate.bytes,
                candidate.reason
            );
        }
    }
    let summary = if apply { "Removed" } else { "Would remove" };
    if verbose {
        println!("{summary} {count} items ({bytes} estimated bytes)");
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "cleanup failed for {} item(s): {}",
            failures.len(),
            failures.join(", ")
        )
        .into())
    }
}

fn cleanup_plan(root: &Arc<File>, mount: u64, now: SystemTime) -> io::Result<Vec<Candidate>> {
    let mut candidates = Vec::new();
    let root_path = fd_path(root);
    for (namespace, kind, retention, quota) in [
        (
            "recordings",
            Kind::Recording,
            RECORDING_RETENTION,
            RECORDING_QUOTA,
        ),
        ("cache", Kind::Cache, CACHE_RETENTION, CACHE_QUOTA),
    ] {
        let Some(directory) = open_optional_dir(&root_path.join(namespace))? else {
            continue;
        };
        let namespace_mount = mount_id(&fd_path(&directory))?;
        let directory = Arc::new(directory);
        let mut total = 0_u64;
        let mut seen = HashSet::new();
        let mut eligible = Vec::new();
        for item in fs::read_dir(fd_path(&directory))? {
            let item = item?;
            let name = item.file_name();
            let label = Path::new(namespace).join(&name);
            total = total.saturating_add(scan(&item.path(), namespace_mount, &mut seen)?.bytes);
            if kind == Kind::Recording
                && name.to_str().is_some_and(session_id)
                && let Some(session) = open_optional_dir(&root_path.join(&name))?
                && let Some(lease) = lock_file(&fd_path(&session).join("lease"), false)?
                && !try_lock(&lease)?
            {
                continue;
            }
            if crate::runtime::validate_name("storage item", name.to_str().unwrap_or_default())
                .is_err()
            {
                continue;
            }
            if let Some(candidate) =
                candidate(&directory, Path::new(&name), label, namespace_mount, kind)?
            {
                eligible.push(candidate);
            }
        }
        select_retention(eligible, &mut candidates, total, now, retention, quota);
    }
    for item in fs::read_dir(&root_path)? {
        let item = item?;
        let name = item.file_name();
        if !name.to_str().is_some_and(session_id) {
            continue;
        }
        if let Some(mut candidate) = candidate(
            root,
            Path::new(&name),
            PathBuf::from(&name),
            mount,
            Kind::Session,
        )? && (!session_ipc_live(&candidate.path.join("ipc"))
            || expired(now, candidate.lock.metadata()?.modified()?, LEASE_GRACE))
        {
            candidate.reason = "orphan session";
            candidates.push(candidate);
        }
    }

    Ok(candidates)
}

fn session_ipc_live(path: &Path) -> bool {
    let Ok(stream) = UnixStream::connect(path) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));
    true
}

fn select_retention(
    mut eligible: Vec<Candidate>,
    candidates: &mut Vec<Candidate>,
    mut total: u64,
    now: SystemTime,
    retention: Duration,
    quota: u64,
) {
    eligible.sort_by(|a, b| (a.modified, &a.label).cmp(&(b.modified, &b.label)));
    for mut item in eligible {
        item.reason = if expired(now, item.modified, retention) {
            "expired"
        } else if total > quota {
            if item.bytes == 0 {
                continue;
            }
            "quota LRU"
        } else {
            break;
        };
        total = total.saturating_sub(item.bytes);
        candidates.push(item);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Session,
    Recording,
    Cache,
}

impl Kind {
    fn lock(self) -> &'static str {
        if self == Self::Session {
            "lease"
        } else {
            ".lock"
        }
    }

    fn eligible(self, path: &Path) -> io::Result<bool> {
        if self == Self::Session {
            return Ok(true);
        }
        if metadata(&path.join(".pinned"))?.is_some()
            || metadata(&path.join(".references"))?.is_some()
        {
            return Ok(false);
        }
        if self == Self::Recording {
            return Ok(true);
        }

        let Some(marker) = lock_file(&path.join(".appbox-cache"), false)? else {
            return Ok(false);
        };
        let mut bytes = Vec::new();
        marker
            .take((CACHE_MARKER.len() + 2) as u64)
            .read_to_end(&mut bytes)?;
        Ok(bytes.strip_suffix(b"\n").unwrap_or(&bytes) == CACHE_MARKER)
    }
}

struct Candidate {
    path: PathBuf,
    label: PathBuf,
    kind: Kind,
    directory: File,
    lock: File,
    _parent: Arc<File>,
    mount: u64,
    bytes: u64,
    modified: SystemTime,
    reason: &'static str,
}

fn candidate(
    parent: &Arc<File>,
    name: &Path,
    label: PathBuf,
    mount: u64,
    kind: Kind,
) -> io::Result<Option<Candidate>> {
    let path = fd_path(parent).join(name);
    let Some(directory) = open_optional_dir(&path)? else {
        return Ok(None);
    };
    let pinned = fd_path(&directory);
    if mount_id(&pinned)? != mount {
        return Ok(None);
    }
    let Some(lock) = lock_file(&pinned.join(kind.lock()), false)? else {
        return Ok(None);
    };
    if !try_lock(&lock)? || !kind.eligible(&pinned)? {
        return Ok(None);
    }
    let stats = scan(&path, mount, &mut HashSet::new())?;
    if stats.foreign_mount {
        return Ok(None);
    }
    Ok(Some(Candidate {
        path,
        label,
        kind,
        directory,
        lock,
        _parent: Arc::clone(parent),
        mount,
        bytes: stats.reclaimable,
        modified: stats.modified,
        reason: "",
    }))
}

impl Candidate {
    fn remove(&self, mount: u64) -> io::Result<bool> {
        let pinned = fd_path(&self.directory);
        let Some(entry) = metadata(&self.path)? else {
            return Ok(false);
        };
        let Some(lock) = metadata(&pinned.join(self.kind.lock()))? else {
            return Ok(false);
        };
        if !entry.is_dir()
            || !same_file(&entry, &self.directory.metadata()?)
            || !same_file(&lock, &self.lock.metadata()?)
            || !self.kind.eligible(&pinned)?
            || scan(&self.path, mount, &mut HashSet::new())?.foreign_mount
        {
            return Ok(false);
        }
        fs::remove_dir_all(&self.path)?;
        Ok(true)
    }
}

struct Stats {
    bytes: u64,
    reclaimable: u64,
    modified: SystemTime,
    foreign_mount: bool,
}

fn scan(path: &Path, mount: u64, seen: &mut HashSet<(u64, u64)>) -> io::Result<Stats> {
    let mut stats = Stats {
        bytes: 0,
        reclaimable: 0,
        modified: UNIX_EPOCH,
        foreign_mount: false,
    };
    let Some(metadata) = metadata(path)? else {
        return Ok(stats);
    };
    let directory = if metadata.is_dir() {
        let Some(directory) = open_optional_dir(path)? else {
            return Ok(stats);
        };
        Some(directory)
    } else {
        None
    };
    let directory_path = directory.as_ref().map(fd_path);
    let mount_path = directory_path.as_deref().unwrap_or(path);
    let Some(actual_mount) = missing(mount_id(mount_path))? else {
        return Ok(stats);
    };
    if actual_mount != mount {
        stats.foreign_mount = true;
        return Ok(stats);
    }
    if metadata.is_dir() || metadata.nlink() == 1 || seen.insert((metadata.dev(), metadata.ino())) {
        stats.bytes = metadata.blocks().saturating_mul(512);
    }
    if metadata.is_dir() || metadata.nlink() == 1 {
        stats.reclaimable = stats.bytes;
    }
    stats.modified = metadata.modified().unwrap_or(UNIX_EPOCH);
    if let Some(directory_path) = directory_path {
        for entry in fs::read_dir(directory_path)? {
            let entry = entry?;
            let child = scan(&entry.path(), mount, seen)?;
            stats.bytes = stats.bytes.saturating_add(child.bytes);
            stats.reclaimable = stats.reclaimable.saturating_add(child.reclaimable);
            if entry.file_name() != ".lock" {
                stats.modified = stats.modified.max(child.modified);
            }
            stats.foreign_mount |= child.foreign_mount;
        }
    }
    Ok(stats)
}

pub(crate) fn session_id(id: &str) -> bool {
    id.strip_prefix("local-").is_some_and(|value| {
        value.len() == 16 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

fn expired(now: SystemTime, modified: SystemTime, retention: Duration) -> bool {
    now.duration_since(modified)
        .is_ok_and(|age| age >= retention)
}

fn open_dir(path: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
}

pub(crate) fn open_optional_dir(path: &Path) -> io::Result<Option<File>> {
    match open_dir(path) {
        Err(error) if error.raw_os_error() == Some(libc::ENOTDIR) => Ok(None),
        result => missing(result),
    }
}

pub(crate) fn fd_path(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}/.", file.as_raw_fd()))
}

fn metadata(path: &Path) -> io::Result<Option<Metadata>> {
    missing(fs::symlink_metadata(path))
}

fn missing<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn lock_file(path: &Path, create: bool) -> io::Result<Option<File>> {
    match metadata(path)? {
        Some(metadata) if !metadata.is_file() || metadata.nlink() != 1 => return Ok(None),
        None if !create => return Ok(None),
        _ => {}
    }
    let file = OpenOptions::new()
        .read(true)
        .write(create)
        .create(create)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    let Some(file) = missing(file)? else {
        return Ok(None);
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Ok(None);
    }
    Ok(Some(file))
}

fn same_file(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

fn try_lock(file: &File) -> io::Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

fn mount_id(path: &Path) -> io::Result<u64> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let mut stats = std::mem::MaybeUninit::<libc::statx>::uninit();
    // SAFETY: statx only reads the C path and writes the output struct on success.
    if unsafe {
        libc::statx(
            libc::AT_FDCWD,
            path.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
            libc::STATX_MNT_ID,
            stats.as_mut_ptr(),
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statx initialized the struct on success.
    let stats = unsafe { stats.assume_init() };
    if stats.stx_mask & libc::STATX_MNT_ID == 0 {
        return Err(io::Error::other("filesystem mount ID unavailable"));
    }
    Ok(stats.stx_mnt_id)
}

struct Disk {
    used: u64,
    total: u64,
    available: u64,
}

fn disk_space(root: &File) -> io::Result<Disk> {
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: fstatvfs uses the live descriptor and writes the output struct on success.
    if unsafe { libc::fstatvfs(root.as_raw_fd(), stats.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstatvfs initialized the struct on success.
    let stats = unsafe { stats.assume_init() };
    let size = stats.f_frsize;
    Ok(Disk {
        used: stats
            .f_blocks
            .saturating_sub(stats.f_bfree)
            .saturating_mul(size),
        total: stats.f_blocks.saturating_mul(size),
        available: stats.f_bavail.saturating_mul(size),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::FileTimes;
    use std::os::unix::fs::symlink;
    use std::sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering},
    };

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let count = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "appbox-storage-{}-{nonce}-{count}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn item(&self, label: &str, lock: &str) -> PathBuf {
            let path = self.0.join(label);
            fs::create_dir_all(&path).unwrap();
            File::create(path.join(lock)).unwrap();
            path
        }

        fn candidates(&self, now: SystemTime) -> Vec<Candidate> {
            let root = Arc::new(open_dir(&self.0).unwrap());
            cleanup_plan(&root, mount_id(&self.0).unwrap(), now).unwrap()
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn mtime(path: &Path, modified: SystemTime) {
        File::open(path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(modified))
            .unwrap();
    }

    #[test]
    fn cleanup_preview_and_apply_preserve_active_and_unknown_objects() {
        let root = TestRoot::new();
        let old = SystemTime::now() - Duration::from_secs(8 * 24 * 60 * 60);
        let orphan = root.item("local-0123456789abcdef", "lease");
        File::create(orphan.join("browser.log")).unwrap();
        let profile = root.item("profiles/demo/user", "important");
        symlink(&profile, orphan.join("SingletonLock")).unwrap();
        mtime(&orphan.join("lease"), old);

        let active = root.item("local-0123456789abcdee", "lease");
        mtime(&active.join("lease"), old);
        let lease = File::open(active.join("lease")).unwrap();
        lease.lock().unwrap();
        let fresh = root.item("local-0123456789abcded", "lease");
        // A stopped worker may leave a recent lease behind. Its IPC endpoint
        // is absent, so restart cleanup must reclaim it immediately.
        let unknown = root.item("local-unknown", "lease");
        let unleased = root.item("local-0123456789abcdec", "other");
        symlink(&profile, root.0.join("cache")).unwrap();

        clean(&root.0, false).unwrap();
        assert!(orphan.exists());
        clean(&root.0, true).unwrap();
        assert!(!orphan.exists());
        assert!(!fresh.exists());
        for path in [
            &profile,
            &active,
            &unknown,
            &unleased,
            &root.0.join("cache"),
        ] {
            assert!(path.exists(), "{}", path.display());
        }
    }

    #[test]
    fn recording_expiry_respects_locks_and_retention_markers() {
        let root = TestRoot::new();
        let expired = root.item("recordings/expired", ".lock");
        let active = root.item("recordings/active", ".lock");
        let pinned = root.item("recordings/pinned", ".lock");
        let referenced = root.item("recordings/referenced", ".lock");
        let live = root.item("recordings/local-0123456789abcdef", ".lock");
        let session = root.item("local-0123456789abcdef", "lease");
        let unknown = root.item("recordings/unknown", "other");
        let now = SystemTime::now();
        let old = now - RECORDING_RETENTION - Duration::from_secs(2);
        let lock = File::open(active.join(".lock")).unwrap();
        lock.lock().unwrap();
        let lease = File::open(session.join("lease")).unwrap();
        lease.lock().unwrap();
        File::create(pinned.join(".pinned")).unwrap();
        File::create(referenced.join(".references")).unwrap();
        for path in [&expired, &active, &pinned, &referenced, &live, &unknown] {
            mtime(path, old);
        }

        let candidates = root.candidates(now);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].label, Path::new("recordings/expired"));
        assert!(candidates[0].remove(mount_id(&root.0).unwrap()).unwrap());
        assert!(!expired.exists());
        for path in [&active, &pinned, &referenced, &live, &unknown] {
            assert!(path.exists());
        }
    }

    #[test]
    fn evidence_retention_is_project_scoped_and_only_changes_stopped_records() {
        let root = TestRoot::new();
        let id = "local-0123456789abcdef";
        let directory = root.item(&format!("recordings/{id}"), ".lock");
        let report = serde_json::json!({"id":id,"project":"orders","ended":123});
        fs::write(
            directory.join(format!("{id}-report.json")),
            report.to_string(),
        )
        .unwrap();

        retain_evidence_at(&root.0, "orders", id, true).unwrap();
        assert!(directory.join(".pinned").is_file());
        assert!(
            root.candidates(SystemTime::now() + RECORDING_RETENTION * 2)
                .is_empty()
        );
        retain_evidence_at(&root.0, "orders", id, false).unwrap();
        assert!(!directory.join(".pinned").exists());
        assert!(retain_evidence_at(&root.0, "other", id, true).is_err());

        fs::write(
            directory.join(format!("{id}-report.json")),
            serde_json::json!({"id":id,"project":"orders"}).to_string(),
        )
        .unwrap();
        assert!(retain_evidence_at(&root.0, "orders", id, true).is_err());
    }

    #[test]
    fn recovery_removes_unfinished_segments_but_keeps_published_artifacts() {
        let root = TestRoot::new();
        let recording = root.item("recordings/local-0123456789abcdef", ".lock");
        File::create(recording.join("clip-00000.part")).unwrap();
        File::create(recording.join("clip-00000.mp4")).unwrap();
        let crashed_reserve = recording.join(crate::evidence::REPORT_RESERVE_NAME);
        File::create(&crashed_reserve).unwrap();
        let android = root.item("recordings/android-0123456789abcdef", ".lock");
        File::create(android.join("capture.part")).unwrap();
        File::create(android.join("capture.mp4")).unwrap();
        let active = root.item("recordings/local-fedcba9876543210", ".lock");
        let active_reserve = active.join(crate::evidence::REPORT_RESERVE_NAME);
        File::create(&active_reserve).unwrap();
        let session = root.item("local-fedcba9876543210", "lease");
        let lease = File::open(session.join("lease")).unwrap();
        lease.lock().unwrap();

        recover_partial_recordings(&root.0).unwrap();

        assert!(!recording.join("clip-00000.part").exists());
        assert!(recording.join("clip-00000.mp4").exists());
        assert!(!crashed_reserve.exists());
        assert!(!android.join("capture.part").exists());
        assert!(android.join("capture.mp4").exists());
        assert!(active_reserve.exists());
    }

    #[test]
    fn marked_cache_entries_expire_and_quota_evicts_oldest_first() {
        let root = TestRoot::new();
        let expired = root.item("cache/expired", ".lock");
        let older = root.item("cache/older", ".lock");
        let newer = root.item("cache/newer", ".lock");
        let unknown = root.item("cache/unknown", ".lock");
        let now = SystemTime::now();
        let old = now - CACHE_RETENTION - Duration::from_secs(2);
        for path in [&expired, &older, &newer] {
            fs::write(path.join(".appbox-cache"), CACHE_MARKER).unwrap();
            fs::write(path.join("payload"), vec![0; 8192]).unwrap();
        }
        for entry in [".appbox-cache", "payload"] {
            mtime(&expired.join(entry), old);
            mtime(&older.join(entry), now - Duration::from_secs(30));
        }
        mtime(&expired, old);
        mtime(&older, now - Duration::from_secs(30));
        mtime(&unknown, old);
        let candidates = root.candidates(now);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].label, Path::new("cache/expired"));
        drop(candidates);

        let parent = Arc::new(open_dir(&root.0.join("cache")).unwrap());
        let mount = mount_id(&root.0).unwrap();
        let eligible = ["newer", "older"].map(|name| {
            candidate(
                &parent,
                Path::new(name),
                PathBuf::from(name),
                mount,
                Kind::Cache,
            )
            .unwrap()
            .unwrap()
        });
        let total = eligible.iter().map(|item| item.bytes).sum();
        let quota = eligible[0].bytes;
        let mut candidates = Vec::new();
        select_retention(
            Vec::from(eligible),
            &mut candidates,
            total,
            now,
            CACHE_RETENTION,
            quota,
        );
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].label, Path::new("older"));
        assert_eq!(candidates[0].reason, "quota LRU");
    }

    #[test]
    fn cleanup_rechecks_a_replaced_lock_and_rejects_foreign_mount_ids() {
        let root = TestRoot::new();
        let item = root.item("recordings/clip", ".lock");
        let old = SystemTime::now() - RECORDING_RETENTION - Duration::from_secs(1);
        mtime(&item, old);
        let mount = mount_id(&root.0).unwrap();
        assert!(
            scan(&item, mount ^ 1, &mut HashSet::new())
                .unwrap()
                .foreign_mount
        );

        let plan = root.candidates(SystemTime::now());
        fs::remove_file(item.join(".lock")).unwrap();
        File::create(item.join(".lock")).unwrap();
        assert!(!plan[0].remove(mount).unwrap());
        assert!(item.exists());
    }

    #[test]
    fn reservations_enforce_capacity_atomically_and_release_on_close() {
        let root = TestRoot::new();
        let start = Barrier::new(3);
        let done = Barrier::new(3);
        let admitted = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..3 {
                scope.spawn(|| {
                    start.wait();
                    let slot = reserve(&root.0, 2, 1, 0, u64::MAX);
                    if slot.is_ok() {
                        admitted.fetch_add(1, Ordering::Relaxed);
                    }
                    done.wait();
                    drop(slot);
                });
            }
        });
        assert_eq!(admitted.load(Ordering::Relaxed), 2);
        assert!(reserve(&root.0, 2, 1, 0, u64::MAX).is_ok());
        let disk = reserve(&root.0, 2, 1, u64::MAX, u64::MAX).unwrap_err();
        assert!(disk.to_string().contains("insufficient free disk space"));
        let quota = reserve(&root.0, 2, 1, 0, 0).unwrap_err();
        assert!(quota.to_string().contains("local storage quota exceeded"));
    }

    #[test]
    fn admission_retries_after_reclaiming_expired_evidence() {
        let root = TestRoot::new();
        let old = root.item("recordings/local-0123456789abcdef", ".lock");
        fs::write(old.join("capture.mp4"), vec![0; 64 * 1024]).unwrap();
        let expired = SystemTime::now() - RECORDING_RETENTION * 2;
        for path in [&old, &old.join(".lock"), &old.join("capture.mp4")] {
            mtime(path, expired);
        }
        let fresh = root.item("recordings/local-fedcba9876543210", ".lock");
        let profile = root.item("profiles/demo/user", "data");
        let quota = usage(&root.0).unwrap().total
            - fs::metadata(old.join("capture.mp4")).unwrap().blocks() * 512 / 2;
        assert!(
            reserve(&root.0, 2, 1, 0, quota)
                .unwrap_err()
                .is::<StoragePressure>()
        );
        let _slot = reserve_with_cleanup(&root.0, 2, 1, 0, quota).unwrap();
        assert!(!old.exists());
        assert!(fresh.exists());
        assert!(profile.exists());
    }

    #[test]
    fn project_usage_and_quota_are_scoped_to_each_project() {
        let root = TestRoot::new();
        let demo_profile = root.item("profiles/demo/profile-a", "data");
        fs::write(demo_profile.join("blob"), vec![0; 64 * 1024]).unwrap();
        let demo_exchange = root.0.join("exchange/demo");
        fs::create_dir_all(&demo_exchange).unwrap();
        fs::write(demo_exchange.join("report.pdf"), vec![0; 32 * 1024]).unwrap();
        let other_profile = root.item("profiles/other/profile-a", "data");
        fs::write(other_profile.join("blob"), vec![0; 16 * 1024]).unwrap();

        let demo = project_usage_at(&root.0, "demo").unwrap();
        assert!(demo.profiles > 0 && demo.exchange > 0);
        assert_eq!(demo.total, demo.profiles + demo.exchange);
        let other = project_usage_at(&root.0, "other").unwrap();
        assert!(other.profiles > 0 && other.exchange == 0);

        let limit = demo.total + SESSION_RESERVATION;
        assert!(enforce_project_quota_with_limit(&root.0, "demo", limit).is_ok());
        let error = enforce_project_quota_with_limit(&root.0, "demo", limit - 1).unwrap_err();
        assert!(error.to_string().contains("project storage quota exceeded"));
        assert!(root.0.join("profiles/other").exists());
        assert_eq!(
            project_names_at(&root.0).unwrap(),
            vec!["demo".to_owned(), "other".to_owned()]
        );
    }

    #[test]
    fn project_cleanup_only_removes_that_projects_recordings() {
        let root = TestRoot::new();
        for (project, id) in [
            ("demo", "local-0123456789abcdef"),
            ("other", "local-fedcba9876543210"),
        ] {
            let recording = root.item(&format!("recordings/{id}"), ".lock");
            fs::write(
                recording.join(format!("{id}-report.json")),
                serde_json::json!({"id":id,"project":project,"ended":123}).to_string(),
            )
            .unwrap();
        }
        clean_project_evidence(&root.0, "demo").unwrap();
        assert!(!root.0.join("recordings/local-0123456789abcdef").exists());
        assert!(root.0.join("recordings/local-fedcba9876543210").exists());
    }
}
