use crate::local::Result;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub struct Process(pub Child);

pub(crate) struct LaunchOptions<'a> {
    pub language: &'a str,
    pub timezone: Option<&'a str>,
    pub extensions: &'a [PathBuf],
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

enum Transport {
    Chromium {
        pipe: BufReader<UnixStream>,
        page: Option<String>,
        sequence: u64,
    },
    Firefox(BidiTransport),
}

struct BidiTransport {
    stream: TcpStream,
    sequence: u64,
    context: String,
    viewport: (u16, u16),
}

pub struct Browser {
    pub process: Process,
    transport: Transport,
    touch_active: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BrowserKind {
    Chromium,
    Firefox,
}

impl Browser {
    pub(crate) fn extension_warning(extensions: &[PathBuf]) -> Option<String> {
        if extensions.is_empty() {
            return None;
        }
        let (kind, executable) = Self::selected().ok()?;
        if kind == BrowserKind::Firefox {
            return Some(format!(
                "Firefox 会话暂不加载 Profile 解包扩展，{} 个扩展将被跳过。",
                extensions.len()
            ));
        }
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

    pub(crate) fn executable() -> Result<PathBuf> {
        Ok(Self::selected()?.1)
    }

    pub(crate) fn is_firefox() -> Result<bool> {
        Ok(matches!(Self::selected()?.0, BrowserKind::Firefox))
    }

    pub(crate) fn profile_path(profile_root: &Path) -> Result<PathBuf> {
        let (kind, _) = Self::selected()?;
        Ok(match kind {
            BrowserKind::Chromium => profile_root.to_owned(),
            BrowserKind::Firefox => profile_root.join("firefox"),
        })
    }

    fn selected() -> Result<(BrowserKind, PathBuf)> {
        if let Ok(value) = std::env::var("APPBOX_BROWSER") {
            return match value.as_str() {
                "firefox" => Ok((BrowserKind::Firefox, firefox_executable()?)),
                "chrome" | "chromium" => Ok((BrowserKind::Chromium, chromium_executable()?)),
                _ => Err(format!("APPBOX_BROWSER must be chrome or firefox, got {value}").into()),
            };
        }
        if std::env::var_os("APPBOX_FIREFOX").is_some() {
            return Ok((BrowserKind::Firefox, firefox_executable()?));
        }
        Ok((BrowserKind::Chromium, chromium_executable()?))
    }

    pub fn launch(
        profile: &Path,
        url: &str,
        display: Option<&str>,
        dir: &Path,
        viewport: Option<ViewportPreset>,
        options: LaunchOptions<'_>,
    ) -> Result<Self> {
        let (kind, executable) = Self::selected()?;
        match kind {
            BrowserKind::Chromium => {
                Self::launch_chromium(&executable, profile, url, display, dir, viewport, options)
            }
            BrowserKind::Firefox => {
                Self::launch_firefox(&executable, profile, url, display, dir, viewport, options)
            }
        }
    }

    fn launch_chromium(
        executable: &Path,
        profile: &Path,
        url: &str,
        display: Option<&str>,
        dir: &Path,
        viewport: Option<ViewportPreset>,
        options: LaunchOptions<'_>,
    ) -> Result<Self> {
        let (client, child) = UnixStream::pair()?;
        client.set_read_timeout(Some(Duration::from_secs(12)))?;
        let (width, height) = viewport.map_or((1280, 720), ViewportPreset::dimensions);
        let mut cmd = Command::new(executable);
        cmd.env("XDG_CACHE_HOME", dir.join("cache"))
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("XAUTHORITY")
            .env_remove("SESSION_MANAGER")
            .arg(format!("--user-data-dir={}", profile.display()))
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
            transport: Transport::Chromium {
                pipe: BufReader::new(client),
                page: None,
                sequence: 0,
            },
            touch_active: false,
        };
        let targets = browser
            .call("Target.getTargets", json!({}))
            .map_err(|error| {
                if std::env::var_os("APPBOX_DOCTOR").is_none() {
                    return error;
                }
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
        if let Transport::Chromium { page: current, .. } = &mut browser.transport {
            *current = Some(
                attached["sessionId"]
                    .as_str()
                    .ok_or("attach failed")?
                    .to_owned(),
            );
        }
        browser.finish_launch(url, options.download_dir, width, height)
    }

    fn launch_firefox(
        executable: &Path,
        profile: &Path,
        url: &str,
        display: Option<&str>,
        dir: &Path,
        viewport: Option<ViewportPreset>,
        options: LaunchOptions<'_>,
    ) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        drop(listener);
        std::fs::create_dir_all(profile)?;
        write_firefox_prefs(profile, options.language, options.download_dir)?;
        let (width, height) = viewport.map_or((1280, 720), ViewportPreset::dimensions);
        let mut cmd = Command::new(executable);
        cmd.env("XDG_CACHE_HOME", dir.join("cache"))
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("XAUTHORITY")
            .env_remove("SESSION_MANAGER")
            .args(["--no-remote", "--new-instance"])
            .arg(format!("--profile={}", profile.display()))
            .arg(format!("--remote-debugging-port={port}"))
            .arg("--remote-allow-hosts=127.0.0.1,localhost")
            .arg(format!("--width={width}"))
            .arg(format!("--height={height}"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(dir.join("browser.log"))?);
        if display.is_none() {
            cmd.arg("--headless");
        } else if let Some(display) = display {
            cmd.env("DISPLAY", display)
                .env("XAUTHORITY", dir.join("auth"))
                .arg("--kiosk");
        }
        if let Some(timezone) = options.timezone {
            cmd.env("TZ", timezone);
        }
        cmd.arg("about:blank");
        let parent = std::process::id();
        unsafe {
            cmd.pre_exec(move || {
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
        let stream = connect_bidi(port)?;
        let mut transport = BidiTransport {
            stream,
            sequence: 0,
            context: String::new(),
            viewport: (width, height),
        };
        transport
            .command("session.new", json!({"capabilities":{}}))
            .map_err(|error| format!("Firefox session.new failed: {error}"))?;
        let tree = transport
            .command("browsingContext.getTree", json!({}))
            .map_err(|error| format!("Firefox browsingContext.getTree failed: {error}"))?;
        transport.context = tree["contexts"]
            .as_array()
            .and_then(|items| items.first())
            .and_then(|item| item["context"].as_str())
            .ok_or("Firefox did not create a browsing context")?
            .to_owned();
        let browser = Self {
            process,
            transport: Transport::Firefox(transport),
            touch_active: false,
        };
        browser.finish_launch(url, options.download_dir, width, height)
    }

    fn finish_launch(
        mut self,
        url: &str,
        download_dir: &Path,
        width: u16,
        height: u16,
    ) -> Result<Self> {
        self.call(
            "Browser.setDownloadBehavior",
            json!({"behavior":"allow","downloadPath":download_dir}),
        )?;
        self.call("Page.enable", json!({}))?;
        self.call(
            "Emulation.setDeviceMetricsOverride",
            json!({"width":width,"height":height,"deviceScaleFactor":1,"mobile":false}),
        )?;
        let source = r#"(() => {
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
        })();"#;
        self.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"source":source}),
        )?;
        let nav = self.call("Page.navigate", json!({"url":url}))?;
        if let Some(error) = nav["errorText"].as_str() {
            return Err(error.to_owned().into());
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            let state = self.call("Runtime.evaluate", json!({"expression":"location.href !== 'about:blank' && document.readyState === 'complete'"}))?;
            if state["result"]["value"] == true {
                if matches!(self.transport, Transport::Firefox(_)) {
                    let _ = self.call("Runtime.evaluate", json!({"expression":source}));
                }
                return Ok(self);
            }
            std::thread::sleep(Duration::from_millis(80));
        }
        Err("navigation timed out".into())
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        if matches!(self.transport, Transport::Firefox(_)) {
            return self.call_bidi(method, params);
        }
        let Transport::Chromium {
            pipe,
            page,
            sequence,
        } = &mut self.transport
        else {
            unreachable!()
        };
        *sequence += 1;
        let current = *sequence;
        let mut request = json!({"method":method,"params":params,"id":current});
        if let Some(page) = page {
            request["sessionId"] = json!(page);
        }
        let mut bytes = serde_json::to_vec(&request)?;
        bytes.push(0);
        pipe.get_mut().write_all(&bytes)?;
        loop {
            bytes.clear();
            if pipe.read_until(0, &mut bytes)? == 0 {
                return Err("Chrome disconnected".into());
            }
            bytes.pop();
            let mut msg: Value = serde_json::from_slice(&bytes)?;
            if msg["id"] == current {
                if !msg["error"].is_null() {
                    return Err(msg["error"].to_string().into());
                }
                return Ok(msg["result"].take());
            }
        }
    }

