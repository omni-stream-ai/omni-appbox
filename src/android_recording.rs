use crate::local::{Result, root, unique};
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::os::unix::{fs::OpenOptionsExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const MAX_SECONDS: u32 = 180;
const MAX_BYTES: u64 = 100 * 1024 * 1024;
const BITRATE: &str = "4000000";
const REMOTE: &str = "/data/local/tmp/appbox-recording.mp4";
const PROCESS_PATTERN: &str =
    "^screenrecord --time-limit [0-9]+ --bit-rate 4000000 /data/local/tmp/appbox-recording[.]mp4$";
const STATE: &str = "recording.json";
const FINISH: &str = "recording.finish";
const POLL: Duration = Duration::from_millis(50);

pub(crate) fn start(id: &str, dir: &Path, seconds: u32) -> Result<PathBuf> {
    validate_seconds(seconds)?;
    crate::storage::check_writes()?;
    let lock = worker_lock(dir)?;
    lock.try_lock()
        .map_err(|_| "an Android recording is already active")?;
    remove_if_present(&dir.join(STATE))?;
    remove_if_present(&dir.join(FINISH))?;
    drop(lock);
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args([
            "platform",
            "android",
            "record-worker",
            id,
            &seconds.to_string(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(File::create(dir.join("recording.log"))?));
    // A CLI invocation can exit while its recording is still running.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = Capture(Some(command.spawn()?));
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(state) = read_state(dir)? {
            let artifact = state_artifact(id, &state)?;
            match state["status"].as_str() {
                Some("recording" | "complete") => {
                    if let Some(mut child) = child.0.take() {
                        thread::spawn(move || {
                            let _ = child.wait();
                        });
                    }
                    return Ok(artifact);
                }
                _ => return Err(state_error(&state)),
            }
        }
        if child.try_wait()?.is_some() {
            return Err(
                "Android recording worker exited before starting; see recording.log".into(),
            );
        }
        if Instant::now() >= deadline {
            return Err("Android recording worker did not start in time".into());
        }
        thread::sleep(POLL);
    }
}

pub(crate) fn finish(id: &str, dir: &Path) -> Result<Option<PathBuf>> {
    if read_state(dir)?.is_none() {
        return Ok(None);
    }
    File::create(dir.join(FINISH))?;
    let lock = worker_lock(dir)?;
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(POLL);
            }
            Err(error) => return Err(format!("could not finish Android recording: {error}").into()),
        }
    }
    let state = read_state(dir)?.ok_or("Android recording status disappeared")?;
    let artifact = state_artifact(id, &state)?;
    if state["status"] == "complete" || (state["status"] == "recording" && artifact.is_file()) {
        if artifact.is_file() {
            return Ok(Some(artifact));
        }
        return Err("Android recording artifact is no longer available".into());
    }
    if state["status"] == "recording" {
        remove_if_present(&artifact.with_extension("part"))?;
        return Err("Android recording worker exited before publishing the recording".into());
    }
    Err(state_error(&state))
}

pub(crate) fn worker(
    id: &str,
    dir: &Path,
    adb: impl Fn() -> Result<Command>,
    seconds: u32,
) -> Result<()> {
    validate_seconds(seconds)?;
    let lock = worker_lock(dir)?;
    lock.try_lock()?;
    let name = format!("{id}-{}-{}.mp4", crate::evidence::now(), unique()?);
    let evidence = recording_directory(id)?;
    fs::create_dir_all(&evidence)?;
    let evidence_lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW)
        .open(evidence.join(".lock"))?;
    evidence_lock.try_lock()?;
    crate::evidence::check_video_budget(&evidence, crate::evidence::SESSION_VIDEO_LIMIT)?;
    let artifact = evidence.join(&name);
    let partial = artifact.with_extension("part");
    let result = capture(dir, &adb, seconds, &name, &partial).and_then(|()| {
        crate::evidence::check_video_budget(&evidence, crate::evidence::SESSION_VIDEO_LIMIT)?;
        crate::storage::check_writes()?;
        validate_mp4(&partial)?;
        File::open(&partial)?.sync_all()?;
        fs::rename(&partial, &artifact)?;
        Ok(())
    });
    let cleanup = if result.is_ok() {
        adb_run(
            &adb,
            &["shell", "rm", "-f", REMOTE],
            Duration::from_secs(3),
            false,
        )
    } else {
        recover_guest_file(&adb)
    };
    match result {
        Ok(()) => {
            write_state(dir, &json!({"status": "complete", "artifact": name}))?;
            cleanup
        }
        Err(error) => {
            remove_if_present(&partial)?;
            write_state(
                dir,
                &json!({"status": "failed", "artifact": name, "error": error.to_string()}),
            )?;
            Err(error)
        }
    }
}

