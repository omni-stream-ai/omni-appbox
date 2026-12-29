use crate::{
    local::{self, Result},
    runtime::{canonical_static_dir, validate_name},
};
use serde_json::{Map, Value, json};
use std::{
    collections::HashSet,
    env,
    io::{self, BufRead, Write},
    path::Path,
};

const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const TOOLS: &[(&str, &str)] = &[
    (
        "start",
        "Start a session for the configured AppBox project.",
    ),
    ("screenshot", "Capture a PNG of the session viewport."),
    ("click", "Click at viewport coordinates."),
    ("drag", "Drag between viewport coordinates."),
    (
        "key",
        "Send a supported keyboard key to the focused window.",
    ),
    (
        "touch",
        "Send a touch phase at normalized viewport coordinates.",
    ),
    ("type", "Insert text into the focused element."),
    (
        "stop",
        "Stop the session and finalize any active recording.",
    ),
    ("info", "Get session and control status."),
    (
        "logs",
        "Read the bounded output from the configured project process.",
    ),
    (
        "check",
        "Check visible page text, save a screenshot and append a result to the session report.",
    ),
    (
        "wait_text",
        "Wait up to 30 seconds for page text, then save a screenshot and report the result.",
    ),
    ("events", "Get recent session events."),
    ("report", "Read the current JSON acceptance report."),
    (
        "console",
        "Read bounded browser console errors and warnings.",
    ),
    (
        "accessibility",
        "Read a bounded Chrome accessibility tree for agent verification.",
    ),
    ("record", "Start recording the session viewport."),
    ("finish", "Finish the active recording."),
    (
        "snapshot",
        "Save a PNG as session evidence and return its file name.",
    ),
];

struct Project {
    name: String,
    target: String,
    profile: String,
    runtime: Runtime,
}

#[derive(PartialEq, Eq)]
enum Runtime {
    Browser,
    Native,
    Android,
}

impl Project {
    fn from_env() -> Result<Self> {
        let name = env::var("APPBOX_MCP_PROJECT")
            .map_err(|error| format!("APPBOX_MCP_PROJECT: {error}"))?;
        let target = match env::var("APPBOX_MCP_TARGET") {
            Ok(target) => target,
            Err(env::VarError::NotPresent) => String::new(),
            Err(error) => return Err(format!("APPBOX_MCP_TARGET: {error}").into()),
        };
        let profile = match env::var("APPBOX_MCP_PROFILE") {
            Ok(profile) => profile,
            Err(env::VarError::NotPresent) => String::new(),
            Err(error) => return Err(format!("APPBOX_MCP_PROFILE: {error}").into()),
        };
        let runtime = env::var("APPBOX_MCP_RUNTIME");
        match runtime.as_deref() {
            Ok("native" | "android") => {
                if !target.is_empty() || !profile.is_empty() {
                    return Err("Native and Android MCP projects use saved configuration and omit APPBOX_MCP_TARGET and APPBOX_MCP_PROFILE".into());
                }
                validate_name("project", &name)?;
                Ok(Self {
                    name,
                    target,
                    profile,
                    runtime: if runtime.as_deref() == Ok("native") {
                        Runtime::Native
                    } else {
                        Runtime::Android
                    },
                })
            }
            Ok("browser") | Err(env::VarError::NotPresent) => Self::new(name, &target, profile),
            _ => Err("APPBOX_MCP_RUNTIME must be browser, native, or android".into()),
        }
    }

    fn new(name: String, target: &str, profile: String) -> Result<Self> {
        validate_name("project", &name)?;
        if !profile.is_empty() {
            validate_name("profile", &profile)?;
            if crate::projects::is_personal_profile(&name, &profile)? {
                return Err("personal Profiles cannot be used by AppBox MCP".into());
            }
        }
        let target = if target.is_empty() {
            String::new()
        } else if target.starts_with("http://") || target.starts_with("https://") {
            let url = url::Url::parse(target)?;
            if !url.username().is_empty() || url.password().is_some() {
                return Err("credentials in APPBOX_MCP_TARGET are unsupported".into());
            }
            url.to_string()
        } else {
            canonical_static_dir(Path::new(target))?
                .into_os_string()
                .into_string()
                .map_err(|_| "APPBOX_MCP_TARGET must resolve to a UTF-8 path")?
        };
        Ok(Self {
            name,
            target,
            profile,
            runtime: Runtime::Browser,
        })
    }
}