    fn call_bidi(&mut self, method: &str, params: Value) -> Result<Value> {
        let Transport::Firefox(transport) = &mut self.transport else {
            unreachable!()
        };
        match method {
            "Runtime.evaluate" => {
                let expression = params["expression"].as_str().ok_or("missing expression")?;
                let result = transport.command("script.evaluate", json!({"expression":expression,"target":{"context":transport.context},"awaitPromise":false}))?;
                Ok(json!({"result":{"value":remote_value(&result["result"])}}))
            }
            "Page.navigate" => { transport.command("browsingContext.navigate", json!({"context":transport.context,"url":params["url"],"wait":"complete"}))?; Ok(json!({})) }
            "Page.captureScreenshot" => transport.command("browsingContext.captureScreenshot", json!({"context":transport.context,"origin":"viewport","format":{"type":if params["format"] == "jpeg" { "jpeg" } else { "png" }}})),
            "Page.getLayoutMetrics" => Ok(json!({"cssVisualViewport":{"clientWidth":transport.viewport.0,"clientHeight":transport.viewport.1}})),
            "Emulation.setDeviceMetricsOverride" => {
                let width = params["width"].as_u64().ok_or("missing viewport width")? as u16;
                let height = params["height"].as_u64().ok_or("missing viewport height")? as u16;
                transport.viewport = (width, height);
                Ok(json!({}))
            }
            "Page.addScriptToEvaluateOnNewDocument" => Ok(json!({})),
            "Page.enable" | "Browser.setDownloadBehavior" | "Page.setDownloadBehavior" => Ok(json!({})),
            "Input.insertText" => bidi_keys(
                transport,
                params["text"].as_str().ok_or("expected text")?,
            ),
            "Input.dispatchKeyEvent" => bidi_key_event(
                transport,
                params["key"].as_str().ok_or("expected key")?,
                params["type"].as_str().ok_or("expected key event type")?,
            ),
            "Input.dispatchMouseEvent" => bidi_mouse(transport, &params),
            "Input.dispatchTouchEvent" => bidi_touch(transport, &params),
            "Accessibility.getFullAXTree" => bidi_accessibility(transport),
            "Browser.close" => { let _ = transport.command("session.end", json!({})); Ok(json!({})) }
            _ => Err(format!("Firefox does not support browser command {method}").into()),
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
        let _ = self.call("Browser.close", json!({}));
        for _ in 0..50 {
            if let Ok(Some(_)) = self.process.0.try_wait() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl BidiTransport {
    fn command(&mut self, method: &str, params: Value) -> Result<Value> {
        self.sequence += 1;
        let id = self.sequence;
        write_websocket_frame(
            &mut self.stream,
            &json!({"id":id,"method":method,"params":params}),
        )?;
        loop {
            let message = read_websocket_frame(&mut self.stream)?;
            if message["id"] != id {
                continue;
            }
            if message["type"] == "error" {
                return Err(format!("Firefox {}: {}", message["error"], message["message"]).into());
            }
            return Ok(message["result"].clone());
        }
    }
}

fn bidi_keys(transport: &mut BidiTransport, text: &str) -> Result<Value> {
    let actions = text
        .chars()
        .flat_map(|character| {
            let value = character.to_string();
            [
                json!({"type":"keyDown","value":value}),
                json!({"type":"keyUp","value":value}),
            ]
        })
        .collect::<Vec<_>>();
    transport.command("input.performActions", json!({"context":transport.context,"actions":[{"type":"key","id":"keyboard","actions":actions}]}))
}

fn bidi_key_event(transport: &mut BidiTransport, key: &str, event_type: &str) -> Result<Value> {
    let action_type = match event_type {
        "keyDown" => "keyDown",
        "keyUp" => "keyUp",
        _ => return Err(format!("unsupported key event {event_type}").into()),
    };
    transport.command(
        "input.performActions",
        json!({
            "context":transport.context,
            "actions":[{"type":"key","id":"keyboard","actions":[{"type":action_type,"value":key}]}]
        }),
    )
}

fn bidi_mouse(transport: &mut BidiTransport, params: &Value) -> Result<Value> {
    let kind = params["type"].as_str().ok_or("missing mouse event type")?;
    let x = params["x"].as_f64().ok_or("missing mouse x")?.round() as i64;
    let y = params["y"].as_f64().ok_or("missing mouse y")?.round() as i64;
    let action = match kind {
        "mousePressed" => json!({"type":"pointerDown","button":0}),
        "mouseReleased" => json!({"type":"pointerUp","button":0}),
        "mouseMoved" => json!({"type":"pointerMove","x":x,"y":y,"duration":0}),
        "mouseWheel" => return transport.command("input.performActions", json!({"context":transport.context,"actions":[{"type":"wheel","id":"wheel","actions":[{"type":"scroll","x":x,"y":y,"deltaX":params["deltaX"],"deltaY":params["deltaY"],"duration":0}]}]})),
        _ => return Err(format!("unsupported mouse event {kind}").into()),
    };
    let mut actions = vec![json!({"type":"pointerMove","x":x,"y":y,"duration":0})];
    actions.push(action);
    transport.command("input.performActions", json!({"context":transport.context,"actions":[{"type":"pointer","id":"mouse","parameters":{"pointerType":"mouse"},"actions":actions}]}))
}

fn bidi_touch(transport: &mut BidiTransport, params: &Value) -> Result<Value> {
    let kind = params["type"].as_str().ok_or("missing touch event type")?;
    if kind == "touchCancel" {
        return transport.command("input.releaseActions", json!({"context":transport.context}));
    }
    let point = params["touchPoints"]
        .as_array()
        .and_then(|points| points.first());
    let x = point
        .and_then(|value| value["x"].as_f64())
        .unwrap_or(0.0)
        .round() as i64;
    let y = point
        .and_then(|value| value["y"].as_f64())
        .unwrap_or(0.0)
        .round() as i64;
    let action = match kind {
        "touchStart" => json!({"type":"pointerDown","button":0}),
        "touchMove" => json!({"type":"pointerMove","x":x,"y":y,"duration":0}),
        "touchEnd" => json!({"type":"pointerUp","button":0}),
        _ => return Err("unsupported touch event".into()),
    };
    let mut actions = vec![json!({"type":"pointerMove","x":x,"y":y,"duration":0})];
    actions.push(action);
    transport.command("input.performActions", json!({"context":transport.context,"actions":[{"type":"pointer","id":"touch","parameters":{"pointerType":"touch"},"actions":actions}]}))
}

fn bidi_accessibility(transport: &mut BidiTransport) -> Result<Value> {
    let expression = r#"JSON.stringify([...document.querySelectorAll('button,a,input,textarea,select,[role]')].slice(0,512).map((element,index)=>({nodeId:String(index),role:{value:element.getAttribute('role')||element.tagName.toLowerCase()},name:{value:(element.innerText||element.getAttribute('aria-label')||element.getAttribute('placeholder')||element.value||'').slice(0,200)},disabled:!!element.disabled})))"#;
    let result = transport.command("script.evaluate", json!({"expression":expression,"target":{"context":transport.context},"awaitPromise":false}))?;
    let nodes = remote_value(&result["result"]);
    Ok(
        json!({"nodes":serde_json::from_str::<Value>(nodes.as_str().unwrap_or("[]")).unwrap_or_else(|_| json!([]))}),
    )
}

fn remote_value(value: &Value) -> Value {
    if let Some(value) = value.get("value") {
        return value.clone();
    }
    if value["type"] == "undefined" {
        Value::Null
    } else {
        value.clone()
    }
}

fn write_websocket_frame(stream: &mut TcpStream, value: &Value) -> Result<()> {
    let payload = serde_json::to_vec(value)?;
    let mask = [0x61_u8, 0x62, 0x63, 0x64];
    let mut frame = vec![0x81];
    match payload.len() {
        0..=125 => frame.push(0x80 | payload.len() as u8),
        126..=65535 => {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        _ => {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
    }
    frame.extend_from_slice(&mask);
    frame.extend(
        payload
            .iter()
            .enumerate()
            .map(|(index, byte)| byte ^ mask[index % 4]),
    );
    stream.write_all(&frame)?;
    Ok(())
}

fn read_websocket_frame(stream: &mut TcpStream) -> Result<Value> {
    loop {
        let mut header = [0_u8; 2];
        stream.read_exact(&mut header)?;
        let opcode = header[0] & 0x0f;
        let masked = header[1] & 0x80 != 0;
        let mut length = u64::from(header[1] & 0x7f);
        if length == 126 {
            let mut bytes = [0; 2];
            stream.read_exact(&mut bytes)?;
            length = u64::from(u16::from_be_bytes(bytes));
        } else if length == 127 {
            let mut bytes = [0; 8];
            stream.read_exact(&mut bytes)?;
            length = u64::from_be_bytes(bytes);
        }
        let mut mask = [0_u8; 4];
        if masked {
            stream.read_exact(&mut mask)?;
        }
        if length > 4 * 1024 * 1024 {
            return Err("Firefox WebSocket message is too large".into());
        }
        let mut payload = vec![0_u8; length as usize];
        stream.read_exact(&mut payload)?;
        if masked {
            for (index, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[index % 4];
            }
        }
        match opcode {
            1 => return Ok(serde_json::from_slice(&payload)?),
            8 => return Err("Firefox WebSocket disconnected".into()),
            9 => continue,
            _ => continue,
        }
    }
}

fn connect_bidi(port: u16) -> Result<TcpStream> {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(mut stream) => {
                stream.set_read_timeout(Some(Duration::from_millis(500)))?;
                let key = STANDARD.encode([0x61_u8; 16]);
                let request = format!(
                    "GET /session HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
                );
                if stream.write_all(request.as_bytes()).is_err() {
                    continue;
                }
                let mut response = Vec::new();
                let mut tail = [0_u8; 4];
                let handshake = loop {
                    let mut byte = [0_u8; 1];
                    if stream.read_exact(&mut byte).is_err() {
                        break false;
                    }
                    response.push(byte[0]);
                    tail.rotate_left(1);
                    tail[3] = byte[0];
                    if tail == *b"\r\n\r\n" {
                        break true;
                    }
                };
                if !handshake || !String::from_utf8_lossy(&response).starts_with("HTTP/1.1 101") {
                    if Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                    return Err("Firefox Remote Agent did not upgrade to WebSocket".into());
                }
                stream.set_read_timeout(Some(Duration::from_secs(12)))?;
                return Ok(stream);
            }
            Err(error) if Instant::now() < deadline => {
                let _ = error;
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => {
                return Err(format!("could not connect to Firefox Remote Agent: {error}").into());
            }
        }
    }
}

fn write_firefox_prefs(profile: &Path, language: &str, download_dir: &Path) -> Result<()> {
    let escaped = serde_json::to_string(&download_dir.to_string_lossy().to_string())?;
    let language = serde_json::to_string(language)?;
    let language_prefs = if language == "\"\"" {
        String::new()
    } else {
        format!(
            "user_pref(\"intl.accept_languages\", {language});\nuser_pref(\"intl.locale.requested\", {language});\n"
        )
    };
    let prefs = format!(
        "user_pref(\"browser.download.folderList\", 2);\nuser_pref(\"browser.download.dir\", {escaped});\nuser_pref(\"browser.download.useDownloadDir\", true);\nuser_pref(\"browser.download.alwaysOpenPanel\", false);\nuser_pref(\"browser.download.manager.showWhenStarting\", false);\nuser_pref(\"browser.helperApps.neverAsk.saveToDisk\", \"application/octet-stream,application/pdf,text/plain,application/zip,image/png,image/jpeg\");\n{language_prefs}user_pref(\"dom.ipc.processCount\", 1);\nuser_pref(\"dom.ipc.processCount.webIsolated\", 1);\n"
    );
    std::fs::write(profile.join("user.js"), prefs)?;
    Ok(())
}

fn chromium_executable() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("APPBOX_CHROME") {
        let path = PathBuf::from(path);
        if !path.is_file() {
            return Err(
                format!("APPBOX_CHROME does not point to a file: {}", path.display()).into(),
            );
        }
        return Ok(path);
    }
    find_executable(&[
        "google-chrome",
        "google-chrome-stable",
        "chromium",
        "chromium-browser",
    ])
    .ok_or_else(|| "Install Chrome or Chromium, or set APPBOX_BROWSER=firefox".into())
}

fn firefox_executable() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("APPBOX_FIREFOX") {
        let path = PathBuf::from(path);
        if !path.is_file() {
            return Err(format!(
                "APPBOX_FIREFOX does not point to a file: {}",
                path.display()
            )
            .into());
        }
        return Ok(path);
    }
    find_executable(&["firefox", "firefox-esr"])
        .ok_or_else(|| "Install Firefox or set APPBOX_FIREFOX to its executable".into())
}

fn find_executable(names: &[&str]) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    names.iter().find_map(|name| {
        std::env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
    })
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
