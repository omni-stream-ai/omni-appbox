use crate::{
    evidence,
    local::{self, Result, root, unique},
    storage::{fd_path, open_optional_dir, session_id},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::{self, File},
    hash::{DefaultHasher, Hash, Hasher},
    io::{Cursor, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tiny_http::{Header, Request, Response, Server};

type Reply = Response<Box<dyn Read + Send>>;
const SHARE_TTL: Duration = Duration::from_secs(3600);
const REALTIME_BOUNDARY: &str = "appbox-frame";

struct RealtimeFrameStream {
    id: String,
    buffer: Vec<u8>,
    started: bool,
    last_frame_hash: Option<u64>,
}

impl Read for RealtimeFrameStream {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        if self.buffer.is_empty() {
            let frame = loop {
                let data = match local::request(&self.id, &["frame".into()]) {
                    Ok(Value::String(data)) => data,
                    Ok(_) | Err(_) => return Ok(0),
                };
                let Ok(frame) = STANDARD.decode(data) else {
                    return Ok(0);
                };
                let mut hasher = DefaultHasher::new();
                frame.hash(&mut hasher);
                let hash = hasher.finish();
                if self.last_frame_hash == Some(hash) {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
                self.last_frame_hash = Some(hash);
                break frame;
            };
            let header = if self.started {
                format!(
                    "\r\n--{REALTIME_BOUNDARY}\r\nContent-Type: image/png\r\nContent-Length: {}\r\nCache-Control: no-cache\r\n\r\n",
                    frame.len()
                )
            } else {
                self.started = true;
                format!(
                    "--{REALTIME_BOUNDARY}\r\nContent-Type: image/png\r\nContent-Length: {}\r\nCache-Control: no-cache\r\n\r\n",
                    frame.len()
                )
            };
            self.buffer.extend_from_slice(header.as_bytes());
            self.buffer.extend_from_slice(&frame);
            std::thread::sleep(Duration::from_millis(100));
        }
        let count = output.len().min(self.buffer.len());
        output[..count].copy_from_slice(&self.buffer[..count]);
        self.buffer.drain(..count);
        Ok(count)
    }
}

#[derive(Clone)]
struct SharedSession {
    id: String,
    evidence_directory: Option<(u64, u64)>,
}

#[derive(Clone)]
struct Grant {
    role: String,
    session: Option<SharedSession>,
    expires: Option<Instant>,
    identity: String,
}
struct Service {
    grants: Mutex<HashMap<String, Grant>>,
}

fn json_reply(status: u16, data: Value) -> Reply {
    Response::from_string(data.to_string())
        .with_status_code(status)
        .with_header(header("Content-Type", "application/json"))
        .boxed()
}
fn header(key: &str, value: &str) -> Header {
    Header::from_bytes(key, value).unwrap()
}
fn value<'a>(body: &'a Value, key: &str) -> Result<&'a str> {
    body[key]
        .as_str()
        .ok_or_else(|| format!("missing {key}").into())
}
fn field<'a>(req: &'a Request, name: &'static str) -> Option<&'a str> {
    req.headers()
        .iter()
        .find(|h| h.field.equiv(name))
        .map(|h| h.value.as_str())
}
fn visible_session_ids(project: &Option<String>) -> Result<Vec<String>> {
    let Some(project) = project else {
        return Ok(Vec::new());
    };
    let mut ids = Vec::new();
    for entry in fs::read_dir(root()?)? {
        let id = entry?.file_name().to_string_lossy().into_owned();
        if id.starts_with("local-")
            && local::request(&id, &["info".into()]).is_ok_and(|info| info["project"] == *project)
        {
            ids.push(id);
        }
    }
    Ok(ids)
}

fn session_artifacts(directory: &std::path::Path) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_file()
            && (name.ends_with(".png") || name.ends_with(".mp4") || name.ends_with("-report.json"))
        {
            items.push(json!({"name":name,"size":entry.metadata()?.len()}));
        }
    }
    items.sort_by(|a, b| b["name"].as_str().cmp(&a["name"].as_str()));
    Ok(items)
}

