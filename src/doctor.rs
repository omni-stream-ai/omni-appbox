use crate::browser::Browser;
use crate::local::{Result, request_at, unique};
use serde_json::{Value, json};
use std::fs::{self, DirBuilder, File};
use std::io::Read;
use std::os::unix::{fs::DirBuilderExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const MARKER: &str = "AppBox doctor fixture";
const POLL_INTERVAL: Duration = Duration::from_millis(25);
const USAGE: &str = "appbox doctor [--experience] [--recording] [--json]";

pub(crate) fn run(args: &[String]) -> Result<()> {
    if matches!(args, [flag] if matches!(flag.as_str(), "-h" | "--help")) {
        println!("{USAGE}");
        return Ok(());
    }
    let mut experience = false;
    let mut recording = false;
    for arg in args {
        match arg.as_str() {
            "--experience" => experience = true,
            "--recording" => recording = true,
            "--json" => {}
            _ => return Err(format!("usage: {USAGE}").into()),
        }
    }
    let executable = Browser::executable();
    let mut checks = json!({
        "browser": {"status":"skipped"},
        "experience": {"status":"skipped"},
        "recording": {"status":"skipped"},
        "cleanup": {"status":"skipped"}
    });
    let work = Workspace::new();
    if let Ok(work) = &work {
        probe(work, "headless", recording, &mut checks);
        if experience {
            probe(work, "desktop", false, &mut checks);
        }
    } else if let Err(error) = &work {
        checks["browser"] = failed(error);
        if experience {
            checks["experience"] = failed(error);
        }
        if recording {
            checks["recording"] = failed(error);
        }
    }
    if let Ok(work) = work {
        let cleanup = work.remove();
        if checks["cleanup"]["status"] != "fail" {
            checks["cleanup"] = outcome(cleanup);
        }
    }
    let ok = checks
        .as_object()
        .unwrap()
        .values()
        .all(|item| item["status"] != "fail");
    println!(
        "{}",
        json!({
            "ok": ok,
            "browser_executable": executable.ok(),
            "checks": checks
        })
    );
    if ok {
        Ok(())
    } else {
        Err("deployment self-check failed".into())
    }
}

fn failed(error: &dyn std::fmt::Display) -> Value {
    json!({"status":"fail","error":error.to_string()})
}

fn outcome(result: Result<()>) -> Value {
    match result {
        Ok(()) => json!({"status":"pass"}),
        Err(error) => failed(&error),
    }
}

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Result<Self> {
        // Keep the private state path short enough for the worker's Unix socket.
        let dir = Path::new("/tmp").join(format!("appbox-doctor-{}", &unique()?[..16]));
        DirBuilder::new().mode(0o700).create(&dir)?;
        let work = Self(dir);
        fs::create_dir(work.0.join("fixture"))?;
        fs::create_dir(work.0.join("home"))?;
        fs::create_dir(work.0.join("tmp"))?;
        DirBuilder::new()
            .mode(0o700)
            .create(work.0.join("runtime"))?;
        fs::write(
            work.0.join("fixture/index.html"),
            format!(
                "<!doctype html><meta charset=utf-8><link rel=icon href='data:,'><h1>{MARKER}</h1>"
            ),
        )?;
        Ok(work)
    }

    fn remove(&self) -> Result<()> {
        fs::remove_dir_all(&self.0)?;
        Ok(())
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn probe(work: &Workspace, mode: &str, recording: bool, checks: &mut Value) {
    let check = if mode == "desktop" {
        "experience"
    } else {
        "browser"
    };
    let state = work.0.join(mode);
    match Session::start(work, &state, mode) {
        Ok(mut session) => {
            let result = session.verify_fixture(mode);
            checks[check] = outcome(result);
            if recording {
                checks["recording"] = outcome(session.verify_recording());
            }
            if let Err(error) = session.stop() {
                checks["cleanup"] = failed(&error);
            }
        }
        Err(error) => {
            checks[check] = failed(&error);
            if recording {
                checks["recording"] = failed(&"headless worker was unavailable");
            }
        }
    }
}

struct Worker(Child);

impl Worker {
    fn wait(&mut self, timeout: Duration) -> Result<ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.0.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                return Err("worker exit timed out".into());
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            // The worker starts in a new process group with Chrome, Xvfb, and FFmpeg.
            unsafe { libc::kill(-(self.0.id() as i32), libc::SIGKILL) };
            let _ = self.0.wait();
        }
    }
}

struct Session {
    worker: Worker,
    root: PathBuf,
    id: String,
    display_socket: Option<PathBuf>,
}

