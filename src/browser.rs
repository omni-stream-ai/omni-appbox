use crate::local::Result;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub struct Process(pub Child);

pub(crate) struct LaunchOptions<'a> {
    pub timezone: Option<&'a str>,
    pub extensions: &'a [std::path::PathBuf],
    pub download_dir: &'a Path,
}

#[derive(Clone, Copy)]
pub(crate) struct ViewportPreset {
    pub(crate) name: &'static str,
    dimensions: (u16, u16),
}

impl ViewportPreset {
    pub(crate) fn parse(name: &str) -> Result<Self> {
        [
            ("mobile", (390, 844)),
            ("tablet", (834, 1112)),
            ("laptop", (1366, 768)),
            ("pc", (1440, 900)),
        ]
        .into_iter()
        .find(|(preset, _)| name == *preset)
        .map(|(name, dimensions)| Self { name, dimensions })
        .ok_or_else(|| "viewport must be mobile, tablet, laptop, or pc".into())
    }

    pub(crate) fn from_value(value: &Value) -> Result<Option<Self>> {
        if value.is_null() {
            return Ok(None);
        }
        Self::parse(value.as_str().ok_or("viewport must be a string")?).map(Some)
    }

    pub(crate) fn dimensions(self) -> (u16, u16) {
        self.dimensions
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(Some(_))) {
            return;
        }
        // Give Xvfb time to release its socket and lock.
        unsafe {
            libc::kill(self.0.id() as i32, libc::SIGTERM);
        }
        for _ in 0..40 {
            if matches!(self.0.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub struct Browser {
    pub process: Process,
    pipe: BufReader<UnixStream>,
    sequence: u64,
    page: Option<String>,
    touch_active: bool,
}

impl Browser {
    /// Branded Google Chrome 137+ ignores `--load-extension` for unpacked
    /// extensions. Chromium and Chrome for Testing still honor it.
    pub(crate) fn extension_warning(extensions: &[std::path::PathBuf]) -> Option<String> {
        if extensions.is_empty() {
            return None;
        }
        let executable = Self::executable().ok()?;
        let branded = executable
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("google-chrome"));
        if !branded {
            return None;
        }
        let major = chrome_major_version(&executable);
        if major.is_some_and(|major| major < 137) {
            return None;
        }
        Some(format!(
            "{} 自 Chrome 137 起会忽略通过 --load-extension 加载的解包扩展，{} 个 Profile 扩展可能不会生效。可将 APPBOX_CHROME 指向 Chromium 或 Chrome for Testing 以加载扩展。",
            executable.display(),
            extensions.len()
        ))
    }

    pub(crate) fn executable() -> Result<std::path::PathBuf> {
        if let Some(path) = std::env::var_os("APPBOX_CHROME") {
            let path = std::path::PathBuf::from(path);
            if !path.is_file() {
                return Err(
                    format!("APPBOX_CHROME does not point to a file: {}", path.display()).into(),
                );
            }
            return Ok(path);
        }
        let path = std::env::var_os("PATH").ok_or("missing PATH")?;
        [
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
        ]
        .iter()
        .find_map(|name| {
            std::env::split_paths(&path)
                .map(|d| d.join(name))
                .find(|p| p.is_file())
        })
        .ok_or_else(|| "Install Chrome or Chromium, or run appbox docker start explicitly".into())
    }

    pub fn launch(
        profile: &Path,
        url: &str,
        display: Option<&str>,
        dir: &Path,
        viewport: Option<ViewportPreset>,
        options: LaunchOptions<'_>,
    ) -> Result<Self> {
        let (client, child) = UnixStream::pair()?;
        client.set_read_timeout(Some(Duration::from_secs(12)))?;
        let mut cmd = Command::new(Self::executable()?);
        let (width, height) = viewport.map_or((1280, 720), ViewportPreset::dimensions);
        cmd.env("XDG_CACHE_HOME", dir.join("cache"))
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("XAUTHORITY")
            .env_remove("SESSION_MANAGER")
            .arg(format!("--user-data-dir={}", profile.display()))
            // Chromium can use the custom profile for its HTTP cache despite XDG_CACHE_HOME.
            .arg(format!(
                "--disk-cache-dir={}",
                dir.join("http-cache").display()
            ))
            .arg(format!("--window-size={width},{height}"))
            .args([
                "--remote-debugging-pipe",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-background-networking",
                "--disable-sync",
                "--disk-cache-size=16777216",
                "--disable-dev-shm-usage",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(dir.join("browser.log"))?);
        if std::env::var_os("APPBOX_DOCTOR").is_some() {
            cmd.env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/dev/null")
                .env("DBUS_SYSTEM_BUS_ADDRESS", "unix:path=/dev/null")
                .arg("--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1")
                .arg("--proxy-server=http://127.0.0.1:9")
                .arg("--disable-quic")
                .arg("--disable-crash-reporter");
        }
        if options.extensions.is_empty() {
            cmd.arg("--disable-extensions");
        } else {
            let paths = options
                .extensions
                .iter()
                .map(|path| {
                    path.to_str()
                        .map(str::to_owned)
                        .ok_or_else(|| "extension path must be UTF-8".to_owned())
                })
                .collect::<std::result::Result<Vec<_>, _>>()?
                .join(",");
            cmd.arg(format!("--disable-extensions-except={paths}"))
                .arg(format!("--load-extension={paths}"))
                .arg("--disable-features=DisableLoadExtensionCommandLineSwitch");
        }
        if let Some(timezone) = options.timezone {
            cmd.env("TZ", timezone);
        }
        if viewport.is_some() {
            cmd.arg("--force-device-scale-factor=1");
        }
        if let Some(display) = display {
            cmd.env("DISPLAY", display)
                .env("XAUTHORITY", dir.join("auth"))
                .args(["--ozone-platform=x11", "--kiosk"]);
        } else {
            cmd.arg("--headless");
        }
        cmd.arg("about:blank");
        let fd = child.as_raw_fd();
        let parent = std::process::id();
        // Chromium reads fd 3 and writes fd 4. The socket pair stays private to this worker.
        unsafe {
            cmd.pre_exec(move || {
                if libc::dup2(fd, 3) < 0
                    || libc::dup2(3, 4) < 0
                    || libc::fcntl(3, libc::F_SETFD, 0) < 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() as u32 != parent {
                    return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
        let process = Process(cmd.spawn()?);
        drop(child);
        let mut browser = Self {
            process,
            pipe: BufReader::new(client),
            sequence: 0,
            page: None,
            touch_active: false,
        };
        let targets = browser
            .call("Target.getTargets", json!({}))
            .map_err(|error| {
                if std::env::var_os("APPBOX_DOCTOR").is_none() {
                    return error;
                }
                use std::io::Read;
                let mut log = String::new();
                let _ = std::fs::File::open(dir.join("browser.log"))
                    .and_then(|file| file.take(2048).read_to_string(&mut log));
                format!("{error}. {}", log.trim()).into()
            })?;
        let page = targets["targetInfos"]
            .as_array()
            .and_then(|items| items.iter().find(|item| item["type"] == "page"))
            .ok_or("no browser page")?;
        let attached = browser.call(
            "Target.attachToTarget",
            json!({"targetId":page["targetId"],"flatten":true}),
        )?;
        browser.page = Some(
            attached["sessionId"]
                .as_str()
                .ok_or("attach failed")?
                .to_owned(),
        );
        let download_path = options
            .download_dir
            .to_str()
            .ok_or("download directory must be UTF-8")?
            .to_owned();
        if browser
            .browser_call(
                "Browser.setDownloadBehavior",
                json!({"behavior":"allow","downloadPath":download_path,"eventsEnabled":true}),
            )
            .is_err()
        {
            let _ = browser.call(
                "Page.setDownloadBehavior",
                json!({"behavior":"allow","downloadPath":download_path}),
            );
        }
        browser.call("Page.enable", json!({}))?;
        if viewport.is_some() {
            browser.call(
                "Emulation.setDeviceMetricsOverride",
                json!({"width":width,"height":height,"deviceScaleFactor":1,"mobile":false}),
            )?;
        }
        browser.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"source": r#"(() => {
                const entries = [];
                Object.defineProperty(window, "__appboxConsole", {value: entries, configurable: false});
                for (const level of ["error", "warn"]) {
                    const original = console[level];
                    console[level] = (...args) => {
                        entries.push({level, time: Date.now(), message: args.map(value => {
                            try { return typeof value === "string" ? value : JSON.stringify(value); }
                            catch (_) { return String(value); }
                        }).join(" ").slice(0, 2000)});
                        if (entries.length > 200) entries.shift();
                        return original.apply(console, args);
                    };
                }
            })();"#}),
        )?;
        let nav = browser.call("Page.navigate", json!({"url":url}))?;
        if let Some(error) = nav["errorText"].as_str() {
            return Err(error.to_owned().into());
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            let state=browser.call("Runtime.evaluate",json!({"expression":"location.href !== 'about:blank' && document.readyState === 'complete'"}))?;
            if state["result"]["value"] == true {
                return Ok(browser);
            }
            std::thread::sleep(Duration::from_millis(80));
        }
        Err("navigation timed out".into())
    }

    fn browser_call(&mut self, method: &str, params: Value) -> Result<Value> {
        let page = self.page.take();
        let result = self.call(method, params);
        self.page = page;
        result
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.sequence += 1;
        let mut request = json!({"method":method,"params":params,"id":self.sequence});
        if let Some(page) = &self.page {
            request["sessionId"] = json!(page);
        }
        let mut bytes = serde_json::to_vec(&request)?;
        bytes.push(0);
        self.pipe.get_mut().write_all(&bytes)?;
        loop {
            bytes.clear();
            if self.pipe.read_until(0, &mut bytes)? == 0 {
                return Err("Chrome disconnected".into());
            }
            bytes.pop();
            let mut msg: Value = serde_json::from_slice(&bytes)?;
            if msg["id"] == self.sequence {
                if !msg["error"].is_null() {
                    return Err(msg["error"].to_string().into());
                }
                return Ok(msg["result"].take());
            }
        }
    }
    pub(crate) fn touch(&mut self, phase: &str, points: Value) -> Result<Value> {
        match phase {
            "touchStart" => {
                self.cancel_touch()?;
                self.touch_active = true;
            }
            "touchMove" | "touchEnd" | "touchCancel" if !self.touch_active => {
                return Ok(Value::Null);
            }
            "touchMove" | "touchEnd" | "touchCancel" => {}
            _ => return Err("unsupported touch phase".into()),
        }
        let result = self.call(
            "Input.dispatchTouchEvent",
            json!({"type":phase,"touchPoints":points}),
        )?;
        if matches!(phase, "touchEnd" | "touchCancel") {
            self.touch_active = false;
        }
        Ok(result)
    }

    pub(crate) fn cancel_touch(&mut self) -> Result<()> {
        self.touch("touchCancel", json!([]))?;
        Ok(())
    }

    pub fn close(&mut self) {
        self.page = None;
        let _ = self.call("Browser.close", json!({}));
        for _ in 0..50 {
            if let Ok(Some(_)) = self.process.0.try_wait() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn chrome_major_version(executable: &Path) -> Option<u32> {
    let output = Command::new(executable).arg("--version").output().ok()?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    text.split_whitespace()
        .find_map(|word| word.split('.').next()?.parse::<u32>().ok())
}
