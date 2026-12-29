use crate::browser::{Browser, Process, ViewportPreset};
use crate::runtime::{canonical_static_dir, validate_name};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

static SUPERVISED_GROUP: AtomicI32 = AtomicI32::new(0);
static SUPERVISOR_STOPPING: AtomicBool = AtomicBool::new(false);

extern "C" fn stop_project_group(_: libc::c_int) {
    SUPERVISOR_STOPPING.store(true, Ordering::Relaxed);
    let group = SUPERVISED_GROUP.load(Ordering::Relaxed);
    if group > 0 {
        unsafe {
            libc::kill(-group, libc::SIGTERM);
        }
    }
}

pub fn project_supervisor(args: &[String]) -> Result<()> {
    let [cwd, argv_json] = args else {
        return Err("bad project supervisor arguments".into());
    };
    let cwd = Path::new(cwd);
    if !cwd.is_absolute() || !cwd.is_dir() {
        return Err("project supervisor directory must be an existing absolute path".into());
    }
    let argv: Vec<String> = serde_json::from_str(argv_json)?;
    let executable = argv
        .first()
        .filter(|value| !value.is_empty())
        .ok_or("empty project command")?;
    SUPERVISOR_STOPPING.store(false, Ordering::Relaxed);
    let handler = stop_project_group as *const () as libc::sighandler_t;
    let previous = unsafe { libc::signal(libc::SIGTERM, handler) };
    if previous == libc::SIG_ERR {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut command = Command::new(executable);
    command
        .args(&argv[1..])
        .current_dir(cwd)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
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
    let mut child = command.spawn()?;
    let group = child.id() as i32;
    SUPERVISED_GROUP.store(group, Ordering::Relaxed);
    let status = loop {
        if SUPERVISOR_STOPPING.load(Ordering::Relaxed) {
            let _ = unsafe { libc::kill(-group, libc::SIGTERM) };
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let _ = unsafe { libc::kill(-group, libc::SIGTERM) };
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline && unsafe { libc::kill(-group, 0) == 0 } {
        std::thread::sleep(Duration::from_millis(25));
    }
    if unsafe { libc::kill(-group, 0) == 0 } {
        let _ = unsafe { libc::kill(-group, libc::SIGKILL) };
    }
    if !SUPERVISOR_STOPPING.load(Ordering::Relaxed) && !status.success() {
        Err(format!("project command exited with {status}").into())
    } else {
        Ok(())
    }
}

pub(crate) fn root() -> Result<PathBuf> {
    let dir = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or(PathBuf::from(std::env::var_os("HOME").ok_or("no HOME")?).join(".local/state"))
        .join("appbox");
    DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    Ok(dir)
}

pub(crate) fn unique() -> Result<String> {
    Ok(fs::read_to_string("/proc/sys/kernel/random/uuid")?
        .trim()
        .replace('-', ""))
}

pub(crate) fn request(id: &str, args: &[String]) -> Result<Value> {
    request_at(&root()?, id, args)
}

pub(crate) fn request_at(root: &Path, id: &str, args: &[String]) -> Result<Value> {
    validate_name("session", id)?;
    if !id.starts_with("local-") {
        return Err("local session required".into());
    }
    let mut stream = UnixStream::connect(root.join(id).join("ipc"))?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    serde_json::to_writer(&stream, args)?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes)?;
    let response: Value = serde_json::from_slice(&bytes)?;
    if let Some(error) = response["error"].as_str() {
        return Err(error.to_string().into());
    }
    Ok(response)
}

struct AppLog {
    file: File,
    written: u64,
}

struct ProjectProcess {
    child: Child,
    log_path: PathBuf,
    log: Arc<Mutex<AppLog>>,
    readers: Vec<JoinHandle<()>>,
    stopped: bool,
}

impl ProjectProcess {
    fn start(
        run: &crate::projects::ProjectRun,
        target: &str,
        session_dir: &Path,
        display: Option<&str>,
    ) -> Result<Self> {
        let address = project_url_address(target).ok_or("invalid local project URL")?;
        if TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_ok() {
            return Err(
                "project URL already has a listener before the configured command starts".into(),
            );
        }
        Self::spawn(run, session_dir, display, false)
    }

    fn spawn(
        run: &crate::projects::ProjectRun,
        session_dir: &Path,
        display: Option<&str>,
        native: bool,
    ) -> Result<Self> {
        let log_path = session_dir.join("project.log");
        let log = Arc::new(Mutex::new(AppLog {
            file: File::create(&log_path)?,
            written: 0,
        }));
        let argv = if native {
            let mut argv = vec!["dbus-run-session".to_owned(), "--".to_owned()];
            argv.extend_from_slice(&run.argv);
            serde_json::to_string(&argv)?
        } else {
            serde_json::to_string(&run.argv)?
        };
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args([
                "project-supervisor",
                run.cwd.to_str().ok_or("project path must be UTF-8")?,
                &argv,
            ])
            .process_group(0)
            .env_remove("APPBOX_OWNER_TOKEN")
            .env_remove("OMNI_CODE_APPBOX_OWNER_TOKEN")
            .env_remove("APPBOX_MCP_PROJECT")
            .env_remove("APPBOX_MCP_TARGET")
            .env_remove("APPBOX_MCP_PROFILE")
            .env_remove("APPBOX_MCP_RUNTIME")
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("XAUTHORITY")
            .env_remove("SESSION_MANAGER")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(display) = display {
            command
                .env("DISPLAY", display)
                .env("XAUTHORITY", session_dir.join("auth"));
        }
        if native {
            crate::native::configure_environment(
                &mut command,
                session_dir,
                display.ok_or("missing native display")?,
            )?;
        }
        terminate_with_worker(&mut command);
        let mut child = command.spawn()?;
        let stdout = child.stdout.take().ok_or("project stdout unavailable")?;
        let stderr = child.stderr.take().ok_or("project stderr unavailable")?;
        let readers = vec![
            spawn_log_reader(stdout, Arc::clone(&log)),
            spawn_log_reader(stderr, Arc::clone(&log)),
        ];
        Ok(Self {
            child,
            log_path,
            log,
            readers,
            stopped: false,
        })
    }

    fn wait_until_ready(&mut self, target: &str, lifetime: SessionLifetime) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            lifetime.check_owner()?;
            if project_url_ready(target) {
                return Ok(());
            }
            if let Some(status) = self.child.try_wait()? {
                self.join_log_readers();
                return Err(format!(
                    "project command exited before the URL became ready ({status})\n{}",
                    self.log_tail()
                )
                .into());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Err(format!(
            "project URL did not become ready within 60 seconds\n{}",
            self.log_tail()
        )
        .into())
    }

    fn try_wait(&mut self) -> Result<Option<std::process::ExitStatus>> {
        Ok(self.child.try_wait()?)
    }

    fn log_tail(&self) -> String {
        let Ok(_log) = self.log.lock() else {
            return "project log is unavailable".into();
        };
        let Ok(bytes) = fs::read(&self.log_path) else {
            return String::new();
        };
        let start = bytes.len().saturating_sub(16 * 1024);
        String::from_utf8_lossy(&bytes[start..]).into_owned()
    }

    fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        let process_group = self.child.id() as i32;
        if matches!(self.child.try_wait(), Ok(None)) {
            unsafe {
                libc::kill(-process_group, libc::SIGTERM);
            }
        }
        for _ in 0..20 {
            let _ = self.child.try_wait();
            if unsafe { libc::kill(-process_group, 0) != 0 } {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if unsafe { libc::kill(-process_group, 0) == 0 } {
            unsafe {
                libc::kill(-process_group, libc::SIGKILL);
            }
        }
        let _ = self.child.wait();
        self.join_log_readers();
    }

    fn join_log_readers(&mut self) {
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
    }
}

fn spawn_log_reader<R: Read + Send + 'static>(
    mut stream: R,
    log: Arc<Mutex<AppLog>>,
) -> JoinHandle<()> {
    const LOG_LIMIT: u64 = 16 * 1024 * 1024;
    std::thread::spawn(move || {
        let mut buffer = [0; 8192];
        while let Ok(count) = stream.read(&mut buffer) {
            if count == 0 {
                break;
            }
            let Ok(mut log) = log.lock() else {
                break;
            };
            let remaining = LOG_LIMIT.saturating_sub(log.written) as usize;
            let keep = count.min(remaining);
            if keep > 0 {
                if log.file.write_all(&buffer[..keep]).is_err() {
                    log.written = LOG_LIMIT;
                    continue;
                }
                log.written += keep as u64;
                let _ = log.file.flush();
            }
        }
    })
}

impl Drop for ProjectProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

fn project_url_ready(target: &str) -> bool {
    let Ok(url) = url::Url::parse(target) else {
        return false;
    };
    let Some(address) = project_url_address(target) else {
        return false;
    };
    let port = url.port_or_known_default().unwrap();
    let host_header = match url.host() {
        Some(url::Host::Ipv4(host)) => format!("{host}:{port}"),
        Some(url::Host::Ipv6(host)) => format!("[{host}]:{port}"),
        Some(url::Host::Domain(host)) => format!("{host}:{port}"),
        None => return false,
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&address, Duration::from_millis(200)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let path = if url.query().is_some() {
        format!("{}?{}", url.path(), url.query().unwrap())
    } else {
        url.path().to_owned()
    };
    if write!(
        stream,
        "HEAD {path} HTTP/1.0\r\nHost: {host_header}\r\nConnection: close\r\n\r\n"
    )
    .is_err()
    {
        return false;
    }
    let mut status_line = String::new();
    if BufReader::new(stream).read_line(&mut status_line).is_err() {
        return false;
    }
    status_line
        .split_whitespace()
        .nth(1)
        .and_then(|status| status.parse::<u16>().ok())
        .is_some_and(|status| (200..400).contains(&status))
}

fn project_url_address(target: &str) -> Option<SocketAddr> {
    let url = url::Url::parse(target).ok()?;
    let port = url.port_or_known_default()?;
    match url.host()? {
        url::Host::Ipv4(address) if address.is_loopback() => {
            Some(SocketAddr::from((address, port)))
        }
        url::Host::Ipv6(address) if address.is_loopback() => {
            Some(SocketAddr::new(std::net::IpAddr::V6(address), port))
        }
        url::Host::Domain(domain) if domain.eq_ignore_ascii_case("localhost") => {
            Some(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
        }
        _ => None,
    }
}

fn start(project: &str, target: &str, profile: &str, mode: &str) -> Result<()> {
    println!("{}", start_session(project, target, profile, mode)?);
    Ok(())
}

pub(crate) enum SessionProfile<'a> {
    Default,
    Temporary,
    Personal(&'a str),
    Template(&'a str),
    FirefoxPath(&'a str),
}

#[derive(Clone, Copy)]
pub(crate) enum SessionLifetime {
    Independent,
    Managed(u64),
    Mcp(u32),
}

impl From<Option<u64>> for SessionLifetime {
    fn from(seconds: Option<u64>) -> Self {
        seconds.map_or(Self::Independent, Self::Managed)
    }
}

impl SessionLifetime {
    fn owner_exited(self) -> bool {
        matches!(self, Self::Mcp(owner) if unsafe { libc::getppid() } as u32 != owner)
    }

    fn check_owner(self) -> Result<()> {
        if self.owner_exited() {
            return Err("MCP owner exited during session startup".into());
        }
        Ok(())
    }
}

pub(crate) fn start_session(
    project: &str,
    target: &str,
    profile: &str,
    mode: &str,
) -> Result<String> {
    let profile = if profile.is_empty() {
        SessionProfile::Temporary
    } else {
        SessionProfile::Personal(profile)
    };
    start_session_with_run(
        project,
        target,
        profile,
        mode,
        None,
        None,
        SessionLifetime::Independent,
    )
}

pub(crate) fn start_configured_session(
    project: &str,
    target: &str,
    profile: &str,
    mode: &str,
    run: Option<&crate::projects::ProjectRun>,
    viewport: Option<ViewportPreset>,
    lifetime: SessionLifetime,
) -> Result<String> {
    let profile = if profile.is_empty() {
        SessionProfile::Default
    } else {
        SessionProfile::Personal(profile)
    };
    if target.is_empty() {
        return crate::projects::start_saved_project_with_profile(
            project, profile, mode, viewport, lifetime,
        );
    }
    start_session_with_run(project, target, profile, mode, run, viewport, lifetime)
}

pub(crate) fn start_agent_session(
    project: &str,
    target: &str,
    profile: &str,
    mode: &str,
) -> Result<String> {
    start_configured_session(
        project,
        target,
        profile,
        mode,
        None,
        None,
        SessionLifetime::Independent,
    )
}

pub(crate) fn parse_managed_lease_seconds(value: Option<&Value>) -> Result<Option<u64>> {
    value
        .map(|value| validate_managed_lease_seconds(value.as_u64()))
        .transpose()
}

fn validate_managed_lease_seconds(seconds: Option<u64>) -> Result<u64> {
    seconds
        .filter(|seconds| (1..=600).contains(seconds))
        .ok_or_else(|| "managed_lease_seconds must be an integer from 1 to 600".into())
}

pub(crate) fn take_over(info: &Value) -> Result<String> {
    if info["runtime"] == "android" {
        return crate::projects::start_android_desktop(
            info["project"].as_str().ok_or("missing project")?,
            SessionLifetime::Independent,
        );
    }
    if info["runtime"] == "native" {
        return crate::projects::start_native_project(
            info["project"].as_str().ok_or("missing project")?,
            ViewportPreset::from_value(&info["viewport"])?,
            parse_managed_lease_seconds(info.get("managed_lease_seconds"))?.into(),
        );
    }
    start_session_with_run(
        info["project"].as_str().ok_or("missing project")?,
        info["target"].as_str().ok_or("missing target")?,
        SessionProfile::Temporary,
        "desktop",
        None,
        ViewportPreset::from_value(&info["viewport"])?,
        parse_managed_lease_seconds(info.get("managed_lease_seconds"))?.into(),
    )
}

pub(crate) fn start_session_with_run(
    project: &str,
    target: &str,
    profile: SessionProfile<'_>,
    mode: &str,
    run: Option<&crate::projects::ProjectRun>,
    viewport: Option<ViewportPreset>,
    lifetime: SessionLifetime,
) -> Result<String> {
    if !matches!(mode, "headless" | "desktop" | "realtime") {
        return Err("mode must be headless, desktop, or realtime".into());
    }
    validate_name("project", project)?;
    let firefox_profile_path = match &profile {
        SessionProfile::FirefoxPath(path) => Some((*path).to_owned()),
        _ => None,
    };
    let (profile, profile_template) = match profile {
        SessionProfile::Personal(name) => {
            validate_name("profile", name)?;
            (name, None)
        }
        SessionProfile::Template(name) => {
            validate_name("profile template", name)?;
            ("", Some(name))
        }
        SessionProfile::Default | SessionProfile::Temporary => ("", None),
        SessionProfile::FirefoxPath(_) => ("", None),
    };
    start_worker(
        project,
        target,
        profile,
        mode,
        WorkerOptions {
            run: run.cloned(),
            viewport,
            lifetime,
            profile_template: profile_template.map(str::to_owned),
            firefox_profile_path,
        },
    )
}

pub(crate) fn start_native_session(
    project: &str,
    run: &crate::projects::ProjectRun,
    viewport: Option<ViewportPreset>,
    lifetime: SessionLifetime,
    mode: &str,
) -> Result<String> {
    if !matches!(mode, "desktop" | "realtime") {
        return Err("Native sessions require desktop or realtime mode".into());
    }
    start_worker(
        project,
        "",
        "",
        if mode == "realtime" {
            "native-realtime"
        } else {
            "native"
        },
        WorkerOptions {
            run: Some(run.clone()),
            viewport,
            lifetime,
            profile_template: None,
            firefox_profile_path: None,
        },
    )
}

pub(crate) fn start_android_session(
    project: &str,
    lifetime: SessionLifetime,
    mode: &str,
) -> Result<String> {
    validate_name("project", project)?;
    if !matches!(mode, "desktop" | "realtime") {
        return Err("Android sessions require desktop or realtime mode".into());
    }
    start_worker(
        project,
        "",
        "",
        if mode == "realtime" {
            "android-realtime"
        } else {
            "android"
        },
        WorkerOptions {
            run: None,
            viewport: None,
            lifetime,
            profile_template: None,
            firefox_profile_path: None,
        },
    )
}

fn start_worker(
    project: &str,
    target: &str,
    profile: &str,
    mode: &str,
    options: WorkerOptions,
) -> Result<String> {
    let WorkerOptions {
        run,
        viewport,
        lifetime,
        profile_template,
        firefox_profile_path,
    } = options;
    let mut command = Command::new(std::env::current_exe()?);
    command
        .process_group(0)
        .env_remove("APPBOX_OWNER_TOKEN")
        .env_remove("OMNI_CODE_APPBOX_OWNER_TOKEN")
        .args(["worker", project, target, profile, mode]);
    let (managed_lease_seconds, owner_pid) = match lifetime {
        SessionLifetime::Independent => (String::new(), String::new()),
        SessionLifetime::Managed(seconds) => (seconds.to_string(), String::new()),
        SessionLifetime::Mcp(owner) => (String::new(), owner.to_string()),
    };
    let run = run.map_or_else(String::new, |run| {
        serde_json::json!({"cwd":run.cwd,"argv":run.argv}).to_string()
    });
    command.args([
        run.as_str(),
        viewport.map_or("", |viewport| viewport.name),
        &managed_lease_seconds,
        profile_template.as_deref().unwrap_or_default(),
        &owner_pid,
        firefox_profile_path.as_deref().unwrap_or(""),
    ]);
    let mut worker = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut status = String::new();
    let mut stdout = BufReader::new(worker.stdout.take().unwrap());
    stdout.read_line(&mut status)?;
    if !status.starts_with("local-") {
        let mut diagnostic = String::new();
        stdout.read_to_string(&mut diagnostic)?;
        let _ = worker.wait();
        let application = match mode {
            "native" => "native desktop",
            "android" => "Android application",
            _ => "browser",
        };
        return Err(format!(
            "failed to start {application}: {}{}",
            status.trim_end(),
            diagnostic
        )
        .into());
    }
    std::thread::spawn(move || {
        let _ = worker.wait();
    });
    Ok(status.trim().to_owned())
}

pub fn run(args: &[String]) -> Result<()> {
    match args[0].as_str() {
        "start" if (3..=4).contains(&args.len()) => start(
            &args[1],
            &args[2],
            args.get(3).map_or("", String::as_str),
            "headless",
        ),
        "list" if args.len() == 1 => {
            println!("SESSION_ID\tPROJECT_ID\tPROFILE\tMODE\tDISPLAY");
            for entry in fs::read_dir(root()?)? {
                let id = entry?.file_name().to_string_lossy().into_owned();
                if id.starts_with("local-")
                    && let Ok(info) = request(&id, &["info".into()])
                {
                    println!(
                        "{}\t{}\t{}\t{}\t{}",
                        id,
                        info["project"].as_str().unwrap_or("-"),
                        info["profile"].as_str().unwrap_or("-"),
                        info["mode"].as_str().unwrap_or("-"),
                        info["display"].as_str().unwrap_or("-")
                    );
                }
            }
            Ok(())
        }
        "takeover" if args.len() == 2 => {
            let info = request(&args[1], &["info".into()])?;
            println!("{}", take_over(&info)?);
            Ok(())
        }
        "screenshot" if args.len() == 3 => {
            let data = request(&args[1], &["screenshot".into()])?;
            fs::write(
                &args[2],
                STANDARD.decode(data.as_str().ok_or("missing screenshot")?)?,
            )?;
            Ok(())
        }
        "check" | "wait" | "report" | "console" | "record" | "finish" | "snapshot" | "events"
        | "accessibility" | "logs" | "click" | "type" | "stop"
            if args.len() >= 2 =>
        {
            let mut action = args.to_vec();
            action.remove(1);
            let output = request(&args[1], &action)?;
            if !output.is_null() {
                println!("{output}");
            }
            Ok(())
        }
        _ => Err("invalid arguments, see appbox --help".into()),
    }
}

fn serve(dir: PathBuf, profile: &Path) -> Result<String> {
    let port_file = profile.join("port");
    let port = if port_file.exists() {
        fs::read_to_string(&port_file)?.parse::<u16>()?
    } else {
        0
    };
    let server = tiny_http::Server::http(("127.0.0.1", port)).map_err(|e| e.to_string())?;
    let addr = server.server_addr().to_ip().ok_or("invalid address")?;
    fs::write(port_file, addr.port().to_string())?;
    std::thread::spawn(move || {
        for req in server.incoming_requests() {
            let path = req.url().split('?').next().unwrap_or("/");
            let path = percent_encoding::percent_decode_str(path).decode_utf8_lossy();
            let mut path = dir.join(path.trim_start_matches('/'));
            if path.is_dir() {
                path.push("index.html");
            }
            if let Ok(path) = path.canonicalize()
                && path.starts_with(&dir)
                && path.is_file()
                && let Ok(file) = File::open(&path)
            {
                let mime = mime_guess::from_path(path).first_or_octet_stream();
                let header = tiny_http::Header::from_bytes("Content-Type", mime.as_ref()).unwrap();
                let _ = req.respond(tiny_http::Response::from_file(file).with_header(header));
            } else {
                let _ = req.respond(tiny_http::Response::empty(404));
            }
        }
    });
    Ok(format!("http://{addr}/"))
}

pub(crate) fn terminate_with_worker(command: &mut Command) {
    // If the managing worker dies, Xvfb must not keep the desktop alive.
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
}

fn desktop(
    dir: &Path,
    viewport: Option<ViewportPreset>,
    lifetime: SessionLifetime,
) -> Result<(Process, String)> {
    let display = format!(":{}", 1000 + std::process::id() % 50000);
    let socket = format!("/tmp/.X11-unix/X{}", &display[1..]);
    if Path::new(&socket).exists() {
        return Err("private Xvfb display is already in use".into());
    }
    let auth = dir.join("auth");
    File::create(&auth)?;
    let status = Command::new("xauth")
        .arg("-f")
        .arg(&auth)
        .args(["add", &display, ".", &unique()?])
        .status()?;
    if !status.success() {
        return Err("Xauthority creation failed".into());
    }
    let mut command = Command::new("Xvfb");
    terminate_with_worker(&mut command);
    let (width, height) = viewport.map_or((1280, 720), ViewportPreset::dimensions);
    let mut server = Process(
        command
            .args([
                &display,
                "-screen",
                "0",
                &format!("{width}x{height}x24"),
                "-nolisten",
                "tcp",
                "-auth",
            ])
            .arg(auth)
            .stdout(Stdio::null())
            .spawn()?,
    );
    for _ in 0..80 {
        lifetime.check_owner()?;
        if server.0.try_wait()?.is_some() {
            return Err("Xvfb failed".into());
        }
        if Path::new(&socket).exists() {
            return Ok((server, display));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Err("display timed out".into())
}

pub(crate) enum Session {
    Web(Browser),
    Native(crate::native::Desktop),
    Android(crate::platform::AndroidSession),
}

impl Session {
    fn running(&mut self) -> Result<bool> {
        match self {
            Self::Web(browser) => Ok(browser.process.0.try_wait()?.is_none()),
            Self::Native(desktop) => desktop.running(),
            Self::Android(device) => Ok(device.running()),
        }
    }

    pub(crate) fn browser(&mut self) -> Result<&mut Browser> {
        match self {
            Self::Web(browser) => Ok(browser),
            Self::Native(_) | Self::Android(_) => {
                Err("operation requires a browser session".into())
            }
        }
    }

    pub(crate) fn ready(&mut self) -> Result<bool> {
        match self {
            Self::Web(browser) => Ok(browser.call(
                "Runtime.evaluate",
                json!({"expression":"document.readyState"}),
            )?["result"]["value"]
                == "complete"),
            Self::Native(desktop) => desktop.ready(),
            Self::Android(device) => Ok(device.running()),
        }
    }

    pub(crate) fn screenshot(&mut self, jpeg: bool) -> Result<String> {
        match self {
            Self::Web(browser) => {
                let params = if jpeg {
                    json!({"format":"jpeg","quality":75})
                } else {
                    json!({"format":"png"})
                };
                browser.call("Page.captureScreenshot", params)?["data"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| "missing frame".into())
            }
            Self::Native(desktop) => Ok(STANDARD.encode(desktop.capture(jpeg)?)),
            Self::Android(device) => device.screenshot(jpeg),
        }
    }

    pub(crate) fn perform(&mut self, args: &[String]) -> Result<Value> {
        match args {
            [cmd, text] if cmd == "type" => match self {
                Self::Web(browser) => {
                    browser.call("Input.insertText", json!({"text":text}))?;
                }
                Self::Native(desktop) => desktop.type_text(text)?,
                Self::Android(device) => device.type_text(text)?,
            },
            [cmd, key] if cmd == "key" => match self {
                Self::Web(browser) => dispatch_browser_key(browser, key)?,
                Self::Native(desktop) => desktop.remote_input("key", &json!({"key":key}))?,
                Self::Android(device) => device.key(key)?,
            },
            [cmd, payload] if cmd == "touch" => {
                let data: Value = serde_json::from_str(payload)?;
                match self {
                    Self::Web(browser) => {
                        crate::control::web_input(browser, "touch", &data)?;
                    }
                    Self::Native(desktop) => {
                        desktop.remote_input("touch", &data)?;
                    }
                    Self::Android(_) => {
                        return Err("use a completed click or drag for Android".into());
                    }
                }
            }
            [cmd, x, y] if cmd == "click" => {
                let (x, y) = (x.parse::<u32>()?, y.parse::<u32>()?);
                match self {
                    Self::Web(browser) => {
                        for kind in ["mousePressed", "mouseReleased"] {
                            browser.call(
                                "Input.dispatchMouseEvent",
                                json!({"type":kind,"x":x,"y":y,"button":"left","clickCount":1}),
                            )?;
                        }
                    }
                    Self::Native(desktop) => desktop.click(x, y)?,
                    Self::Android(device) => device.click(x, y)?,
                }
            }
            [cmd, x, y, to_x, to_y] if cmd == "drag" => {
                let (x, y, to_x, to_y) = (
                    x.parse::<u32>()?,
                    y.parse::<u32>()?,
                    to_x.parse::<u32>()?,
                    to_y.parse::<u32>()?,
                );
                match self {
                    Self::Web(browser) => {
                        browser.call(
                            "Input.dispatchMouseEvent",
                            json!({
                                "type": "mousePressed",
                                "x": x,
                                "y": y,
                                "button": "left",
                                "clickCount": 1
                            }),
                        )?;
                        let movement = browser.call(
                            "Input.dispatchMouseEvent",
                            json!({
                                "type": "mouseMoved",
                                "x": to_x,
                                "y": to_y,
                                "buttons": 1
                            }),
                        );
                        browser.call(
                            "Input.dispatchMouseEvent",
                            json!({
                                "type": "mouseReleased",
                                "x": to_x,
                                "y": to_y,
                                "button": "left",
                                "clickCount": 1
                            }),
                        )?;
                        movement?;
                    }
                    Self::Native(desktop) => desktop.drag(x, y, to_x, to_y)?,
                    Self::Android(device) => device.drag(x, y, to_x, to_y, 300)?,
                }
            }
            _ => return Err("invalid session command".into()),
        }
        Ok(Value::Null)
    }
}

pub(crate) fn dispatch_browser_key(browser: &mut Browser, key: &str) -> Result<()> {
    let code = match key {
        "Enter" => 13,
        "Backspace" => 8,
        "Tab" => 9,
        "Escape" => 27,
        "ArrowLeft" => 37,
        "ArrowRight" => 39,
        "ArrowUp" => 38,
        "ArrowDown" => 40,
        "Delete" => 46,
        " " => 32,
        _ => return Err("unsupported key".into()),
    };
    for kind in ["keyDown", "keyUp"] {
        browser.call(
            "Input.dispatchKeyEvent",
            json!({"type":kind,"key":key,"windowsVirtualKeyCode":code,"nativeVirtualKeyCode":code}),
        )?;
    }
    Ok(())
}

struct WorkerOptions {
    run: Option<crate::projects::ProjectRun>,
    viewport: Option<ViewportPreset>,
    lifetime: SessionLifetime,
    profile_template: Option<String>,
    firefox_profile_path: Option<String>,
}

pub fn worker(args: &[String]) -> Result<()> {
    let [project, target, profile, mode] = args.get(..4).ok_or("bad worker arguments")? else {
        return Err("bad worker arguments".into());
    };
    let run = args
        .get(4)
        .filter(|value| !value.is_empty())
        .map(|value| crate::projects::parse_worker_run(value))
        .transpose()?;
    let viewport = args
        .get(5)
        .filter(|value| !value.is_empty())
        .map(|value| ViewportPreset::parse(value))
        .transpose()?;
    let managed_lease_seconds = args
        .get(6)
        .filter(|value| !value.is_empty())
        .map(|value| validate_managed_lease_seconds(value.parse().ok()))
        .transpose()?;
    let profile_template = args
        .get(7)
        .map(String::as_str)
        .filter(|value| !value.is_empty());
    let owner_pid = args
        .get(8)
        .filter(|value| !value.is_empty())
        .map(|value| value.parse::<u32>())
        .transpose()?;
    let firefox_profile_path = args.get(9).filter(|value| !value.is_empty());
    if !matches!(
        mode.as_str(),
        "headless"
            | "desktop"
            | "realtime"
            | "native"
            | "native-realtime"
            | "android"
            | "android-realtime"
    ) {
        return Err("invalid worker mode".into());
    }
    if (matches!(mode.as_str(), "android" | "android-realtime")
        && (!target.is_empty()
            || !profile.is_empty()
            || run.is_some()
            || viewport.is_some()
            || profile_template.is_some()))
        || args.len() > 10
        || (profile_template.is_some() && !profile.is_empty())
        || (owner_pid.is_some() && managed_lease_seconds.is_some())
    {
        return Err("bad worker arguments".into());
    }
    validate_name("project", project)?;
    let lifetime = owner_pid.map_or_else(|| managed_lease_seconds.into(), SessionLifetime::Mcp);
    lifetime.check_owner()?;
    let id = format!("local-{}", &unique()?[..16]);
    let dir = root()?.join(&id);
    DirBuilder::new().mode(0o700).create(&dir)?;
    let lease = File::create(dir.join("lease"))?;
    lease.try_lock()?;
    let options = WorkerOptions {
        run,
        viewport,
        lifetime,
        profile_template: profile_template.map(str::to_owned),
        firefox_profile_path: firefox_profile_path.map(|value| value.to_owned()),
    };
    let result = crate::storage::admit(project)
        .and_then(|_| serve_worker(&dir, &id, project, target, profile, mode, options));
    if let Err(e) = &result {
        let _ = writeln!(std::io::stdout(), "error: {e}");
    }
    let cleanup = remove_session(&dir);
    if let Some(mut stream) = result? {
        let response = match &cleanup {
            Ok(()) => Value::Null,
            Err(error) => json!({"error":error.to_string()}),
        };
        serde_json::to_writer(&mut stream, &response)?;
    }
    cleanup
}

fn remove_session(dir: &Path) -> Result<()> {
    // Browser helpers can finish writing after the main process exits.
    for _ in 0..20 {
        match fs::remove_dir_all(dir) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => {
                std::thread::sleep(Duration::from_millis(100))
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(format!("could not remove {}", dir.display()).into())
}

fn snapshot_firefox_profile(source: &Path, session_dir: &Path) -> Result<PathBuf> {
    let destination = session_dir.join("firefox-profile-snapshot");
    crate::projects::copy_directory(source, &destination)?;
    for entry in walk_files(&destination)? {
        let Some(name) = entry.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !(name.ends_with(".sqlite") || name.ends_with(".sqlite3") || name.ends_with(".db")) {
            continue;
        }
        let mut header = [0_u8; 16];
        let Ok(mut input) = File::open(&entry) else {
            continue;
        };
        if input.read_exact(&mut header).is_err() || &header != b"SQLite format 3\0" {
            continue;
        }
        let backup = entry.with_extension("appbox-backup");
        let escaped = backup.to_string_lossy().replace('\'', "''");
        let status = Command::new("sqlite3")
            .arg(&entry)
            .arg(format!(".backup '{}'", escaped))
            .status();
        if status.as_ref().is_ok_and(|status| status.success()) {
            fs::rename(backup, entry)?;
        } else {
            let _ = fs::remove_file(backup);
        }
    }
    Ok(destination)
}

fn walk_files(directory: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            files.extend(walk_files(&path)?);
        } else if entry.file_type()?.is_file() {
            files.push(path);
        }
    }
    Ok(files)
}

fn serve_worker(
    dir: &Path,
    id: &str,
    project: &str,
    target: &str,
    profile: &str,
    mode: &str,
    options: WorkerOptions,
) -> Result<Option<UnixStream>> {
    let WorkerOptions {
        run,
        viewport,
        lifetime,
        profile_template,
        firefox_profile_path,
    } = options;
    lifetime.check_owner()?;
    let profile_template = profile_template.as_deref();
    let shared_firefox = firefox_profile_path.is_some();
    let is_native = matches!(mode, "native" | "native-realtime");
    let is_android = matches!(mode, "android" | "android-realtime");
    let realtime = matches!(mode, "realtime" | "native-realtime" | "android-realtime");
    let screen = if matches!(mode, "desktop" | "realtime" | "native" | "native-realtime") {
        Some(desktop(dir, viewport, lifetime)?)
    } else {
        None
    };
    let display = screen.as_ref().map(|s| s.1.as_str());
    let mut warnings = Vec::new();
    let mut shared_snapshot = false;
    let (mut session, mut app_process, lock) = if is_android {
        let device = crate::platform::AndroidSession::start(project, || lifetime.check_owner())?;
        (Session::Android(device), None, None)
    } else if is_native {
        let run = run.as_ref().ok_or("no native app configured")?;
        let display = display.ok_or("native display unavailable")?;
        let size = viewport.map_or((1280, 720), ViewportPreset::dimensions);
        let mut desktop = crate::native::Desktop::start(dir, display, size)?;
        desktop.wait_for_window_manager()?;
        lifetime.check_owner()?;
        let mut process = ProjectProcess::spawn(run, dir, Some(display), true)?;
        let deadline = Instant::now() + Duration::from_secs(30);
        while !desktop.ready()? {
            lifetime.check_owner()?;
            if let Some(status) = process.try_wait()? {
                process.join_log_readers();
                return Err(format!(
                    "native app exited before opening a window ({status})\n{}",
                    process.log_tail()
                )
                .into());
            }
            if !desktop.running()? {
                return Err("native window manager exited".into());
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "native app did not open a window within 30 seconds\n{}",
                    process.log_tail()
                )
                .into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        (Session::Native(desktop), Some(process), None)
    } else {
        if shared_firefox && !Browser::is_firefox()? {
            return Err("firefox_profile requires APPBOX_BROWSER=firefox or APPBOX_FIREFOX".into());
        }
        let mut shared_lock = None;
        let profile_dir = if let Some(path) = firefox_profile_path {
            let path = fs::canonicalize(path)?;
            if !path.is_dir() {
                return Err("firefox_profile must be a directory".into());
            }
            let lock_dir = root()?.join("shared-firefox-locks");
            fs::create_dir_all(&lock_dir)?;
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            path.to_string_lossy().hash(&mut hasher);
            let lock_path = lock_dir.join(format!("{:x}.lock", hasher.finish()));
            let lock = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&lock_path)?;
            let profile_locked = ["parent.lock", "lock", ".parentlock"]
                .iter()
                .any(|name| path.join(name).exists());
            if profile_locked || lock.try_lock().is_err() {
                shared_snapshot = true;
                snapshot_firefox_profile(&path, dir)?
            } else {
                shared_lock = Some(lock);
                path
            }
        } else if profile.is_empty() {
            dir.join("temporary")
        } else {
            validate_name("profile", profile)?;
            root()?.join("profiles").join(project).join(profile)
        };
        fs::create_dir_all(&profile_dir)?;
        let lock = if !shared_firefox {
            let lock = File::create(profile_dir.join("lock"))?;
            lock.try_lock()
                .map_err(|_| "project profile already in use")?;
            Some(lock)
        } else {
            shared_lock
        };
        let browser_profile = if shared_firefox {
            crate::projects::BrowserProfile::default()
        } else if let Some(name) = profile_template {
            crate::projects::prepare_template(&profile_dir, name)?
        } else {
            crate::projects::BrowserProfile::default()
        };
        let url = if target.starts_with("http://") || target.starts_with("https://") {
            let url = url::Url::parse(target)?;
            if !url.username().is_empty() || url.password().is_some() {
                return Err("credentials in URL unsupported".into());
            }
            url.to_string()
        } else {
            let serving_root = if shared_firefox { dir } else { &profile_dir };
            serve(canonical_static_dir(Path::new(target))?, serving_root)?
        };
        lifetime.check_owner()?;
        let app_process = if let Some(run) = &run {
            let mut process = ProjectProcess::start(run, &url, dir, display)?;
            process.wait_until_ready(&url, lifetime)?;
            Some(process)
        } else {
            None
        };
        let browser_profile = if shared_firefox {
            browser_profile
        } else if profile_template.is_none() {
            crate::projects::prepare(&profile_dir)?
        } else {
            browser_profile
        };
        lifetime.check_owner()?;
        let download_dir = crate::exchange::ensure_project_dir(project)?;
        let browser_path = if shared_firefox {
            profile_dir.clone()
        } else {
            Browser::profile_path(&profile_dir.join("browser"))?
        };
        let browser = Browser::launch(
            &browser_path,
            &url,
            display,
            dir,
            viewport,
            crate::browser::LaunchOptions {
                language: &browser_profile.language,
                timezone: browser_profile.timezone.as_deref(),
                extensions: &browser_profile.extensions,
                download_dir: &download_dir,
            },
        )?;
        if let Some(warning) = Browser::extension_warning(&browser_profile.extensions) {
            warnings.push(warning);
        }
        (Session::Web(browser), app_process, Some(lock))
    };
    lifetime.check_owner()?;
    let runtime = (is_native || is_android).then_some(if is_native { "native" } else { "android" });
    let mode = if runtime.is_some() {
        if realtime { "realtime" } else { "desktop" }
    } else {
        mode
    };
    let mut info = json!({"project":project,"target":target,"profile":if shared_firefox {"shared-firefox"} else if profile.is_empty(){"temporary"}else{profile},"mode":mode,"display":display,"application":app_process.is_some() || is_android});
    if shared_firefox {
        info["profile_mode"] = json!(if shared_snapshot {
            "snapshot"
        } else {
            "shared"
        });
    }
    if let Some(runtime) = runtime {
        info["runtime"] = json!(runtime);
    }
    if is_android {
        info["control_available"] = json!(matches!(lifetime, SessionLifetime::Independent));
    }
    if let Some(viewport) = viewport {
        info["viewport"] = json!(viewport.name);
    }
    if let SessionLifetime::Managed(seconds) = lifetime {
        info["managed_lease_seconds"] = json!(seconds);
    }
    if !warnings.is_empty() {
        info["warnings"] = json!(warnings);
    }
    let mut control = crate::control::Control::default();
    let evidence_dir = crate::evidence::directory(id)?;
    fs::create_dir_all(&evidence_dir)?;
    File::create(evidence_dir.join(".lock"))?;
    crate::evidence::reserve_report_space(id)?;
    crate::evidence::log(id, "start")?;
    let mut report =
        json!({"id":id,"project":project,"mode":mode,"started":crate::evidence::now(),"checks":[]});
    if let Some(runtime) = runtime {
        report["runtime"] = json!(runtime);
    }
    crate::evidence::save_report(id, &report)?;
    let listener = UnixListener::bind(dir.join("ipc"))?;
    listener.set_nonblocking(true)?;
    let mut active = Instant::now();
    let started = active;
    let managed_lease_duration = match lifetime {
        SessionLifetime::Managed(seconds) => Some(Duration::from_secs(seconds)),
        _ => None,
    };
    let mut managed_deadline = managed_lease_duration.map(|duration| started + duration);
    let mut stop_reason = None;
    if lifetime.owner_exited() {
        stop_reason = Some("mcp_owner_exited");
    } else {
        let mut stdout = std::io::stdout().lock();
        if let Err(error) = writeln!(stdout, "{id}").and_then(|_| stdout.flush()) {
            // MCP may close the readiness pipe as it exits, before the worker is reparented.
            if matches!(lifetime, SessionLifetime::Mcp(_))
                && error.kind() == std::io::ErrorKind::BrokenPipe
            {
                stop_reason = Some("mcp_owner_exited");
            } else {
                return Err(error.into());
            }
        }
    }
    let mut heartbeat = started;
    let mut stopper = None;
    let mut application_error = None;
    while stop_reason.is_none() {
        if lifetime.owner_exited() {
            stop_reason = Some("mcp_owner_exited");
            break;
        }
        if (managed_deadline.is_none()
            && control.recorder.is_none()
            && active.elapsed() >= Duration::from_secs(900))
            || started.elapsed() >= Duration::from_secs(7200)
            || !session.running()?
        {
            break;
        }
        if managed_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            stop_reason = Some("managed_lease_expired");
            break;
        }
        if let Some(process) = &mut app_process
            && let Some(status) = process.try_wait()?
        {
            application_error = Some(status.to_string());
            crate::evidence::log(id, "project process exited")?;
            break;
        }
        if heartbeat.elapsed() >= Duration::from_secs(15) {
            File::open(dir.join("lease"))?.set_modified(std::time::SystemTime::now())?;
            heartbeat = Instant::now();
        }
        control.tick(id, &mut session);
        let (stream, _) = match listener.accept() {
            Ok(pair) => pair,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(25));
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        let Ok(args) = serde_json::from_reader::<_, Vec<String>>((&stream).take(1048576)) else {
            continue;
        };
        if lifetime.owner_exited() {
            stop_reason = Some("mcp_owner_exited");
            break;
        }
        let now = Instant::now();
        if managed_deadline.is_some_and(|deadline| now >= deadline) {
            stop_reason = Some("managed_lease_expired");
            if args == ["renew-managed-lease"] {
                let _ = serde_json::to_writer(&stream, &false);
            }
            break;
        }
        if args == ["renew-managed-lease"] {
            managed_deadline = managed_lease_duration.map(|duration| now + duration);
            let _ = serde_json::to_writer(&stream, &managed_deadline.is_some());
            continue;
        }
        if args == ["stop"] {
            stopper = Some(stream);
            break;
        }
        let op = if args.first().is_some_and(|v| v == "remote") {
            args.get(2)
        } else {
            args.first()
        };
        let result = if args == ["logs"] {
            Ok(json!(
                app_process
                    .as_ref()
                    .map_or_else(String::new, ProjectProcess::log_tail)
            ))
        } else {
            control.dispatch(id, &mut session, &args, &info)
        };
        if result.is_ok()
            && !matches!(
                op.map(String::as_str),
                Some("health" | "info" | "events" | "frame")
            )
        {
            active = Instant::now();
        }
        let response = result.unwrap_or_else(|e| json!({"error":e.to_string()}));
        let _ = serde_json::to_writer(&stream, &response);
    }
    control.finish_recording(id);
    if let Session::Android(device) = &mut session
        && let Err(error) = device.stop()
    {
        application_error = Some(format!("Android shutdown failed: {error}"));
    }
    let report_reserve_error = crate::evidence::release_report_space(id)
        .err()
        .map(|error| error.to_string());
    crate::evidence::log(id, "stop")?;
    let mut report = crate::evidence::report(id)?;
    report["ended"] = json!(crate::evidence::now());
    if let Some(reason) = stop_reason {
        report["stop_reason"] = json!(reason);
    }
    report["recording_error"] = json!(control.recording_error());
    report["application_error"] = json!(application_error);
    report["metadata_reserve_error"] = json!(report_reserve_error);
    crate::evidence::save_report(id, &report)?;
    if let Session::Web(browser) = &mut session {
        browser.close();
    }
    if let Some(process) = &mut app_process {
        process.stop();
    }
    drop(session);
    drop(screen);
    drop(lock);
    Ok(stopper)
}