fn artifacts() -> Result<Vec<Value>> {
    let mut items = Vec::new();
    let parent = root()?.join("recordings");
    if parent.exists() {
        for dir in fs::read_dir(parent)? {
            let dir = dir?;
            if dir.file_type()?.is_dir() {
                items.extend(session_artifacts(&dir.path())?);
            }
        }
    }
    items.sort_by(|a, b| b["name"].as_str().cmp(&a["name"].as_str()));
    Ok(items)
}

fn download_exchange(project: &str, name: &str) -> Result<Reply> {
    let name = percent_decode_str(name).decode_utf8()?;
    let Some((path, file, _)) = crate::exchange::open_optional(project, &name)? else {
        return Ok(json_reply(404, json!({"error":"文件不存在"})));
    };
    let mime = mime_guess::from_path(&path).first_or_octet_stream();
    let encoded = utf8_percent_encode(&name, NON_ALPHANUMERIC).to_string();
    Ok(Response::from_file(file)
        .with_header(header("Content-Type", mime.as_ref()))
        .with_header(header(
            "Content-Disposition",
            &format!("attachment; filename*=UTF-8''{encoded}"),
        ))
        .boxed())
}

fn project_report(project: &str, id: &str) -> Option<Value> {
    let report = evidence::report(id).ok()?;
    (report["project"].as_str() == Some(project) && report["id"].as_str() == Some(id))
        .then_some(report)
}

fn project_history(project: &str) -> Result<Vec<Value>> {
    let entries = match fs::read_dir(root()?.join("recordings")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut reports = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if entry.file_type()?.is_dir()
            && let Some(id) = name.to_str()
            && let Some(report) = project_report(project, id)
            && let Some(started) = report["started"].as_u64()
        {
            reports.push((
                started,
                id.to_owned(),
                report["mode"].clone(),
                report["ended"].clone(),
                crate::storage::evidence_pinned(id)?,
            ));
        }
    }
    reports.sort_unstable_by(|a, b| {
        b.4.cmp(&a.4)
            .then_with(|| b.0.cmp(&a.0))
            .then_with(|| b.1.cmp(&a.1))
    });
    let mut unpinned = 0;
    Ok(reports
        .into_iter()
        .filter(|item| {
            if item.4 {
                true
            } else {
                unpinned += 1;
                unpinned <= 100
            }
        })
        .map(|(started, id, mode, ended, pinned)| {
            json!({"id":id,"mode":mode,"started":started,"ended":ended,"pinned":pinned})
        })
        .collect())
}

fn artifact_mime(id: &str, name: &str) -> Option<&'static str> {
    if !name
        .strip_prefix(id)
        .is_some_and(|suffix| suffix.starts_with('-'))
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return None;
    }
    if name.ends_with(".png") {
        Some("image/png")
    } else if name.ends_with(".mp4") {
        Some("video/mp4")
    } else if name == format!("{id}-report.json") {
        Some("application/json")
    } else {
        None
    }
}

fn download_artifact(directory: &Path, id: &str, name: &str) -> Result<Option<Reply>> {
    let Some(mime) = artifact_mime(id, name) else {
        return Ok(None);
    };
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(directory.join(name))
    {
        Ok(file) => file,
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                || error.raw_os_error() == Some(libc::ELOOP) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    if !file.metadata()?.is_file() {
        return Ok(None);
    }
    Ok(Some(
        Response::from_file(file)
            .with_header(header("Content-Type", mime))
            .boxed(),
    ))
}

fn retained_directory(id: &str) -> Result<Option<File>> {
    if !session_id(id) {
        return Ok(None);
    }
    let Some(parent) = open_optional_dir(&root()?.join("recordings"))? else {
        return Ok(None);
    };
    Ok(open_optional_dir(&fd_path(&parent).join(id))?)
}

fn stop_session(id: &str) -> Result<Value> {
    match local::request(id, &["stop".into()]) {
        Ok(result) => Ok(result),
        Err(error) => {
            let worker_stopped = error.downcast_ref::<std::io::Error>().is_some_and(|error| {
                matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                )
            });
            if worker_stopped && retained_directory(id)?.is_some() {
                Ok(json!({}))
            } else {
                Err(error)
            }
        }
    }
}