fn capture(
    dir: &Path,
    adb: &impl Fn() -> Result<Command>,
    seconds: u32,
    name: &str,
    partial: &Path,
) -> Result<()> {
    recover_guest_file(adb)?;
    let mut child = adb_spawn(
        adb,
        &[
            "shell",
            "screenrecord",
            "--time-limit",
            &seconds.to_string(),
            "--bit-rate",
            BITRATE,
            REMOTE,
        ],
        false,
    )?;
    let start = Instant::now();
    // Let immediate encoder errors surface before acknowledging the recording.
    thread::sleep(Duration::from_millis(200));
    let mut status = child.try_wait()?;
    if status.is_some_and(|status| !status.success()) {
        return Err("Android screenrecord failed to start; see recording.log".into());
    }
    write_state(dir, &json!({"status": "recording", "artifact": name}))?;
    let mut deadline = start + Duration::from_secs(u64::from(seconds) + 8);
    let mut stopping = false;
    while status.is_none() {
        if !stopping && dir.join(FINISH).exists() {
            // Retry if screenrecord is still starting in the guest.
            let signal = format!("pid=$(pgrep -f '{PROCESS_PATTERN}') && kill -INT $pid");
            if adb_run(adb, &["shell", &signal], Duration::from_secs(3), false).is_ok() {
                stopping = true;
                deadline = deadline.min(Instant::now() + Duration::from_secs(8));
            }
        }
        if Instant::now() >= deadline {
            return Err("Android screenrecord did not stop in time".into());
        }
        thread::sleep(POLL);
        status = child.try_wait()?;
    }
    if !status.is_some_and(|status| status.success()) {
        return Err("Android screenrecord failed; see recording.log".into());
    }
    crate::storage::check_writes()?;
    adb_run(
        adb,
        &[
            "pull",
            REMOTE,
            partial
                .to_str()
                .ok_or("recording path is not valid UTF-8")?,
        ],
        Duration::from_secs(20),
        true,
    )
}

fn recover_guest_file(adb: &impl Fn() -> Result<Command>) -> Result<()> {
    // Recover the guest file if a previous recorder was interrupted before cleanup.
    let recover = format!(
        "if pid=$(pgrep -f '{PROCESS_PATTERN}'); then kill -INT $pid; while pgrep -f '{PROCESS_PATTERN}' >/dev/null; do sleep 0.1; done; fi; rm -f {REMOTE}"
    );
    adb_run(adb, &["shell", &recover], Duration::from_secs(5), false)
}

fn validate_seconds(seconds: u32) -> Result<()> {
    if !(1..=MAX_SECONDS).contains(&seconds) {
        return Err(format!("recording duration must be 1..={MAX_SECONDS} seconds").into());
    }
    Ok(())
}

fn adb_spawn(adb: &impl Fn() -> Result<Command>, args: &[&str], capped: bool) -> Result<Capture> {
    let mut command = adb()?;
    command.args(args);
    command.stdin(Stdio::null()).stdout(Stdio::null());
    let parent = std::process::id();
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() as u32 != parent {
                return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
            }
            if capped {
                let limit = libc::rlimit {
                    rlim_cur: MAX_BYTES,
                    rlim_max: MAX_BYTES,
                };
                if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    Ok(Capture(Some(command.spawn()?)))
}

fn adb_run(
    adb: &impl Fn() -> Result<Command>,
    args: &[&str],
    timeout: Duration,
    capped: bool,
) -> Result<()> {
    let mut child = adb_spawn(adb, args, capped)?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait()? {
            Some(status) if status.success() => return Ok(()),
            Some(status) => {
                return Err(format!("ADB {} failed ({status}); see recording.log", args[0]).into());
            }
            None if Instant::now() >= deadline => {
                return Err(format!("ADB {} timed out", args[0]).into());
            }
            None => thread::sleep(POLL),
        }
    }
}

struct Capture(Option<Child>);

impl Capture {
    fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        self.0
            .as_mut()
            .expect("child already handed to reaper")
            .try_wait()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn worker_lock(dir: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join("recording.lock"))?)
}

fn recording_directory(id: &str) -> Result<PathBuf> {
    if !id
        .strip_prefix("android-")
        .is_some_and(|id| id.len() == 16 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return Err("invalid Android session ID".into());
    }
    Ok(root()?.join("recordings").join(id))
}

fn write_state(dir: &Path, state: &Value) -> Result<()> {
    let temporary = dir.join("recording.tmp");
    fs::write(&temporary, serde_json::to_vec(state)?)?;
    fs::rename(temporary, dir.join(STATE))?;
    Ok(())
}

fn read_state(dir: &Path) -> Result<Option<Value>> {
    match fs::read(dir.join(STATE)) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn state_artifact(id: &str, state: &Value) -> Result<PathBuf> {
    let name = state["artifact"]
        .as_str()
        .ok_or("missing Android recording artifact name")?;
    if !name.starts_with(id)
        || !name.ends_with(".mp4")
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.'))
    {
        return Err("invalid Android recording artifact name".into());
    }
    Ok(recording_directory(id)?.join(name))
}

fn state_error(state: &Value) -> Box<dyn std::error::Error> {
    state["error"]
        .as_str()
        .unwrap_or("Android recording failed")
        .to_owned()
        .into()
}

fn remove_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn validate_mp4(path: &Path) -> Result<()> {
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    if length > MAX_BYTES {
        return Err("Android recording exceeds its size limit".into());
    }
    let mut offset = 0;
    let mut movie = false;
    let mut media = false;
    let mut file_type = false;
    while offset < length {
        let mut header = [0; 8];
        file.read_exact(&mut header)?;
        let short = u32::from_be_bytes(header[..4].try_into()?);
        let (size, header_size) = match short {
            0 => (length - offset, 8),
            1 => {
                let mut size = [0; 8];
                file.read_exact(&mut size)?;
                (u64::from_be_bytes(size), 16)
            }
            _ => (u64::from(short), 8),
        };
        if size < header_size || size > length - offset {
            return Err("Android screenrecord returned a truncated MP4".into());
        }
        if size > header_size {
            match &header[4..] {
                b"ftyp" => file_type = true,
                b"moov" => movie = true,
                b"mdat" => media = true,
                _ => {}
            }
        }
        offset += size;
        file.seek(SeekFrom::Start(offset))?;
    }
    if !(file_type && movie && media) {
        return Err("Android screenrecord returned an incomplete MP4".into());
    }
    Ok(())
}
