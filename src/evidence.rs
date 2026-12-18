use crate::local::{Result, Session, root, unique};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const REPORT_RESERVE_BYTES: i64 = 512 * 1024;
pub(crate) const SESSION_VIDEO_LIMIT: u64 = 1024 * 1024 * 1024;
pub(crate) const REPORT_RESERVE_NAME: &str = ".metadata-reserve";

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub fn directory(id: &str) -> Result<PathBuf> {
    crate::runtime::validate_name("session", id)?;
    if !id.starts_with("local-") {
        return Err("invalid local session".into());
    }
    Ok(root()?.join("recordings").join(id))
}

pub fn reserve_report_space(id: &str) -> Result<()> {
    let path = directory(id)?.join(REPORT_RESERVE_NAME);
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    let result = unsafe { libc::posix_fallocate(file.as_raw_fd(), 0, REPORT_RESERVE_BYTES) };
    if result != 0 {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(std::io::Error::from_raw_os_error(result).into());
    }
    file.sync_all()?;
    Ok(())
}

pub fn release_report_space(id: &str) -> Result<()> {
    let path = directory(id)?.join(REPORT_RESERVE_NAME);
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}
pub fn log(id: &str, action: &str) -> Result<()> {
    let dir = directory(id)?;
    fs::create_dir_all(&dir)?;
    let path = dir.join("events.jsonl");
    if path.metadata().is_ok_and(|m| m.len() > 1024 * 1024) {
        fs::rename(&path, dir.join("previous.jsonl"))?;
    }
    let mut out = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(out, "{}", json!({"time":now(),"action":action}))?;
    Ok(())
}
pub fn events(id: &str) -> Result<Vec<Value>> {
    let path = directory(id)?.join("events.jsonl");
    Ok(fs::read_to_string(path)?
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect())
}
pub fn snapshot(id: &str, session: &mut Session) -> Result<String> {
    crate::storage::check_writes()?;
    let bytes = STANDARD.decode(session.screenshot(false)?)?;
    let name = format!("{id}-{}-{}.png", now(), &unique()?[..6]);
    let dest = directory(id)?.join(&name);
    let tmp = dest.with_extension("part");
    if let Err(error) = fs::write(&tmp, bytes).and_then(|()| fs::rename(&tmp, dest)) {
        let _ = fs::remove_file(tmp);
        return Err(error.into());
    }
    Ok(name)
}

pub(crate) fn check_video_budget(dir: &std::path::Path, limit: u64) -> Result<()> {
    let mut bytes = 0_u64;
    for file in fs::read_dir(dir)? {
        let file = file?;
        if file.file_type()?.is_file()
            && file
                .path()
                .extension()
                .is_some_and(|ext| ext == "mp4" || ext == "part")
        {
            bytes = bytes.saturating_add(file.metadata()?.len());
            if bytes >= limit {
                return Err("session recording limit reached".into());
            }
        }
    }
    Ok(())
}

pub struct Recorder {
    child: Child,
    _lock: File,
    dir: PathBuf,
    prefix: String,
    next: Instant,
    started: Instant,
    frames: u64,
}
impl Recorder {
    pub fn start(id: &str) -> Result<Self> {
        crate::storage::check_writes()?;
        let dir = directory(id)?;
        fs::create_dir_all(&dir)?;
        let lock = File::create(dir.join(".lock"))?;
        lock.try_lock()?;
        check_video_budget(&dir, SESSION_VIDEO_LIMIT)?;
        let prefix = format!("{id}-{}-{}", now(), &unique()?[..6]);
        let mut command =
            Command::new(std::env::var_os("APPBOX_FFMPEG").unwrap_or_else(|| "ffmpeg".into()));
        command
            .current_dir(&dir)
            .args([
                "-loglevel",
                "error",
                "-f",
                "mjpeg",
                "-framerate",
                "5",
                "-vcodec",
                "mjpeg",
                "-i",
                "pipe:0",
                "-map",
                "0:v:0",
                "-an",
                "-c:v",
                "libx264",
                "-threads",
                "2",
                "-preset",
                "veryfast",
                "-pix_fmt",
                "yuv420p",
                "-vf",
                "pad=ceil(iw/2)*2:ceil(ih/2)*2",
                "-g",
                "50",
                "-f",
                "segment",
                "-segment_time",
                "10",
                "-reset_timestamps",
                "1",
                "-segment_format",
                "mp4",
            ])
            .arg(format!("{prefix}-%05d.part"))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(File::create(dir.join("encoder.log"))?);
        let parent = std::process::id();
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() as u32 != parent {
                    return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
        let child = command
            .spawn()
            .map_err(|e| format!("FFmpeg unavailable: {e}"))?;
        Ok(Self {
            child,
            _lock: lock,
            dir,
            prefix,
            next: Instant::now(),
            started: Instant::now(),
            frames: 0,
        })
    }
    fn publish(&self, finished: bool) -> Result<u64> {
        let mut files = Vec::new();
        let mut size = 0;
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(&self.prefix)
            {
                size += entry.metadata()?.len();
                if entry.path().extension().is_some_and(|e| e == "part") {
                    files.push(entry.path());
                }
            }
        }
        files.sort();
        if !finished {
            files.pop();
        }
        for path in files {
            if path.metadata()?.len() > 0 {
                fs::rename(&path, path.with_extension("mp4"))?;
            }
        }
        Ok(size)
    }
    pub fn tick(&mut self, session: &mut Session) -> Result<()> {
        if Instant::now() < self.next {
            return Ok(());
        }
        if self.child.try_wait()?.is_some() {
            return Err("encoder stopped".into());
        }
        let data = STANDARD.decode(session.screenshot(true)?)?;
        self.child
            .stdin
            .as_mut()
            .ok_or("closed encoder")?
            .write_all(&data)?;
        self.frames += 1;
        self.next = self.started + Duration::from_millis(200 * self.frames);
        if self.frames % 10 == 1 {
            self.publish(false)?;
            check_video_budget(&self.dir, SESSION_VIDEO_LIMIT)?;
            crate::storage::check_writes()?;
        }
        Ok(())
    }
    pub fn finish(mut self) -> Result<()> {
        drop(self.child.stdin.take());
        let status = self.child.wait()?;
        if !status.success() {
            self.publish(false)?;
            self.remove_partial_segments()?;
            return Err(self.encoder_error().into());
        }
        if self.publish(true)? == 0 {
            return Err(format!("recording failed: {}", self.encoder_log()?).into());
        }
        Ok(())
    }