fn directory_identity(file: &File) -> Result<(u64, u64)> {
    let metadata = file.metadata()?;
    Ok((metadata.dev(), metadata.ino()))
}

impl Service {
    fn serve_evidence(
        &self,
        token: &str,
        id: &str,
        expected_directory: (u64, u64),
        method: &str,
        route: &[&str],
    ) -> Result<Reply> {
        let unavailable = || {
            self.grants.lock().unwrap().remove(token);
            Ok(json_reply(401, json!({"error":"验收证据已不再保留"})))
        };
        let Some(directory) = retained_directory(id)? else {
            return unavailable();
        };
        if directory_identity(&directory)? != expected_directory {
            return unavailable();
        }
        let path = fd_path(&directory);
        let result = match (method, route) {
            ("GET", ["api", "me"]) => json!({"role":"viewer","scope":"evidence","session":id}),
            ("GET", ["api", "artifacts"]) => {
                let mut items = match session_artifacts(&path) {
                    Ok(items) => items,
                    Err(error)
                        if error
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
                    {
                        return unavailable();
                    }
                    Err(error) => return Err(error),
                };
                items.retain(|item| {
                    item["name"]
                        .as_str()
                        .is_some_and(|name| artifact_mime(id, name).is_some())
                });
                json!(items)
            }
            ("GET", ["api", "artifacts", name]) => {
                return Ok(download_artifact(&path, id, name)?
                    .unwrap_or_else(|| json_reply(404, json!({"error":"未找到验收证据"}))));
            }
            _ => return Ok(json_reply(403, json!({"error":"无操作权限"}))),
        };
        Ok(json_reply(200, result))
    }