type StartSession = fn(&str, &str, &str, &str) -> Result<String>;
type Request = fn(&str, &[String]) -> Result<Value>;

struct Server {
    project: Project,
    owned: HashSet<String>,
    start_session: StartSession,
    request: Request,
}

pub fn run() -> Result<()> {
    let mut server = Server {
        project: Project::from_env()?,
        owned: HashSet::new(),
        start_session: |project, target, profile, mode| {
            local::start_configured_session(
                project,
                target,
                profile,
                mode,
                None,
                None,
                local::SessionLifetime::Mcp(std::process::id()),
            )
        },
        request: local::request,
    };
    let result = serve(&mut server, io::stdin().lock(), io::stdout().lock());
    for id in server.owned {
        if (server.request)(&id, &["stop".into()]).is_err() {
            eprintln!("appbox mcp: could not stop {id}");
        }
    }
    result
}

fn serve(server: &mut Server, mut input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut line = Vec::new();
    while input.read_until(b'\n', &mut line)? != 0 {
        if let Some(response) = server.handle(&line) {
            serde_json::to_writer(&mut output, &response)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
        line.clear();
    }
    Ok(())
}

impl Server {
    fn handle(&mut self, line: &[u8]) -> Option<Value> {
        let message: Value = match serde_json::from_slice(line) {
            Ok(message) => message,
            Err(_) => return Some(rpc_error(&Value::Null, -32700, "Parse error")),
        };
        let id = message.get("id");
        if message["jsonrpc"] != "2.0"
            || !message["method"].is_string()
            || id.is_some_and(|id| !(id.is_null() || id.is_string() || id.is_number()))
        {
            return Some(rpc_error(&Value::Null, -32600, "Invalid request"));
        }

        // Clients send notifications/initialized without a request ID.
        let id = id?;
        let params = &message["params"];
        if message.get("params").is_some() && !params.is_object() {
            return Some(rpc_error(id, -32602, "Expected an object for params"));
        }
        let result = match message["method"].as_str().unwrap() {
            "initialize" => {
                let Some(requested) = params["protocolVersion"].as_str() else {
                    return Some(rpc_error(id, -32602, "Expected a protocolVersion string"));
                };
                let version = if PROTOCOL_VERSIONS.contains(&requested) {
                    requested
                } else {
                    PROTOCOL_VERSIONS[0]
                };
                json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "appbox", "version": env!("CARGO_PKG_VERSION")}
                })
            }
            "ping" => json!({}),
            "tools/list" => {
                let mut tools: Vec<Value> = TOOLS
                    .iter()
                    .filter(|(op, _)| self.tool_allowed(op))
                    .map(tool_spec)
                    .collect();
                for tool in &mut tools {
                    match (&self.project.runtime, tool["name"].as_str()) {
                        (Runtime::Native, Some("appbox_start")) => {
                            tool["inputSchema"]["properties"]["mode"] = json!({
                                "type":"string","enum":["desktop","realtime"],"default":"desktop"
                            });
                        }
                        (Runtime::Android, Some("appbox_start")) => {
                            tool["inputSchema"]["properties"]["mode"] = json!({
                                "type":"string","enum":["desktop","realtime"],"default":"desktop"
                            });
                        }
                        _ => (),
                    }
                }
                json!({"tools":tools})
            }
            "tools/call" => {
                let Some(name) = params["name"].as_str() else {
                    return Some(rpc_error(id, -32602, "Expected a tool name"));
                };
                let op = name.strip_prefix("appbox_").unwrap_or_default();
                if !self.tool_allowed(op) {
                    return Some(rpc_error(id, -32602, "Unknown tool"));
                }
                let empty = Map::new();
                let args = match params.get("arguments") {
                    None => &empty,
                    Some(Value::Object(args)) => args,
                    _ => return Some(rpc_error(id, -32602, "Expected an arguments object")),
                };
                match self.call(op, args) {
                    Ok(result) => result,
                    Err(error) => json!({
                        "content": [{"type": "text", "text": error.to_string()}],
                        "isError": true
                    }),
                }
            }
            _ => return Some(rpc_error(id, -32601, "Method not found")),
        };
        Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }

    fn call(&mut self, op: &str, args: &Map<String, Value>) -> Result<Value> {
        if self.project.runtime == Runtime::Android && op == "start" {
            let mode = match args.get("mode") {
                None => "desktop",
                Some(Value::String(mode)) if matches!(mode.as_str(), "desktop" | "realtime") => {
                    mode.as_str()
                }
                _ => return Err("Android mode must be desktop or realtime".into()),
            };
            if args.keys().any(|key| key != "mode") {
                return Err("Unexpected tool argument".into());
            }
            let id = crate::projects::start_android_desktop_with_mode(
                &self.project.name,
                local::SessionLifetime::Mcp(std::process::id()),
                mode,
            )?;
            self.owned.insert(id.clone());
            return Ok(text_result(json!({"session_id": id})));
        }
        let (properties, _) = tool_parameters(op);
        if args.keys().any(|key| !properties.contains_key(key)) {
            return Err("Unexpected tool argument".into());
        }
        if op == "start" {
            let mode = match args.get("mode") {
                None if self.project.runtime == Runtime::Native => "desktop",
                None => "headless",
                Some(Value::String(mode))
                    if matches!(mode.as_str(), "headless" | "desktop" | "realtime") =>
                {
                    mode
                }
                _ => return Err("mode must be headless, desktop, or realtime".into()),
            };
            let project = &self.project;
            let result = if project.runtime == Runtime::Native {
                if !matches!(mode, "desktop" | "realtime") {
                    return Err("Native AppBox projects require desktop or realtime mode".into());
                }
                crate::projects::start_native_project_with_mode(
                    &project.name,
                    None,
                    local::SessionLifetime::Mcp(std::process::id()),
                    mode,
                )
            } else {
                (self.start_session)(&project.name, &project.target, &project.profile, mode)
            };
            let id = result.map_err(|_| "Could not start the configured AppBox project")?;
            self.owned.insert(id.clone());
            return Ok(text_result(json!({"session_id": id})));
        }

        let id = args
            .get("session_id")
            .and_then(Value::as_str)
            .ok_or("Expected a session_id string")?;
        if !self.owned.contains(id) {
            return Err("Session is outside this AppBox MCP process".into());
        }

        let mut command = vec![op.into()];
        match op {
            "click" => command.extend([coordinate(args, "x")?, coordinate(args, "y")?]),
            "drag" => command.extend([
                coordinate(args, "x")?,
                coordinate(args, "y")?,
                coordinate(args, "to_x")?,
                coordinate(args, "to_y")?,
            ]),
            "key" => command.push(
                args.get("key")
                    .and_then(Value::as_str)
                    .ok_or("Expected a key string")?
                    .into(),
            ),
            "touch" => {
                let x = args
                    .get("x")
                    .and_then(Value::as_f64)
                    .filter(|value| (0.0..=1.0).contains(value))
                    .ok_or("x must be a number from 0 to 1")?;
                let y = args
                    .get("y")
                    .and_then(Value::as_f64)
                    .filter(|value| (0.0..=1.0).contains(value))
                    .ok_or("y must be a number from 0 to 1")?;
                let phase = args
                    .get("phase")
                    .and_then(Value::as_str)
                    .filter(|phase| {
                        matches!(
                            *phase,
                            "touchStart" | "touchMove" | "touchEnd" | "touchCancel"
                        )
                    })
                    .ok_or("invalid touch phase")?;
                command.push(json!({"x":x,"y":y,"phase":phase}).to_string());
            }
            "check" | "type" => command.push(
                args.get("text")
                    .and_then(Value::as_str)
                    .ok_or("Expected a text string")?
                    .into(),
            ),
            "wait_text" => {
                command.push(
                    args.get("text")
                        .and_then(Value::as_str)
                        .ok_or("Expected a text string")?
                        .into(),
                );
                command.push(
                    args.get("timeout_ms")
                        .and_then(Value::as_u64)
                        .unwrap_or(10_000)
                        .min(30_000)
                        .to_string(),
                );
                command[0] = "wait".into();
            }
            _ => {}
        }
        let mut result = (self.request)(id, &command)
            .map_err(|_| format!("AppBox could not complete {op} for this session"))?;
        match op {
            "screenshot" => {
                let Value::String(data) = result else {
                    return Err("AppBox returned no screenshot".into());
                };
                return Ok(
                    json!({"content": [{"type": "image", "mimeType": "image/png", "data": data}]}),
                );
            }
            "stop" => {
                self.owned.remove(id);
            }
            "info" => {
                result
                    .as_object_mut()
                    .ok_or("AppBox returned invalid session info")?
                    .remove("target");
            }
            _ => {}
        }
        if result.is_null() {
            result = json!({"ok": true});
        }
        Ok(text_result(result))
    }

    fn tool_allowed(&self, op: &str) -> bool {
        if self.project.runtime == Runtime::Android {
            return matches!(
                op,
                "start"
                    | "screenshot"
                    | "click"
                    | "drag"
                    | "key"
                    | "type"
                    | "record"
                    | "finish"
                    | "stop"
            );
        }
        TOOLS.iter().any(|(name, _)| {
            *name == op
                && match self.project.runtime {
                    Runtime::Browser => true,
                    Runtime::Native => {
                        !matches!(*name, "check" | "wait_text" | "console" | "accessibility")
                    }
                    Runtime::Android => matches!(
                        *name,
                        "start"
                            | "screenshot"
                            | "click"
                            | "drag"
                            | "key"
                            | "type"
                            | "record"
                            | "finish"
                            | "stop"
                    ),
                }
        })
    }
}