impl Session {
    fn start(work: &Workspace, state: &Path, mode: &str) -> Result<Self> {
        let status_path = work.0.join(format!("{mode}.out"));
        let stderr_path = work.0.join(format!("{mode}.err"));
        let mut worker = Worker(
            Command::new(std::env::current_exe()?)
                .process_group(0)
                .env("APPBOX_DOCTOR", "1")
                .env("HOME", work.0.join("home"))
                .env("XDG_STATE_HOME", state)
                .env("XDG_RUNTIME_DIR", work.0.join("runtime"))
                .env("XDG_DATA_HOME", work.0.join("home/.local/share"))
                .env("XDG_CONFIG_HOME", work.0.join("home/.config"))
                .env("XDG_CACHE_HOME", work.0.join("home/.cache"))
                .env("TMPDIR", work.0.join("tmp"))
                .env_remove("DISPLAY")
                .env_remove("WAYLAND_DISPLAY")
                .env_remove("XAUTHORITY")
                .env_remove("SESSION_MANAGER")
                .env_remove("PULSE_SERVER")
                .env_remove("PIPEWIRE_REMOTE")
                .env_remove("DBUS_SESSION_BUS_ADDRESS")
                .env_remove("APPBOX_OWNER_TOKEN")
                .env_remove("OMNI_CODE_APPBOX_OWNER_TOKEN")
                .args(["worker", "doctor"])
                .arg(work.0.join("fixture"))
                .args(["", mode, "", "", "60"])
                .stdin(Stdio::null())
                .stdout(File::create(&status_path)?)
                .stderr(File::create(&stderr_path)?)
                .spawn()?,
        );
        let root = state.join("appbox");
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            let output = fs::read_to_string(&status_path)?;
            if let Some((line, _)) = output.split_once('\n')
                && line.starts_with("local-")
            {
                return Ok(Self {
                    worker,
                    root,
                    id: line.to_owned(),
                    display_socket: None,
                });
            }
            if let Some(status) = worker.0.try_wait()? {
                let mut stderr = String::new();
                File::open(&stderr_path)?
                    .take(2048)
                    .read_to_string(&mut stderr)?;
                return Err(if !output.trim().is_empty() {
                    output.trim().trim_start_matches("error: ").to_owned()
                } else if stderr.trim().is_empty() {
                    format!("worker exited with {status}")
                } else {
                    stderr.trim().to_owned()
                }
                .into());
            }
            if Instant::now() >= deadline {
                return Err("worker startup timed out".into());
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    fn request(&self, args: &[&str]) -> Result<Value> {
        let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        request_at(&self.root, &self.id, &args)
    }

    fn evidence(&self) -> PathBuf {
        self.root.join("recordings").join(&self.id)
    }

    fn verify_fixture(&mut self, mode: &str) -> Result<()> {
        let info = self.request(&["info"])?;
        if info["mode"] != mode || info["profile"] != "temporary" {
            return Err("worker reported unexpected mode or profile".into());
        }
        if mode == "desktop" {
            let display = info["display"]
                .as_str()
                .and_then(|display| display.strip_prefix(':'))
                .filter(|display| display.parse::<u32>().is_ok())
                .ok_or("worker did not report a private Xvfb display")?;
            let socket = PathBuf::from(format!("/tmp/.X11-unix/X{display}"));
            if !socket.try_exists()? {
                return Err("private Xvfb socket is missing".into());
            }
            self.display_socket = Some(socket);
        }
        let check = self.request(&["check", MARKER])?;
        if check["found"] != true {
            return Err("fixture text was not rendered".into());
        }
        let png = check["screenshot"]
            .as_str()
            .ok_or("missing screenshot name")?;
        let mut signature = [0; 8];
        File::open(self.evidence().join(png))?.read_exact(&mut signature)?;
        if signature != *b"\x89PNG\r\n\x1a\n" {
            return Err("invalid screenshot".into());
        }
        if self.read_report()?["checks"].get(0) != Some(&check) {
            return Err("fixture check missing from the evidence report".into());
        }
        Ok(())
    }

    fn verify_recording(&self) -> Result<()> {
        self.request(&["record"])?;
        std::thread::sleep(Duration::from_millis(700));
        self.request(&["finish"])?;
        for entry in fs::read_dir(self.evidence())? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "mp4") {
                let mut header = [0; 12];
                File::open(path)?.read_exact(&mut header)?;
                if &header[4..8] == b"ftyp" {
                    return Ok(());
                }
            }
        }
        Err("recording did not publish an MP4 segment".into())
    }

    fn stop(&mut self) -> Result<()> {
        let response = self.request(&["stop"]);
        let status = self.worker.wait(Duration::from_secs(5))?;
        response?;
        if !status.success() || self.root.join(&self.id).try_exists()? {
            return Err("worker left its runtime directory after stopping".into());
        }
        if let Some(socket) = &self.display_socket
            && socket.try_exists()?
        {
            return Err("worker left its private Xvfb socket after stopping".into());
        }
        if !self.read_report()?["ended"].is_number() {
            return Err("worker did not finalize its evidence report".into());
        }
        Ok(())
    }

    fn read_report(&self) -> Result<Value> {
        let report = File::open(self.evidence().join(format!("{}-report.json", self.id)))?;
        Ok(serde_json::from_reader(report)?)
    }
}