    fn serve(&self, req: &mut Request) -> Result<Reply> {
        let path = req.url().split('?').next().unwrap_or("").to_string();
        let method = req.method().as_str().to_string();
        if path == "/" && method == "GET" {
            return Ok(Response::from_string(include_str!("../web/index.html"))
                .with_header(header("Content-Type", "text/html; charset=utf-8"))
                .boxed());
        }
        let token = field(req, "Authorization")
            .and_then(|v| v.strip_prefix("Bearer "))
            .unwrap_or("");
        let grant = {
            let mut grants = self.grants.lock().unwrap();
            grants.retain(|_, g| g.expires.is_none_or(|expires| expires > Instant::now()));
            grants.get(token).cloned()
        };
        let mut scope = None;
        let grant = if grant.is_none()
            && let Some((user, project, role)) = crate::team::authenticate(token)?
        {
            scope = Some(project);
            Some(Grant {
                identity: format!("member:{user}"),
                role,
                session: None,
                expires: None,
            })
        } else {
            grant
        };
        let Some(grant) = grant else {
            return Ok(json_reply(401, json!({"error":"登录凭证无效或已过期"})));
        };
        let route = path.trim_start_matches('/').split('/').collect::<Vec<_>>();
        if let Some(session) = &grant.session {
            if let Some(directory) = session.evidence_directory {
                return self.serve_evidence(token, &session.id, directory, &method, &route);
            }
            if !root()?.join(&session.id).join("ipc").exists() {
                self.grants.lock().unwrap().remove(token);
                return Ok(json_reply(401, json!({"error":"会话已结束"})));
            }
        }
        let owner = grant.role == "owner";
        let operator = owner || grant.role == "operator";
        let actor = format!(
            "{}/{}",
            grant.identity,
            field(req, "X-AppBox-Client")
                .unwrap_or("default")
                .chars()
                .take(64)
                .collect::<String>()
        );
        let forbidden = || Ok(json_reply(403, json!({"error":"无操作权限"})));
        if method == "PUT"
            && owner
            && let ["api", "projects", project, "exchange", name] = route.as_slice()
        {
            let name = percent_decode_str(name).decode_utf8()?;
            let item = crate::exchange::put_stream(project, &name, &mut req.as_reader(), true)?;
            return Ok(json_reply(200, item));
        }
        let body = if matches!(method.as_str(), "POST" | "PUT") {
            let mut bytes = Vec::new();
            req.as_reader().take(65537).read_to_end(&mut bytes)?;
            if bytes.len() > 65536 {
                return Err("body too large".into());
            }
            if bytes.is_empty() {
                json!({})
            } else {
                serde_json::from_slice(&bytes)?
            }
        } else {
            Value::Null
        };
        let visible = |id: &str| {
            grant.session.as_ref().is_none_or(|s| s.id == id)
                && scope.as_ref().is_none_or(|project| {
                    local::request(id, &["info".into()])
                        .is_ok_and(|info| info["project"] == *project)
                })
        };
        let remote =
            |id: &str, op: &str| local::request(id, &["remote".into(), actor.clone(), op.into()]);
        let result = match (method.as_str(), route.as_slice()) {
            ("GET", ["api", "me"]) if owner => {
                json!({"role":grant.role,"capabilities":[
                    "headless-automation",
                    "direct-browser-desktop",
                    "native-desktop",
                    "android-desktop",
                    "realtime-mode",
                    "viewport-presets",
                    "managed-session-lease",
                    "session-presence",
                    "profile-template-sessions",
                    "download-exchange",
                ]})
            }
            ("GET", ["api", "me"]) => json!({"role":grant.role}),
            ("GET", ["api", "profile-templates"]) if owner => {
                json!({"templates":crate::projects::profile_template_names()?})
            }
            ("GET", ["api", id, "presence"]) if owner => {
                if !session_id(id) {
                    return Err("invalid local session ID".into());
                }
                // The run directory survives IPC shutdown until worker cleanup or a sweep.
                let present = open_optional_dir(&root()?.join(id))?.is_some();
                json!({"present":present})
            }
            ("GET", ["api", "projects", project, "acceptance"]) if owner => {
                json!({
                    "configured":crate::projects::has_saved_project(project),
                    "native":crate::projects::has_native_project(project),
                    "android":crate::projects::has_android_project(project),
                })
            }
            ("GET", ["api", "projects", project, "android"]) if owner => {
                crate::projects::android_project(project)?
            }
            ("PUT", ["api", "projects", project, "android"]) if owner => {
                let avd = value(&body, "avd")?;
                let apk = value(&body, "apk")?;
                let package = value(&body, "package")?;
                crate::projects::save_android_project(project, avd, apk, package)?;
                crate::projects::android_project(project)?
            }
            ("GET", ["api", "health"]) => json!({"ok":true,"version":env!("CARGO_PKG_VERSION")}),
            ("GET", ["api", "queue"]) if owner => crate::queue::list(),
            ("POST", ["api", "queue"]) if owner => crate::queue::submit(
                value(&body, "project")?,
                body["target"].as_str().unwrap_or(""),
                body["profile"].as_str().unwrap_or(""),
            )?,
            ("POST", ["api", "queue", id, "cancel"]) if owner => {
                crate::queue::cancel(id)?;
                json!({})
            }
            ("GET", ["api", "clean"]) if owner => crate::storage::preview()?,
            ("POST", ["api", "clean"]) if owner => {
                crate::storage::sweep()?;
                crate::storage::summary()?
            }
            ("GET", ["api", "storage"]) if owner => crate::storage::summary()?,
            ("GET", ["api", "projects", project, "storage"]) if owner => {
                crate::storage::project_usage(project)?
            }
            ("GET", ["api", "projects", project, "exchange"]) if owner => {
                json!({"project":project,"files":crate::exchange::list(project)?})
            }
            ("GET", ["api", "projects", project, "exchange", name]) if owner => {
                return download_exchange(project, name);
            }
            ("DELETE", ["api", "projects", project, "exchange"]) if owner => {
                crate::exchange::clear(project)?;
                json!({"project":project,"files":[]})
            }
            ("DELETE", ["api", "projects", project, "exchange", name]) if owner => {
                let name = percent_decode_str(name).decode_utf8()?;
                if crate::exchange::open_optional(project, &name)?.is_none() {
                    return Ok(json_reply(404, json!({"error":"文件不存在"})));
                }
                crate::exchange::remove(project, &name)?;
                json!({"removed":name})
            }
            ("GET", ["api", "sessions"]) => {
                let mut sessions = Vec::new();
                for entry in fs::read_dir(root()?)? {
                    let id = entry?.file_name().to_string_lossy().into_owned();
                    if id.starts_with("local-")
                        && visible(&id)
                        && let Ok(mut info) = remote(&id, "info")
                    {
                        info.as_object_mut().unwrap().remove("target");
                        info["id"] = json!(id);
                        sessions.push(info);
                    }
                }
                json!(sessions)
            }
            ("POST", ["api", "start"]) if owner => {
                use local::SessionProfile;

                let project = value(&body, "project")?;
                let managed_lease_seconds =
                    local::parse_managed_lease_seconds(body.get("managed_lease_seconds"))?;
                if body["runtime"] == "android" {
                    let mode = match body.get("mode") {
                        None => "desktop",
                        Some(Value::String(mode))
                            if matches!(mode.as_str(), "desktop" | "realtime") =>
                        {
                            mode.as_str()
                        }
                        _ => return Err("Android mode must be desktop or realtime".into()),
                    };
                    if body.as_object().is_none_or(|fields| {
                        fields.keys().any(|field| {
                            !matches!(
                                field.as_str(),
                                "project" | "runtime" | "mode" | "managed_lease_seconds"
                            )
                        })
                    }) {
                        return Err("unexpected field for Android session".into());
                    }
                    let id = crate::projects::start_android_desktop_with_mode(
                        project,
                        managed_lease_seconds.into(),
                        mode,
                    )?;
                    return Ok(json_reply(200, json!({"id":id})));
                }
                let viewport = crate::browser::ViewportPreset::from_value(&body["viewport"])?;
                if let Some(runtime) = body.get("runtime") {
                    match runtime.as_str() {
                        Some("native") => {
                            let mode = match body.get("mode") {
                                None => "desktop",
                                Some(Value::String(mode))
                                    if matches!(mode.as_str(), "desktop" | "realtime") =>
                                {
                                    mode.as_str()
                                }
                                _ => return Err("Native mode must be desktop or realtime".into()),
                            };
                            if body.as_object().is_none_or(|fields| {
                                fields.keys().any(|field| {
                                    !matches!(
                                        field.as_str(),
                                        "project"
                                            | "runtime"
                                            | "mode"
                                            | "viewport"
                                            | "managed_lease_seconds"
                                    )
                                })
                            }) {
                                return Err("unexpected field for native session".into());
                            }
                            let id = crate::projects::start_native_project_with_mode(
                                project,
                                viewport,
                                managed_lease_seconds.into(),
                                mode,
                            )?;
                            return Ok(json_reply(200, json!({"id":id})));
                        }
                        Some("web") => {}
                        _ => return Err("invalid session runtime".into()),
                    }
                }
                let mode = match body.get("mode") {
                    None => "headless",
                    Some(mode) => match mode.as_str() {
                        Some("headless") => "headless",
                        Some("desktop") => "desktop",
                        Some("realtime") => "realtime",
                        _ => return Err("invalid browser mode".into()),
                    },
                };
                let profile = body["profile"].as_str().unwrap_or("");
                let firefox_profile = body.get("firefox_profile");
                let target = body["target"].as_str().unwrap_or("");
                let profile = if let Some(template) = body.get("profile_template") {
                    if body.get("profile").is_some() || firefox_profile.is_some() {
                        return Err("profile, firefox_profile, and profile_template cannot be used together".into());
                    }
                    SessionProfile::Template(
                        template
                            .as_str()
                            .ok_or("profile_template must be a string")?,
                    )
                } else if body["temporary_profile"] == true {
                    if firefox_profile.is_some() {
                        return Err("firefox_profile cannot be used with temporary_profile".into());
                    }
                    SessionProfile::Temporary
                } else if let Some(firefox_profile) = firefox_profile {
                    if body.get("profile").is_some() {
                        return Err("profile and firefox_profile cannot be used together".into());
                    }
                    let name = firefox_profile
                        .as_str()
                        .ok_or("firefox_profile must be a string")?;
                    if name.is_empty() {
                        return Err("firefox_profile must not be empty".into());
                    }
                    if !std::path::Path::new(name).is_absolute() {
                        return Err("firefox_profile must be an absolute path".into());
                    }
                    SessionProfile::FirefoxPath(name)
                } else if profile.is_empty() {
                    if matches!(mode, "desktop" | "realtime") {
                        SessionProfile::Temporary
                    } else {
                        SessionProfile::Default
                    }
                } else {
                    SessionProfile::Personal(profile)
                };
                let id = if target.is_empty() {
                    crate::projects::start_saved_project_with_profile(
                        project,
                        profile,
                        mode,
                        viewport,
                        managed_lease_seconds.into(),
                    )?
                } else {
                    local::start_session_with_run(
                        project,
                        target,
                        profile,
                        mode,
                        None,
                        viewport,
                        managed_lease_seconds.into(),
                    )?
                };
                json!({"id":id})
            }
            ("GET", ["api", id, "logs"]) if operator && visible(id) => {
                local::request(id, &["logs".into()])?
            }
            ("GET", ["api", "project-evidence", project]) if owner => {
                json!(project_history(project)?)
            }
            ("PUT", ["api", "project-evidence", project, id, "retention"]) if owner => {
                if project_report(project, id).is_none() {
                    return Ok(json_reply(404, json!({"error":"未找到验收证据"})));
                }
                let pinned = body["pinned"].as_bool().ok_or("missing pinned boolean")?;
                crate::storage::retain_evidence(project, id, pinned)?;
                json!({"pinned":crate::storage::evidence_pinned(id)?})
            }
            ("GET", ["api", "project-evidence", project, id, rest @ ..]) if owner => {
                let not_found = || Ok(json_reply(404, json!({"error":"未找到验收证据"})));
                let Some(report) = project_report(project, id) else {
                    return not_found();
                };
                match rest {
                    ["artifacts", name] => {
                        return match download_artifact(&evidence::directory(id)?, id, name)? {
                            Some(reply) => Ok(reply),
                            None => not_found(),
                        };
                    }
                    [] => {}
                    _ => return not_found(),
                }
                let events = evidence::events(id)?;
                let artifacts = session_artifacts(&evidence::directory(id)?)?;
                json!({"report":report,"events":events,"artifacts":artifacts,"pinned":crate::storage::evidence_pinned(id)?})
            }
            ("GET", ["api", "artifacts"]) => {
                let allowed: Vec<String> = if owner {
                    Vec::new()
                } else if let Some(session) = &grant.session {
                    vec![session.id.clone()]
                } else if scope.is_some() {
                    visible_session_ids(&scope)?
                } else {
                    return forbidden();
                };
                let mut items = artifacts()?;
                if !owner {
                    items.retain(|item| {
                        item["name"].as_str().is_some_and(|name| {
                            allowed.iter().any(|id| name.starts_with(&format!("{id}-")))
                        })
                    });
                }
                json!(items)
            }
            ("GET", ["api", "artifacts", name]) => {
                let id = name.get(..22).ok_or("bad artifact")?;
                if !visible(id) || !artifacts()?.iter().any(|a| a["name"] == *name) {
                    return forbidden();
                }
                let file = File::open(evidence::directory(id)?.join(name))?;
                let mime = if name.ends_with(".png") {
                    "image/png"
                } else if name.ends_with(".json") {
                    "application/json"
                } else {
                    "video/mp4"
                };
                return Ok(Response::from_file(file)
                    .with_header(header("Content-Type", mime))
                    .boxed());
            }
            ("GET", ["api", id, "health"]) if visible(id) => {
                local::request(id, &["health".into()])?
            }
            ("GET", ["api", id, "frame"]) if visible(id) => {
                let data = remote(id, "frame")?;
                let frame = STANDARD.decode(data.as_str().ok_or("no frame")?)?;
                let mut hasher = DefaultHasher::new();
                frame.hash(&mut hasher);
                let tag = format!("\"{:016x}\"", hasher.finish());
                if field(req, "If-None-Match").is_some_and(|tags| {
                    tags.split(',')
                        .map(str::trim)
                        .any(|item| item == "*" || item.strip_prefix("W/").unwrap_or(item) == tag)
                }) {
                    return Ok(Response::empty(304)
                        .with_header(header("ETag", &tag))
                        .boxed());
                }
                let len = frame.len();
                return Ok(Response::new(
                    200.into(),
                    vec![header("Content-Type", "image/png"), header("ETag", &tag)],
                    Cursor::new(frame),
                    Some(len),
                    None,
                )
                .boxed());
            }
            ("GET", ["api", id, "realtime"]) if visible(id) => {
                let info = remote(id, "info")?;
                if !matches!(info["mode"].as_str(), Some("desktop" | "realtime")) {
                    return Ok(json_reply(409, json!({"error":"实时画面需要桌面会话"})));
                }
                let stream = RealtimeFrameStream {
                    id: (*id).to_owned(),
                    buffer: Vec::new(),
                    started: false,
                    last_frame_hash: None,
                };
                return Ok(Response::new(
                    200.into(),
                    vec![
                        header(
                            "Content-Type",
                            &format!("multipart/x-mixed-replace; boundary={REALTIME_BOUNDARY}"),
                        ),
                        header("Cache-Control", "no-cache, no-store"),
                        header("Connection", "close"),
                    ],
                    Box::new(stream),
                    None,
                    None,
                )
                .boxed());
            }
            ("GET", ["api", id, "events"]) if visible(id) => json!(evidence::events(id)?),
            ("GET", ["api", id, "report"]) if visible(id) => evidence::report(id)?,
            ("GET", ["api", id, "console"]) if operator && visible(id) => {
                local::request(id, &["console".into()])?
            }
            ("GET", ["api", id, "accessibility"]) if operator && visible(id) => {
                local::request(id, &["accessibility".into()])?
            }
            ("GET", ["api", id, "stream"]) if visible(id) => {
                let events = evidence::events(id)?;
                let offset = field(req, "Last-Event-ID")
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(0);
                let mut data = String::from("retry: 1500\n\n");
                for (idx, event) in events.iter().enumerate().skip(offset) {
                    data.push_str(&format!("id: {}\ndata: {}\n\n", idx + 1, event));
                }
                return Ok(Response::from_string(data)
                    .with_header(header("Content-Type", "text/event-stream"))
                    .boxed());
            }
            ("POST", ["api", id, "automation"]) if owner => {
                let info = remote(id, "info")?;
                if info["runtime"] == "android" && info["control_available"] != false {
                    return forbidden();
                }
                local::request(id, &["automation".into(), body.to_string()])?
            }
            ("POST", ["api", id, action]) if visible(id) => match *action {
                "lease" if owner => {
                    if local::request(id, &["renew-managed-lease".into()])? == true {
                        return Ok(Response::empty(204).boxed());
                    }
                    return Ok(json_reply(
                        409,
                        json!({"error":"session has no renewable managed lease"}),
                    ));
                }
                "check" | "wait" if operator => {
                    let mut command = vec![action.to_string(), value(&body, "text")?.into()];
                    if *action == "wait" {
                        command.push(
                            body["timeout_ms"]
                                .as_u64()
                                .unwrap_or(10_000)
                                .min(30_000)
                                .to_string(),
                        );
                    }
                    local::request(id, &command)?
                }
                "takeover" if operator => {
                    let info = remote(id, "info")?;
                    let next = local::take_over(&info)?;
                    json!({"id":next})
                }
                "share" if owner => {
                    let (role, evidence_directory) = match body.get("scope") {
                        Some(scope) if scope == "evidence" => {
                            let Some(directory) = retained_directory(id)? else {
                                return Ok(json_reply(404, json!({"error":"未找到验收证据"})));
                            };
                            ("viewer", Some(directory_identity(&directory)?))
                        }
                        scope if scope.is_none_or(|scope| scope == "live") => {
                            let role = value(&body, "role")?;
                            if !matches!(role, "controller" | "viewer") {
                                return forbidden();
                            }
                            let info = remote(id, "info")?;
                            if role == "controller" {
                                if info["control_available"] == false {
                                    return Err("当前会话仅支持查看画面".into());
                                }
                                if !matches!(info["mode"].as_str(), Some("desktop" | "realtime")) {
                                    return Err("请先开启交互桌面".into());
                                }
                            }
                            evidence::log(id, &format!("share {role}"))?;
                            (role, None)
                        }
                        _ => return Err("invalid share scope".into()),
                    };
                    let token = unique()?;
                    self.grants.lock().unwrap().insert(
                        token.clone(),
                        Grant {
                            identity: unique()?,
                            role: role.into(),
                            session: Some(SharedSession {
                                id: (*id).to_owned(),
                                evidence_directory,
                            }),
                            expires: Some(Instant::now() + SHARE_TTL),
                        },
                    );
                    json!({"token":token})
                }
                "revoke" if owner => {
                    self.grants
                        .lock()
                        .unwrap()
                        .retain(|_, g| g.session.as_ref().is_none_or(|s| s.id != *id));
                    match local::request(id, &["revoke".into()]) {
                        Ok(_) => {}
                        Err(error) => {
                            let stopped = error.downcast_ref::<std::io::Error>().is_some_and(|e| {
                                matches!(
                                    e.kind(),
                                    std::io::ErrorKind::NotFound
                                        | std::io::ErrorKind::ConnectionRefused
                                )
                            });
                            if !stopped || retained_directory(id)?.is_none() {
                                return Err(error);
                            }
                        }
                    }
                    json!({})
                }
                "stop" if operator => stop_session(id)?,
                "record" | "finish" | "snapshot" if operator => {
                    local::request(id, &[action.to_string()])?
                }
                "claim" if grant.role != "viewer" => {
                    if remote(id, "info")?["control_available"] == false {
                        return Err("当前会话仅支持查看画面".into());
                    }
                    remote(id, action)?
                }
                "release" if grant.role != "viewer" => remote(id, action)?,
                "click" | "type" | "key" | "drag" | "scroll" | "touch"
                    if grant.role != "viewer" =>
                {
                    local::request(
                        id,
                        &["remote".into(), actor, action.to_string(), body.to_string()],
                    )?
                }
                _ => return forbidden(),
            },
            _ => return forbidden(),
        };
        Ok(json_reply(200, result))
    }
}