fn coordinate(args: &Map<String, Value>, name: &str) -> Result<String> {
    args.get(name)
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .map(|value| value.to_string())
        .ok_or_else(|| format!("{name} must be an integer from 0 to {}", u32::MAX).into())
}

fn text_result(result: Value) -> Value {
    json!({"content": [{"type": "text", "text": result.to_string()}]})
}

fn rpc_error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn tool_parameters(op: &str) -> (Map<String, Value>, Vec<&'static str>) {
    let mut properties = Map::new();
    if op == "start" {
        properties.insert(
            "mode".into(),
            json!({"type": "string", "enum": ["headless", "desktop", "realtime"], "default": "headless"}),
        );
        return (properties, vec![]);
    }

    properties.insert("session_id".into(), json!({"type": "string"}));
    let mut required = vec!["session_id"];
    match op {
        "click" => {
            for axis in ["x", "y"] {
                properties.insert(
                    axis.into(),
                    json!({"type": "integer", "minimum": 0, "maximum": u32::MAX}),
                );
                required.push(axis);
            }
        }
        "drag" => {
            for axis in ["x", "y", "to_x", "to_y"] {
                properties.insert(
                    axis.into(),
                    json!({"type": "integer", "minimum": 0, "maximum": u32::MAX}),
                );
                required.push(axis);
            }
        }
        "touch" => {
            for axis in ["x", "y"] {
                properties.insert(
                    axis.into(),
                    json!({"type": "number", "minimum": 0, "maximum": 1}),
                );
                required.push(axis);
            }
            properties.insert(
                "phase".into(),
                json!({"type":"string","enum":["touchStart","touchMove","touchEnd","touchCancel"]}),
            );
            required.push("phase");
        }
        "key" => {
            properties.insert("key".into(), json!({"type":"string"}));
            required.push("key");
        }
        "check" | "type" | "wait_text" => {
            properties.insert("text".into(), json!({"type": "string"}));
            required.push("text");
            if op == "wait_text" {
                properties.insert(
                    "timeout_ms".into(),
                    json!({"type":"integer","minimum":0,"maximum":30000,"default":10000}),
                );
            }
        }
        _ => {}
    }
    (properties, required)
}

