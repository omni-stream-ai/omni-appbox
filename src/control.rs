use crate::{
    browser::Browser,
    evidence::{self, Recorder},
    local::{Result, Session},
};
use serde_json::{Value, json};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct Control {
    owner: Option<(String, Instant)>,
    pub recorder: Option<Recorder>,
    error: Option<String>,
}

impl Control {
    pub fn recording_error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn tick(&mut self, id: &str, session: &mut Session) {
        if self
            .owner
            .as_ref()
            .is_some_and(|(_, t)| t.elapsed() > Duration::from_secs(30))
            && self.release_control(session).is_ok()
        {
            let _ = evidence::log(id, "control expired");
        }
        if let Some(rec) = &mut self.recorder
            && let Err(e) = rec.tick(session)
        {
            if let Some(rec) = self.recorder.take() {
                self.finish_failed_recording(id, rec, e.to_string());
            } else {
                self.recording_failed(id, e.to_string());
            }
        }
    }

    fn release_control(&mut self, session: &mut Session) -> Result<()> {
        match session {
            Session::Web(browser) => browser.cancel_touch()?,
            Session::Native(desktop) => desktop.release_touch()?,
            Session::Android(_) => (),
        }
        self.owner = None;
        Ok(())
    }

    fn recording_failed(&mut self, id: &str, error: String) {
        self.error = Some(error);
        let _ = evidence::log(id, "recording interrupted");
    }

    fn finish_failed_recording(&mut self, id: &str, recorder: Recorder, mut error: String) {
        if let Err(finish_error) = recorder.finish() {
            error.push_str("; finalization failed: ");
            error.push_str(&finish_error.to_string());
        }
        self.recording_failed(id, error);
    }