pub fn run(args: &[String]) -> Result<()> {
    crate::storage::sweep()?;
    let addr = args.get(1).map(String::as_str).unwrap_or("127.0.0.1:8790");
    let server = Arc::new(Server::http(addr).map_err(|e| e.to_string())?);
    let token = std::env::var("APPBOX_OWNER_TOKEN").unwrap_or(unique()?);
    if token.len() < 24 {
        return Err("owner token needs at least 24 characters".into());
    }
    let owner = Grant {
        role: "owner".into(),
        identity: unique()?,
        session: None,
        expires: None,
    };
    let state = Arc::new(Service {
        grants: Mutex::new(HashMap::from([(token.clone(), owner)])),
    });
    println!("AppBox http://{}/", server.server_addr());
    if std::env::var_os("APPBOX_OWNER_TOKEN").is_none() {
        println!("Owner token {token}");
    }
    std::thread::spawn(|| {
        loop {
            std::thread::sleep(Duration::from_secs(300));
            if let Err(e) = crate::storage::sweep() {
                eprintln!("storage: {e}");
            }
        }
    });
    let mut threads = Vec::new();
    for _ in 0..6 {
        let service = state.clone();
        let http = server.clone();
        threads.push(std::thread::spawn(move || {
            for mut req in http.incoming_requests() {
                let reply = service
                    .serve(&mut req)
                    .unwrap_or_else(|e| json_reply(400, json!({"error":e.to_string()})));
                let _ = req.respond(
                    reply
                        .with_header(header("Cache-Control", "no-store"))
                        .with_header(header("Referrer-Policy", "no-referrer"))
                        .with_header(header("X-Content-Type-Options", "nosniff")),
                );
            }
        }));
    }
    for thread in threads {
        let _ = thread.join();
    }
    Ok(())
}