fn tool_spec(&(op, description): &(&str, &str)) -> Value {
    let (properties, required) = tool_parameters(op);
    json!({
        "name": format!("appbox_{op}"),
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "local-owned";
    const TARGET: &str = "https://app.example.test/demo";

    fn server() -> Server {
        Server {
            project: Project::new("demo".into(), TARGET, "qa".into()).unwrap(),
            owned: HashSet::new(),
            start_session: |project, target, profile, mode| {
                assert_eq!((project, target, profile), ("demo", TARGET, "qa"));
                assert_eq!(mode, "headless");
                Ok(SESSION.into())
            },
            request: |id, command| {
                assert_eq!(id, SESSION);
                match command[0].as_str() {
                    "screenshot" => Ok(json!("iVBORw0KGgo=")),
                    "info" => Ok(json!({"target": TARGET, "project": "demo"})),
                    "events" => Ok(json!([{"action": "start"}])),
                    "logs" => Ok(json!("project log")),
                    "accessibility" => Ok(json!({"nodes": []})),
                    "report" => Ok(json!({"id": SESSION, "checks": []})),
                    "console" => Ok(json!([])),
                    "snapshot" => Ok(json!({"name": "snapshot.png"})),
                    "click" => {
                        assert_eq!(command, ["click", "0", "4294967295"]);
                        Ok(Value::Null)
                    }
                    "drag" => {
                        assert_eq!(command, ["drag", "1", "2", "30", "40"]);
                        Ok(Value::Null)
                    }
                    "key" => {
                        assert_eq!(command, ["key", "Enter"]);
                        Ok(Value::Null)
                    }
                    "touch" => {
                        assert_eq!(
                            command,
                            ["touch", r#"{"phase":"touchStart","x":0.5,"y":0.25}"#]
                        );
                        Ok(Value::Null)
                    }
                    "type" => {
                        assert_eq!(command, ["type", "a\n雪"]);
                        Ok(Value::Null)
                    }
                    "wait" => {
                        assert_eq!(command, ["wait", "ready", "100"]);
                        Ok(json!({"found":true,"screenshot":"ready.png"}))
                    }
                    "record" | "finish" | "stop" => Ok(Value::Null),
                    _ => panic!("unexpected command: {command:?}"),
                }
            },
        }
    }

    fn call(server: &mut Server, name: &str, arguments: Value) -> Value {
        let message = json!({
            "jsonrpc": "2.0", "id": "test", "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        });
        let response = server
            .handle(&serde_json::to_vec(&message).unwrap())
            .unwrap();
        assert_eq!(response["id"], "test");
        response
    }

    #[test]
    fn stdio_responds_one_line_per_request_and_recovers_after_parse_errors() {
        let mut server = server();
        let input = br#"{"jsonrpc":"2.0","method":"initialize","id":1,"params":{"protocolVersion":"2024-11-05"}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{
{"jsonrpc":"2.0","method":"ping","id":"p"}
{"jsonrpc":"2.0","method":"tools/list","id":3}
{"jsonrpc":"2.0","method":"missing","id":null}
"#;
        let mut output = Vec::new();
        serve(&mut server, &input[..], &mut output).unwrap();
        let responses: Vec<Value> = output
            .lines()
            .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
            .collect();
        assert_eq!(responses.len(), 5);
        assert_eq!(responses[0]["id"], 1);
        assert_eq!(responses[0]["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(responses[1]["error"]["code"], -32700);
        assert_eq!(
            responses[2],
            json!({"jsonrpc": "2.0", "id": "p", "result": {}})
        );
        let tools = responses[3]["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), TOOLS.len());
        let start = tools
            .iter()
            .find(|tool| tool["name"] == "appbox_start")
            .unwrap();
        assert_eq!(
            start["inputSchema"]["properties"]["mode"]["default"],
            "headless"
        );
        assert_eq!(start["inputSchema"]["additionalProperties"], false);
        assert_eq!(responses[4]["error"]["code"], -32601);
    }

    #[test]
    fn only_sessions_started_by_this_server_can_be_used() {
        let mut server = server();
        let args = json!({"session_id": SESSION});
        assert_eq!(
            call(&mut server, "appbox_info", args.clone())["result"]["isError"],
            true
        );
        assert_eq!(
            call(&mut server, "appbox_start", json!({"target": TARGET}))["result"]["isError"],
            true
        );
        assert_eq!(
            call(&mut server, "appbox_start", json!({}))["result"]["content"][0]["text"],
            json!({"session_id": SESSION}).to_string()
        );
        assert_eq!(
            call(&mut self::server(), "appbox_stop", args.clone())["result"]["isError"],
            true
        );
        let info = call(&mut server, "appbox_info", args.clone());
        assert_eq!(
            info["result"]["content"][0]["text"],
            r#"{"project":"demo"}"#
        );
        assert_eq!(
            call(&mut server, "appbox_stop", args.clone())["result"]["content"][0]["text"],
            r#"{"ok":true}"#
        );
        assert_eq!(
            call(&mut server, "appbox_info", args)["result"]["isError"],
            true
        );
    }

    #[test]
    fn logs_are_available_only_for_owned_sessions() {
        let mut server = server();
        assert_eq!(
            call(&mut server, "appbox_logs", json!({"session_id": SESSION}))["result"]["isError"],
            true
        );
        call(&mut server, "appbox_start", json!({}));
        assert_eq!(
            call(&mut server, "appbox_logs", json!({"session_id": SESSION}))["result"]["content"]
                [0]["text"],
            r#""project log""#
        );
    }

    #[test]
    fn accessibility_is_available_only_for_owned_sessions() {
        let mut server = server();
        let args = json!({"session_id": SESSION});
        assert_eq!(
            call(&mut server, "appbox_accessibility", args.clone())["result"]["isError"],
            true
        );
        call(&mut server, "appbox_start", json!({}));
        let result = call(&mut server, "appbox_accessibility", args);
        assert_eq!(result["result"]["content"][0]["text"], r#"{"nodes":[]}"#);
    }

    #[test]
    fn browser_tools_preserve_typed_arguments_and_return_mcp_content() {
        let mut server = server();
        server.owned.insert(SESSION.into());
        let args = json!({"session_id": SESSION});
        let screenshot = call(&mut server, "appbox_screenshot", args.clone());
        assert_eq!(
            screenshot["result"]["content"],
            json!([{
                "type": "image", "mimeType": "image/png", "data": "iVBORw0KGgo="
            }])
        );
        for (op, arguments, expected) in [
            (
                "click",
                json!({"session_id": SESSION, "x": 0, "y": u32::MAX}),
                json!({"ok":true}),
            ),
            (
                "drag",
                json!({"session_id": SESSION, "x": 1, "y": 2, "to_x": 30, "to_y": 40}),
                json!({"ok":true}),
            ),
            (
                "type",
                json!({"session_id": SESSION, "text": "a\n雪"}),
                json!({"ok":true}),
            ),
            (
                "wait_text",
                json!({"session_id": SESSION, "text": "ready", "timeout_ms": 100}),
                json!({"found":true,"screenshot":"ready.png"}),
            ),
            (
                "key",
                json!({"session_id": SESSION, "key": "Enter"}),
                json!({"ok":true}),
            ),
            (
                "touch",
                json!({"session_id": SESSION, "x": 0.5, "y": 0.25, "phase": "touchStart"}),
                json!({"ok":true}),
            ),
            ("events", args.clone(), json!([{"action": "start"}])),
            ("report", args.clone(), json!({"id": SESSION, "checks": []})),
            ("record", args.clone(), json!({"ok":true})),
            ("finish", args.clone(), json!({"ok":true})),
            ("snapshot", args, json!({"name": "snapshot.png"})),
        ] {
            let response = call(&mut server, &format!("appbox_{op}"), arguments);
            assert_eq!(
                response["result"]["content"][0]["text"],
                expected.to_string()
            );
        }
        for bad_x in [
            json!(-1),
            json!(1.5),
            json!("0"),
            json!(u64::from(u32::MAX) + 1),
        ] {
            let response = call(
                &mut server,
                "appbox_click",
                json!({"session_id": SESSION, "x": bad_x, "y": 0}),
            );
            assert_eq!(response["result"]["isError"], true);
        }
    }

    #[test]
    fn desktop_is_forwarded_and_invalid_modes_are_rejected() {
        let mut server = server();
        server.start_session = |_, _, _, mode| {
            assert!(matches!(mode, "desktop" | "realtime"));
            Ok(SESSION.into())
        };
        let invalid = call(&mut server, "appbox_start", json!({"mode": "hidden"}));
        assert_eq!(invalid["result"]["isError"], true);
        assert!(server.owned.is_empty());
        call(&mut server, "appbox_start", json!({"mode": "desktop"}));
        assert!(server.owned.contains(SESSION));
        call(&mut server, "appbox_start", json!({"mode": "realtime"}));
    }

    #[test]
    fn configured_targets_must_be_absolute_directories_or_credential_free_web_urls() {
        let path = std::env::current_dir().unwrap();
        let project = Project::new("demo".into(), path.to_str().unwrap(), String::new()).unwrap();
        assert_eq!(Path::new(&project.target), path.canonicalize().unwrap());
        for target in [
            "./dist",
            "file:///tmp",
            "https://user:secret@app.example.test",
        ] {
            assert!(Project::new("demo".into(), target, String::new()).is_err());
        }
    }
}