    fn remove_partial_segments(&self) -> Result<()> {
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(&self.prefix)
                && entry
                    .path()
                    .extension()
                    .is_some_and(|extension| extension == "part")
            {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    fn encoder_log(&self) -> Result<String> {
        Ok(fs::read_to_string(self.dir.join("encoder.log"))?
            .chars()
            .take(500)
            .collect())
    }

    fn encoder_error(&self) -> String {
        self.encoder_log()
            .map(|log| format!("recording failed: {log}"))
            .unwrap_or_else(|error| format!("recording failed: {error}"))
    }
}
impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn report(id: &str) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(
        directory(id)?.join(format!("{id}-report.json")),
    )?)?)
}

pub fn save_report(id: &str, report: &Value) -> Result<()> {
    let dir = directory(id)?;
    let temp = dir.join("report.tmp");
    fs::write(&temp, serde_json::to_vec_pretty(report)?)?;
    fs::rename(temp, dir.join(format!("{id}-report.json")))?;
    Ok(())
}

pub fn check(id: &str, session: &mut Session, text: &str) -> Result<Value> {
    if text.trim().is_empty() || text.len() > 1024 {
        return Err("expected text must be 1..1024 bytes".into());
    }
    let expression = format!(
        "document.body.innerText.includes({})",
        serde_json::to_string(text)?
    );
    let value = session.browser()?.call(
        "Runtime.evaluate",
        json!({"expression":expression,"returnByValue":true}),
    )?;
    let found = value["result"]["value"]
        .as_bool()
        .ok_or("could not read rendered text")?;
    let image = snapshot(id, session)?;
    let item = json!({"expected_text":text,"found":found,"screenshot":image,"time":now()});
    let mut report = report(id)?;
    report["checks"]
        .as_array_mut()
        .ok_or("invalid report")?
        .push(item.clone());
    save_report(id, &report)?;
    log(
        id,
        if found {
            "check passed"
        } else {
            "check failed"
        },
    )?;
    Ok(item)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::fs::PermissionsExt, process::Command};

    #[test]
    fn failed_encoder_keeps_closed_segments_and_removes_partial_segment() {
        let dir = std::env::temp_dir().join(format!("appbox-recorder-{}", unique().unwrap()));
        fs::create_dir(&dir).unwrap();
        let encoder = dir.join("encoder-fails");
        fs::write(&encoder, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&encoder, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(dir.join("encoder.log"), "simulated disk write failure").unwrap();
        let prefix = "local-test-run".to_owned();
        let closed = dir.join(format!("{prefix}-00000.part"));
        let partial = dir.join(format!("{prefix}-00001.part"));
        fs::write(&closed, b"closed segment").unwrap();
        fs::write(&partial, b"incomplete segment").unwrap();
        fs::write(dir.join("previous-recording.mp4"), b"published").unwrap();
        let child = Command::new(&encoder)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let recorder = Recorder {
            child,
            _lock: File::create(dir.join(".lock")).unwrap(),
            dir: dir.clone(),
            prefix,
            next: Instant::now(),
            started: Instant::now(),
            frames: 0,
        };

        let error = recorder.finish().unwrap_err();

        assert!(error.to_string().contains("simulated disk write failure"));
        assert!(dir.join("local-test-run-00000.mp4").exists());
        assert!(!partial.exists());
        assert!(check_video_budget(&dir, 23).is_err());
        assert!(check_video_budget(&dir, 24).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }
}