    pub fn finish_recording(&mut self, id: &str) {
        let Some(recorder) = self.recorder.take() else {
            return;
        };
        if let Err(error) = recorder.finish() {
            self.recording_failed(id, error.to_string());
        }
    }
    pub fn dispatch(
        &mut self,
        id: &str,
        session: &mut Session,
        args: &[String],
        info: &Value,
    ) -> Result<Value> {
        let (user, cmd) = match args {
            [kind, user, rest @ ..] if kind == "remote" => (Some(user), rest),
            _ => (None, args),
        };
        let op = cmd.first().ok_or("missing action")?.as_str();
        let mine = self.owner.as_ref().is_some_and(|(u, _)| Some(u) == user);
        match op {
            "info" => {
                let mut result = info.clone();
                result["recording"] = json!(self.recorder.is_some());
                result["recording_error"] = json!(self.error);
                result["control"] = json!(mine);
                result["occupied"] = json!(self.owner.is_some());
                return Ok(result);
            }
            "health" => {
                return Ok(json!({"ready":session.ready()?,"recording_error":self.error}));
            }
            "automation"
                if user.is_none()
                    && (info["mode"] == "headless"
                        || info["mode"] == "realtime"
                        || matches!(info["runtime"].as_str(), Some("native" | "android"))) =>
            {
                if self.owner.is_some() {
                    return Err("desktop already controlled".into());
                }
                let data: Value = serde_json::from_str(cmd.get(1).ok_or("missing payload")?)?;
                let op = data["action"].as_str().ok_or("missing action")?;
                let verify = data["verify"] == true;
                if !matches!(op, "click" | "type" | "key" | "scroll" | "drag")
                    || (op == "drag"
                        && !matches!(info["runtime"].as_str(), Some("native" | "android")))
                {
                    return Err("unsupported automation action".into());
                }
                let before = verify.then(|| session.screenshot(false)).transpose()?;
                let result = remote_input(session, op, &data)?;
                if let Some(before) = before {
                    let after = session.screenshot(false)?;
                    let changed = frame_hash(&before) != frame_hash(&after);
                    evidence::log(
                        id,
                        &format!("{op} · {}", if changed { "changed" } else { "unchanged" }),
                    )?;
                    return Ok(json!({"changed":changed,"result":result}));
                }
                evidence::log(id, op)?;
                return Ok(result);
            }
            "claim" => {
                if !matches!(info["mode"].as_str(), Some("desktop" | "realtime"))
                    || info["control_available"] == false
                    || (self.owner.is_some() && !mine)
                {
                    return Err("desktop unavailable or already controlled".into());
                }
                if !mine {
                    self.release_control(session)?;
                }
                self.owner = Some((user.ok_or("missing viewer")?.clone(), Instant::now()));
            }
            "revoke" if user.is_none() => {
                self.release_control(session)?;
            }
            "release" => {
                if !mine {
                    return Err("control not held".into());
                }
                self.release_control(session)?;
            }
            "frame" | "screenshot" => {
                if mine && op == "frame" {
                    self.owner.as_mut().unwrap().1 = Instant::now();
                }
                return Ok(json!(session.screenshot(false)?));
            }
            "record" => {
                if self.recorder.is_some() {
                    return Err("already recording".into());
                }
                let mut recorder = Recorder::start(id)?;
                if let Err(error) = recorder.tick(session) {
                    self.finish_failed_recording(id, recorder, error.to_string());
                    return Err(error);
                }
                self.recorder = Some(recorder);
                self.error = None;
            }
            "finish" => {
                let recorder = self.recorder.take().ok_or("no active recording")?;
                if let Err(error) = recorder.finish() {
                    self.recording_failed(id, error.to_string());
                    return Err(error);
                }
            }
            "check" if cmd.len() == 2 && self.owner.is_none() => {
                return evidence::check(id, session, &cmd[1]);
            }
            "wait" if (2..=3).contains(&cmd.len()) && self.owner.is_none() => {
                let timeout = cmd
                    .get(2)
                    .map(String::as_str)
                    .unwrap_or("10000")
                    .parse::<u64>()?
                    .min(30_000);
                let deadline = Instant::now() + Duration::from_millis(timeout);
                let expression = format!(
                    "document.body.innerText.includes({})",
                    serde_json::to_string(&cmd[1])?
                );
                loop {
                    let value = session.browser()?.call(
                        "Runtime.evaluate",
                        json!({"expression":expression,"returnByValue":true}),
                    )?;
                    if value["result"]["value"] == true {
                        return evidence::check(id, session, &cmd[1]);
                    }
                    if Instant::now() >= deadline {
                        let screenshot = evidence::snapshot(id, session)?;
                        let result = json!({"expected_text":cmd[1],"found":false,"screenshot":screenshot,"time":evidence::now()});
                        let mut report = evidence::report(id)?;
                        report["checks"]
                            .as_array_mut()
                            .ok_or("invalid report")?
                            .push(result.clone());
                        evidence::save_report(id, &report)?;
                        evidence::log(id, "wait text timed out")?;
                        return Ok(result);
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            "snapshot" => {
                let name = evidence::snapshot(id, session)?;
                evidence::log(id, "snapshot")?;
                return Ok(json!({"name":name}));
            }
            "report" if cmd.len() == 1 => return evidence::report(id),
            "events" => return Ok(json!(evidence::events(id)?)),
            "accessibility" => {
                let mut tree = session
                    .browser()?
                    .call("Accessibility.getFullAXTree", json!({}))?;
                if let Some(nodes) = tree["nodes"].as_array_mut() {
                    nodes.truncate(512);
                }
                if serde_json::to_vec(&tree)?.len() > 256 * 1024 {
                    return Err("accessibility tree exceeds 256 KiB".into());
                }
                return Ok(tree);
            }
            "console" => {
                let value = session.browser()?.call(
                    "Runtime.evaluate",
                    json!({"expression":"JSON.stringify(window.__appboxConsole || [])","returnByValue":true}),
                )?;
                let text = value["result"]["value"].as_str().unwrap_or("[]");
                let entries: Value = serde_json::from_str(text).unwrap_or_else(|_| json!([]));
                return Ok(entries);
            }
            _ => {
                if self.owner.is_some() && !mine || user.is_some() && !mine {
                    return Err("control required".into());
                }
                let result = if user.is_some() {
                    remote_input(
                        session,
                        op,
                        &serde_json::from_str(cmd.get(1).ok_or("missing payload")?)?,
                    )?
                } else {
                    session.perform(cmd)?
                };
                let who = user
                    .and_then(|s| s.strip_prefix("member:"))
                    .and_then(|s| s.split_once('/'))
                    .map(|p| p.0);
                evidence::log(
                    id,
                    &who.map_or_else(|| op.to_string(), |name| format!("{name} · {op}")),
                )?;
                return Ok(result);
            }
        }
        let who = user
            .and_then(|s| s.strip_prefix("member:"))
            .and_then(|s| s.split_once('/'))
            .map(|p| p.0);
        evidence::log(
            id,
            &who.map_or_else(|| op.to_string(), |name| format!("{name} · {op}")),
        )?;
        Ok(Value::Null)
    }
}

fn frame_hash(frame: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    frame.hash(&mut hasher);
    hasher.finish()
}

fn remote_input(session: &mut Session, op: &str, data: &Value) -> Result<Value> {
    match session {
        Session::Web(browser) => web_input(browser, op, data),
        Session::Native(desktop) => {
            desktop.remote_input(op, data)?;
            Ok(Value::Null)
        }
        Session::Android(device) => {
            android_input(device, op, data)?;
            Ok(Value::Null)
        }
    }
}

fn android_input(device: &crate::platform::AndroidSession, op: &str, data: &Value) -> Result<()> {
    match op {
        "key" => return device.key(data["key"].as_str().ok_or("expected key")?),
        "type" => return device.type_text(data["text"].as_str().ok_or("expected text")?),
        "click" | "drag" | "scroll" => (),
        _ => return Err("unsupported Android input".into()),
    }
    let (width, height) = device.dimensions()?;
    let coordinate = |axis: &str, extent: u32| {
        data[axis]
            .as_f64()
            .filter(|value| (0.0..=1.0).contains(value))
            .map(|value| (value * f64::from(extent.saturating_sub(1))).round() as u32)
            .ok_or("bad coordinate")
    };
    let x = coordinate("x", width)?;
    let y = coordinate("y", height)?;
    match op {
        "click" => device.click(x, y),
        "drag" => device.drag(
            x,
            y,
            coordinate("toX", width)?,
            coordinate("toY", height)?,
            300,
        ),
        "scroll" => {
            let delta = data["dy"].as_f64().ok_or("bad scroll")?;
            if delta == 0.0 || height <= 1 {
                return Ok(());
            }
            let distance = (delta.abs() / 1200.0).clamp(0.1, 0.6);
            let max_y = i64::from(height - 1);
            let distance = (distance * max_y as f64).round() as i64;
            let y = i64::from(y);
            let (start, finish) = if delta > 0.0 {
                let start = y.max(distance);
                (start, start - distance)
            } else {
                let start = y.min(max_y - distance);
                (start, start + distance)
            };
            device.drag(x, start as u32, x, finish as u32, 250)
        }
        _ => unreachable!("Android input validated before coordinate lookup"),
    }
}

pub(crate) fn web_input(browser: &mut Browser, op: &str, data: &Value) -> Result<Value> {
    if op == "type" {
        let text = data["text"].as_str().ok_or("expected text")?;
        return browser.call("Input.insertText", json!({"text":text}));
    }
    if op == "key" {
        let key = data["key"].as_str().ok_or("expected key")?;
        crate::local::dispatch_browser_key(browser, key)?;
        return Ok(Value::Null);
    }
    let metrics = browser.call("Page.getLayoutMetrics", json!({}))?;
    let coord = |name: &str, axis: &str| -> Result<f64> {
        let value = data[name]
            .as_f64()
            .filter(|v| (0.0..=1.0).contains(v))
            .ok_or("bad coordinate")?;
        Ok(value
            * metrics["cssVisualViewport"][axis]
                .as_f64()
                .ok_or("viewport unavailable")?)
    };
    let x = coord("x", "clientWidth")?;
    let y = coord("y", "clientHeight")?;
    if op == "touch" {
        let phase = data["phase"].as_str().ok_or("expected touch phase")?;
        if !matches!(
            phase,
            "touchStart" | "touchMove" | "touchEnd" | "touchCancel"
        ) {
            return Err("unsupported touch phase".into());
        }
        let points = if matches!(phase, "touchEnd" | "touchCancel") {
            json!([])
        } else {
            json!([{"x":x,"y":y,"radiusX":1,"radiusY":1,"force":1,"id":0}])
        };
        return browser.touch(phase, points);
    }
    if op == "scroll" {
        return browser.call("Input.dispatchMouseEvent",json!({"type":"mouseWheel","x":x,"y":y,"deltaX":0,"deltaY":data["dy"].as_f64().ok_or("bad scroll")?}));
    }
    let (end_x, end_y) = match op {
        "click" => (x, y),
        "drag" => (coord("toX", "clientWidth")?, coord("toY", "clientHeight")?),
        _ => return Err("unknown input".into()),
    };
    browser.call(
        "Input.dispatchMouseEvent",
        json!({"type":"mousePressed","x":x,"y":y,"button":"left","clickCount":1}),
    )?;
    let movement = if op == "drag" {
        browser.call(
            "Input.dispatchMouseEvent",
            json!({"type":"mouseMoved","x":end_x,"y":end_y,"buttons":1}),
        )
    } else {
        Ok(Value::Null)
    };
    browser.call(
        "Input.dispatchMouseEvent",
        json!({"type":"mouseReleased","x":end_x,"y":end_y,"button":"left","clickCount":1}),
    )?;
    movement
}
