mod android_recording;
mod browser;
mod control;
mod doctor;
mod evidence;
mod exchange;
mod local;
mod mcp;
mod native;
mod platform;
mod projects;
mod queue;
mod realtime;
mod remote;
mod runtime;
mod server;
mod storage;
mod team;

fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if matches!(
        args.first().map(String::as_str),
        None | Some("-h" | "--help")
    ) {
        println!(
            "appbox start PROJECT_ID URL_OR_ABS_STATIC_DIR [PROFILE_NAME]
appbox logs LOCAL_SESSION_ID
appbox takeover LOCAL_SESSION_ID
appbox list
appbox screenshot SESSION_ID OUTPUT
appbox click SESSION_ID X Y
appbox type SESSION_ID TEXT
appbox stop SESSION_ID
appbox docker start PROJECT_ID ABS_STATIC_DIR [PROFILE_NAME]
appbox docker list
appbox check LOCAL_SESSION_ID EXPECTED_TEXT
appbox wait LOCAL_SESSION_ID EXPECTED_TEXT [TIMEOUT_MS]
appbox accessibility LOCAL_SESSION_ID
appbox report LOCAL_SESSION_ID
appbox record|finish|snapshot|events LOCAL_SESSION_ID
appbox storage | clean [--apply]
appbox doctor [--experience] [--recording]
appbox project list | detect TARGET | save NAME TARGET | start NAME
appbox project save-native NAME --run-dir PATH --run-json JSON_ARGV
appbox project start-native NAME
appbox project save-android NAME --avd AVD --apk PATH --package PACKAGE
appbox project start-android NAME
appbox profile create|import|import-bookmarks|import-preferences|export ...
appbox remote --help
appbox team --help
appbox mcp
appbox platform --help
appbox serve [127.0.0.1:8790]"
        );
        return std::process::ExitCode::SUCCESS;
    }
    let result = match args[0].as_str() {
        "project" | "profile" => projects::run(&args),
        "remote" => remote::run(&args),
        "team" => team::run(&args),
        "mcp" => mcp::run(),
        "serve" => server::run(&args),
        "platform" => platform::run(&args),
        "clean" | "storage" => storage::run(&args),
        "exchange" => exchange::run(&args[1..]),
        "doctor" => doctor::run(&args[1..]),
        "docker" => runtime::run(&args[1..]).map_err(Into::into),
        "worker" => local::worker(&args[1..]),
        "project-supervisor" => local::project_supervisor(&args[1..]),
        "start" | "takeover" | "list" | "logs" => local::run(&args),
        _ if args.get(1).is_some_and(|s| s.starts_with("local-")) => local::run(&args),
        _ => runtime::run(&args).map_err(Into::into),
    };
    if let Err(e) = result {
        eprintln!("appbox: {e}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
