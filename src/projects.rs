use crate::local::{self, Result, SessionLifetime, SessionProfile};
use crate::runtime::validate_name;
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const DEFAULT_LANGUAGE: &str = "en-US";
const DEFAULT_THEME: &str = "system";
const MAX_BOOKMARKS: usize = 1000;

#[derive(Clone)]
struct Bookmark {
    name: String,
    url: String,
}

#[derive(Clone)]
struct ProfileSettings {
    language: String,
    theme: String,
    bookmarks: Vec<Bookmark>,
}

struct ProjectConfig {
    name: String,
    target: String,
    profile: Option<String>,
    run: Option<ProjectRun>,
}

#[derive(Clone)]
pub(crate) struct ProjectRun {
    pub cwd: PathBuf,
    pub argv: Vec<String>,
}

pub(crate) struct AndroidProject {
    pub avd: String,
    pub apk: PathBuf,
    pub package: String,
}

enum ProfileScope<'a> {
    Personal { project: &'a str, profile: &'a str },
    Template { name: &'a str },
}

pub fn run(args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("project") => run_project(&args[1..]),
        Some("profile") => run_profile(&args[1..]),
        _ => Err(usage().into()),
    }
}

fn usage() -> &'static str {
    "usage: appbox project list [--templates] | project save NAME TARGET [--template] [--profile NAME] [--run-dir PATH --run-json JSON_ARGV] | project save-native NAME --run-dir PATH --run-json JSON_ARGV | project start-native NAME [--viewport PRESET] | project save-android NAME --avd AVD --apk PATH --package PACKAGE | project start-android NAME | project detect TARGET | project start NAME [--template] [--profile NAME | --profile-template NAME] [--mode headless|desktop] | profile create personal PROJECT NAME [--template NAME] | profile create template NAME | profile import personal PROJECT NAME INPUT | profile import-bookmarks personal PROJECT NAME CHROME_BOOKMARKS | profile import-preferences personal PROJECT NAME CHROME_PREFERENCES | profile import template NAME INPUT | profile export personal PROJECT NAME OUTPUT | profile export template NAME OUTPUT"
}

fn run_project(args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("list") => project_list(&args[1..]),
        Some("save") => project_save(&args[1..]),
        Some("save-native") => project_save_native(&args[1..]),
        Some("start-native") => project_start_native(&args[1..]),
        Some("save-android") => project_save_android(&args[1..]),
        Some("start-android") => project_start_android(&args[1..]),
        Some("detect") => project_detect(&args[1..]),
        Some("start") => project_start(&args[1..]),
        _ => Err(usage().into()),
    }
}

fn project_list(args: &[String]) -> Result<()> {
    let templates = match args {
        [] => false,
        [flag] if flag == "--templates" => true,
        _ => return Err(usage().into()),
    };
    let directory = config_dir(templates)?;
    fs::create_dir_all(&directory)?;
    let mut names = Vec::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
            && let Some(name) = path.file_stem().and_then(|name| name.to_str())
        {
            names.push(name.to_owned());
        }
    }
    names.sort();
    for name in names {
        println!("{name}");
    }
    Ok(())
}

fn project_save(args: &[String]) -> Result<()> {
    if args.len() < 2 {
        return Err(usage().into());
    }
    let name = &args[0];
    let target = &args[1];
    validate_name("project", name).map_err(other_error)?;
    validate_target(target)?;

    let mut template = false;
    let mut profile = None;
    let mut run_dir = None;
    let mut run_argv = None;
    let mut index = 2;
    while index < args.len() {
        match args[index].as_str() {
            "--template" if !template => template = true,
            "--profile" if profile.is_none() && index + 1 < args.len() => {
                index += 1;
                validate_name("profile", &args[index]).map_err(other_error)?;
                profile = Some(args[index].clone());
            }
            "--run-dir" if run_dir.is_none() && index + 1 < args.len() => {
                index += 1;
                let path = Path::new(&args[index]);
                if !path.is_absolute() {
                    return Err("--run-dir must be an absolute path".into());
                }
                let path = fs::canonicalize(path)?;
                if !path.is_dir() {
                    return Err("--run-dir must name a directory".into());
                }
                run_dir = Some(path);
            }
            "--run-json" if run_argv.is_none() && index + 1 < args.len() => {
                index += 1;
                run_argv = Some(parse_run_argv(&args[index])?);
            }
            _ => return Err(usage().into()),
        }
        index += 1;
    }

    let run = match (run_dir, run_argv) {
        (None, None) => None,
        (Some(cwd), Some(argv)) => {
            validate_run_target(target)?;
            Some(ProjectRun { cwd, argv })
        }
        _ => return Err("--run-dir and --run-json must be provided together".into()),
    };
    let config = ProjectConfig {
        name: name.clone(),
        target: target.clone(),
        profile,
        run,
    };
    write_project_config(&config, template)
}

fn project_detect(args: &[String]) -> Result<()> {
    let [target] = args else {
        return Err(usage().into());
    };
    validate_target(target)?;

    let path = Path::new(target);
    let (name, kind, markers) = if target.starts_with("http://") || target.starts_with("https://") {
        let parsed = url::Url::parse(target)?;
        let host = parsed.host_str().unwrap_or("site");
        (safe_suggested_name(host), "url", Vec::new())
    } else {
        let directory = fs::canonicalize(path)?;
        let mut markers = Vec::new();
        for marker in ["package.json", "Cargo.toml", "pyproject.toml", "index.html"] {
            if directory.join(marker).is_file() {
                markers.push(marker);
            }
        }
        let suggested = directory
            .file_name()
            .and_then(|value| value.to_str())
            .filter(|value| !value.is_empty())
            .unwrap_or("project");
        (safe_suggested_name(suggested), "static", markers)
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "project": name,
            "target": target,
            "kind": kind,
            "markers": markers
        }))?
    );
    Ok(())
}

fn project_start(args: &[String]) -> Result<()> {
    if args.is_empty() {
        return Err(usage().into());
    }
    let name = &args[0];
    validate_name("project", name).map_err(other_error)?;
    let mut template = false;
    let mut profile = SessionProfile::Default;
    let mut mode = "headless";
    let mut mode_set = false;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--template" if !template => template = true,
            "--profile" if matches!(profile, SessionProfile::Default) && index + 1 < args.len() => {
                index += 1;
                profile = SessionProfile::Personal(&args[index]);
            }
            "--profile-template"
                if matches!(profile, SessionProfile::Default) && index + 1 < args.len() =>
            {
                index += 1;
                profile = SessionProfile::Template(&args[index]);
            }
            "--mode" if !mode_set && index + 1 < args.len() => {
                index += 1;
                mode = args[index].as_str();
                if mode != "headless" && mode != "desktop" {
                    return Err("mode must be headless or desktop".into());
                }
                mode_set = true;
            }
            _ => return Err(usage().into()),
        }
        index += 1;
    }

    let config = read_project_config(name, template)?;
    println!(
        "{}",
        start_project_config(&config, profile, mode, None, SessionLifetime::Independent)?
    );
    Ok(())
}

fn project_save_native(args: &[String]) -> Result<()> {
    let (name, cwd, argv) = match args {
        [name, dir, cwd, json, argv] if dir == "--run-dir" && json == "--run-json" => {
            (name, cwd, argv)
        }
        _ => return Err(usage().into()),
    };
    validate_name("project", name)?;
    let run = project_run_from_value(&json!({"cwd":cwd,"argv":parse_run_argv(argv)?}))?;
    let path = native_project_path(&local::root()?, name)?;
    fs::create_dir_all(path.parent().ok_or("missing native project directory")?)?;
    write_json_atomic(&path, &json!({"cwd":run.cwd,"argv":run.argv}))
}

fn project_start_native(args: &[String]) -> Result<()> {
    use crate::browser::ViewportPreset;
    let (name, viewport) = match args {
        [name] => (name, None),
        [name, flag, value] if flag == "--viewport" => (name, Some(ViewportPreset::parse(value)?)),
        _ => return Err(usage().into()),
    };
    println!(
        "{}",
        start_native_project(name, viewport, SessionLifetime::Independent)?
    );
    Ok(())
}

fn native_project_path(root: &Path, name: &str) -> Result<PathBuf> {
    validate_name("project", name)?;
    Ok(root
        .join("projects")
        .join("native")
        .join(format!("{name}.json")))
}

fn read_native_project(root: &Path, name: &str) -> Result<ProjectRun> {
    let path = native_project_path(root, name)?;
    let metadata = fs::symlink_metadata(&path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > 32 * 1024 {
        return Err("native project configuration is invalid".into());
    }
    let bytes = fs::read(path)?;
    project_run_from_value(&serde_json::from_slice(&bytes)?)
}

pub(crate) fn has_native_project(name: &str) -> bool {
    local::root()
        .and_then(|root| read_native_project(&root, name))
        .is_ok()
}

pub(crate) fn start_native_project(
    name: &str,
    viewport: Option<crate::browser::ViewportPreset>,
    lifetime: SessionLifetime,
) -> Result<String> {
    let run = read_native_project(&local::root()?, name)?;
    local::start_native_session(name, &run, viewport, lifetime)
}

fn project_save_android(args: &[String]) -> Result<()> {
    let [name, flags @ ..] = args else {
        return Err(usage().into());
    };
    if flags.len() != 6 {
        return Err(usage().into());
    }
    let mut fields = serde_json::Map::new();
    for pair in flags.as_chunks::<2>().0 {
        let key = match pair[0].as_str() {
            "--avd" => "avd",
            "--apk" => "apk",
            "--package" => "package",
            _ => return Err(usage().into()),
        };
        if fields.insert(key.into(), json!(pair[1])).is_some() {
            return Err(usage().into());
        }
    }
    let path = android_project_path(&local::root()?, name)?;
    let project = android_project_from_value(&Value::Object(fields))?;
    write_android_project(&path, &project)
}

pub(crate) fn save_android_project(name: &str, avd: &str, apk: &str, package: &str) -> Result<()> {
    let path = android_project_path(&local::root()?, name)?;
    let project = android_project_from_value(&json!({
        "avd": avd,
        "apk": apk,
        "package": package,
    }))?;
    write_android_project(&path, &project)
}

fn write_android_project(path: &Path, project: &AndroidProject) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    write_json_atomic(
        path,
        &json!({"avd": project.avd, "apk": project.apk, "package": project.package}),
    )
}

pub(crate) fn android_project(name: &str) -> Result<Value> {
    android_project_at(&local::root()?, name)
}

fn android_project_at(root: &Path, name: &str) -> Result<Value> {
    let path = android_project_path(root, name)?;
    let config = match fs::symlink_metadata(&path) {
        Ok(_) => Some(read_android_project_value(root, name)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    Ok(
        json!({"configured": config.is_some(), "config": config, "avds": crate::platform::available_avds()}),
    )
}

fn project_start_android(args: &[String]) -> Result<()> {
    let [name] = args else {
        return Err(usage().into());
    };
    println!("{}", crate::platform::start_android_project(name, false)?);
    Ok(())
}

fn android_project_path(root: &Path, name: &str) -> Result<PathBuf> {
    validate_name("project", name)?;
    Ok(root.join("projects/android").join(format!("{name}.json")))
}

fn read_android_project(root: &Path, name: &str) -> Result<AndroidProject> {
    android_project_from_value(&read_android_project_value(root, name)?)
}

fn read_android_project_value(root: &Path, name: &str) -> Result<Value> {
    let path = android_project_path(root, name)?;
    let metadata = fs::symlink_metadata(&path)
        .map_err(|error| format!("could not load Android project {name}: {error}"))?;
    if !metadata.is_file() || metadata.len() > 32 * 1024 {
        return Err("Android project configuration is invalid".into());
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

pub(crate) fn load_android_project(name: &str) -> Result<AndroidProject> {
    read_android_project(&local::root()?, name)
}

pub(crate) fn has_android_project(name: &str) -> bool {
    load_android_project(name).is_ok()
}

pub(crate) fn start_android_desktop(name: &str, lifetime: SessionLifetime) -> Result<String> {
    local::start_android_session(name, lifetime)
}

fn android_project_from_value(value: &Value) -> Result<AndroidProject> {
    let fields = value
        .as_object()
        .ok_or("Android project config must be an object")?;
    if fields
        .keys()
        .any(|key| !matches!(key.as_str(), "avd" | "apk" | "package"))
    {
        return Err("unsupported Android project config field".into());
    }
    let avd = fields
        .get("avd")
        .and_then(Value::as_str)
        .filter(|avd| crate::platform::valid_avd_name(avd))
        .ok_or("Android project requires a valid AVD name")?;
    let package = fields
        .get("package")
        .and_then(Value::as_str)
        .filter(|package| crate::platform::valid_package_name(package))
        .ok_or("Android project requires a valid dotted Android package name")?;
    let apk = fields
        .get("apk")
        .and_then(Value::as_str)
        .map(Path::new)
        .filter(|apk| apk.is_absolute())
        .ok_or("Android project APK path must be absolute")?;
    let apk = apk
        .canonicalize()
        .map_err(|error| format!("cannot access APK {}: {error}", apk.display()))?;
    if !apk.is_file() || apk.to_str().is_none() {
        return Err(
            "Android project APK path must refer to a regular file with a UTF-8 path".into(),
        );
    }
    Ok(AndroidProject {
        avd: avd.to_owned(),
        apk,
        package: package.to_owned(),
    })
}

pub(crate) fn has_saved_project(name: &str) -> bool {
    validate_name("project", name).is_ok() && read_project_config(name, false).is_ok()
}

pub(crate) fn start_saved_project_with_profile(
    name: &str,
    profile: SessionProfile<'_>,
    mode: &str,
    viewport: Option<crate::browser::ViewportPreset>,
    lifetime: SessionLifetime,
) -> Result<String> {
    validate_name("project", name).map_err(other_error)?;
    let config = read_project_config(name, false)?;
    start_project_config(&config, profile, mode, viewport, lifetime)
}

fn start_project_config(
    config: &ProjectConfig,
    profile: SessionProfile<'_>,
    mode: &str,
    viewport: Option<crate::browser::ViewportPreset>,
    lifetime: SessionLifetime,
) -> Result<String> {
    let profile = match profile {
        SessionProfile::Default => config
            .profile
            .as_deref()
            .map_or(SessionProfile::Temporary, SessionProfile::Personal),
        selection => selection,
    };
    local::start_session_with_run(
        &config.name,
        &config.target,
        profile,
        mode,
        config.run.as_ref(),
        viewport,
        lifetime,
    )
}

fn run_profile(args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("create") => profile_create(&args[1..]),
        Some("import") => profile_import(&args[1..]),
        Some("import-bookmarks") => profile_import_bookmarks(&args[1..]),
        Some("import-preferences") => profile_import_preferences(&args[1..]),
        Some("export") => profile_export(&args[1..]),
        _ => Err(usage().into()),
    }
}

fn profile_create(args: &[String]) -> Result<()> {
    let Some(kind) = args.first().map(String::as_str) else {
        return Err(usage().into());
    };
    match kind {
        "personal" => {
            if args.len() < 3 {
                return Err(usage().into());
            }
            let project = &args[1];
            let profile = &args[2];
            validate_name("project", project).map_err(other_error)?;
            validate_name("profile", profile).map_err(other_error)?;
            let template = match args.get(3..) {
                None | Some([]) => None,
                Some([flag, name]) if flag == "--template" => {
                    validate_name("profile template", name).map_err(other_error)?;
                    Some(name.as_str())
                }
                _ => return Err(usage().into()),
            };
            let settings = if let Some(template) = template {
                read_profile_settings(&template_profile_dir(template)?.join("profile.json"))?
            } else {
                ProfileSettings::default()
            };
            let directory = personal_profile_dir(project, profile)?;
            let settings_path = directory.join("profile.json");
            if settings_path.exists() {
                return Err(format!("profile already exists: {project}/{profile}").into());
            }
            fs::create_dir_all(&directory)?;
            write_profile_settings(&settings_path, &settings)?;
            File::create(directory.join(".personal"))?;
            Ok(())
        }
        "template" => {
            let [_, name] = args else {
                return Err(usage().into());
            };
            validate_name("profile template", name).map_err(other_error)?;
            let directory = template_profile_dir(name)?;
            fs::create_dir_all(&directory)?;
            let settings_path = directory.join("profile.json");
            if !settings_path.exists() {
                write_profile_settings(&settings_path, &ProfileSettings::default())?;
            }
            Ok(())
        }
        _ => Err(usage().into()),
    }
}

fn profile_import(args: &[String]) -> Result<()> {
    let (scope, input) = parse_profile_scope(args)?;
    let settings = read_profile_settings(Path::new(input))?;
    let destination = profile_settings_path(&scope)?;
    if !destination.is_file() {
        return Err("profile does not exist; create it before importing".into());
    }
    let _lock = lock_profile_settings(&destination)?;
    write_profile_settings(&destination, &settings)
}

fn profile_export(args: &[String]) -> Result<()> {
    let (scope, output) = parse_profile_scope(args)?;
    let settings = read_profile_settings(&profile_settings_path(&scope)?)?;
    let json = settings_json(&settings);
    let output = Path::new(output);
    if let Some(parent) = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    write_json_atomic(output, &json)
}

fn profile_import_bookmarks(args: &[String]) -> Result<()> {
    let [kind, project, profile, input] = args else {
        return Err(usage().into());
    };
    if kind != "personal" {
        return Err("Chrome bookmark import only supports personal profiles".into());
    }
    validate_name("project", project).map_err(other_error)?;
    validate_name("profile", profile).map_err(other_error)?;
    let source = fs::canonicalize(input)?;
    let value: Value = serde_json::from_slice(&fs::read(source)?)?;
    let mut imported = Vec::new();
    collect_chrome_bookmarks(&value["roots"], &mut imported);
    if imported.is_empty() {
        return Err("Chrome Bookmarks file contains no supported HTTP(S) bookmarks".into());
    }
    let destination = personal_profile_dir(project, profile)?.join("profile.json");
    if !destination.is_file() {
        return Err("profile does not exist; create it before importing bookmarks".into());
    }
    let _lock = lock_profile_settings(&destination)?;
    let mut settings = read_profile_settings(&destination)?;
    for bookmark in imported {
        if !settings.bookmarks.iter().any(|old| old.url == bookmark.url) {
            settings.bookmarks.push(bookmark);
        }
    }
    settings.bookmarks.truncate(MAX_BOOKMARKS);
    write_profile_settings(&destination, &settings)
}

fn profile_import_preferences(args: &[String]) -> Result<()> {
    let (scope, input) = parse_profile_scope(args)?;
    if !matches!(scope, ProfileScope::Personal { .. }) {
        return Err("Chrome Preferences import only supports personal profiles".into());
    }
    let destination = profile_settings_path(&scope)?;
    if !destination.is_file() {
        return Err("profile does not exist; create it before importing preferences".into());
    }
    let preferences: Value = serde_json::from_slice(&fs::read(input)?)?;
    let intl = &preferences["intl"];
    let language = ["selected_languages", "accept_languages"]
        .iter()
        .filter_map(|key| intl.get(key).and_then(Value::as_str))
        .flat_map(|list| list.split(',').map(str::trim))
        .find(|language| is_language_tag(language));
    let browser_theme = &preferences["browser"]["theme"];
    let theme = ["color_scheme2", "color_scheme"]
        .iter()
        .filter_map(|key| browser_theme.get(key).and_then(Value::as_u64))
        .find_map(|scheme| match scheme {
            0 => Some("system"),
            1 => Some("light"),
            2 => Some("dark"),
            _ => None,
        });
    if language.is_none() && theme.is_none() {
        return Err(
            "Chrome Preferences file contains no supported language or color scheme".into(),
        );
    }
    let _lock = lock_profile_settings(&destination)?;
    let mut settings = read_profile_settings(&destination)?;
    if let Some(language) = language {
        settings.language = language.to_owned();
    }
    if let Some(theme) = theme {
        settings.theme = theme.to_owned();
    }
    write_profile_settings(&destination, &settings)
}

fn lock_profile_settings(settings_path: &Path) -> Result<File> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(settings_path.with_file_name("lock"))?;
    lock.try_lock().map_err(|_| "Profile in use")?;
    Ok(lock)
}

fn collect_chrome_bookmarks(value: &Value, output: &mut Vec<Bookmark>) {
    let Some(object) = value.as_object() else {
        return;
    };
    if let Some(url) = object.get("url").and_then(Value::as_str)
        && let Some(name) = object.get("name").and_then(Value::as_str)
        && !name.trim().is_empty()
        && validate_bookmark_url(url).is_ok()
        && let Ok(parsed) = url::Url::parse(url)
    {
        output.push(Bookmark {
            name: name.chars().take(256).collect(),
            url: parsed.to_string(),
        });
    }
    if let Some(children) = object.get("children").and_then(Value::as_array) {
        for child in children {
            collect_chrome_bookmarks(child, output);
        }
    }
    if let Some(object) = value.as_object() {
        for child in object.values() {
            if child.is_object() && child.get("children").is_some() {
                collect_chrome_bookmarks(child, output);
            }
        }
    }
}

fn parse_profile_scope(args: &[String]) -> Result<(ProfileScope<'_>, &str)> {
    match args {
        [kind, project, profile, file] if kind == "personal" => {
            validate_name("project", project).map_err(other_error)?;
            validate_name("profile", profile).map_err(other_error)?;
            Ok((ProfileScope::Personal { project, profile }, file))
        }
        [kind, name, file] if kind == "template" => {
            validate_name("profile template", name).map_err(other_error)?;
            Ok((ProfileScope::Template { name }, file))
        }
        _ => Err(usage().into()),
    }
}

fn profile_settings_path(scope: &ProfileScope<'_>) -> Result<PathBuf> {
    Ok(match scope {
        ProfileScope::Personal { project, profile } => {
            personal_profile_dir(project, profile)?.join("profile.json")
        }
        ProfileScope::Template { name } => template_profile_dir(name)?.join("profile.json"),
    })
}

fn personal_profile_dir(project: &str, profile: &str) -> Result<PathBuf> {
    validate_name("project", project).map_err(other_error)?;
    validate_name("profile", profile).map_err(other_error)?;
    Ok(local::root()?.join("profiles").join(project).join(profile))
}

pub(crate) fn is_personal_profile(project: &str, profile: &str) -> Result<bool> {
    Ok(personal_profile_dir(project, profile)?
        .join(".personal")
        .is_file())
}

fn template_profile_root() -> Result<PathBuf> {
    Ok(local::root()?.join("profile-templates"))
}

fn template_profile_dir(name: &str) -> Result<PathBuf> {
    validate_name("profile template", name).map_err(other_error)?;
    Ok(template_profile_root()?.join(name))
}

pub(crate) fn profile_template_names() -> Result<Vec<String>> {
    let entries = match fs::read_dir(template_profile_root()?) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry?;
        let settings = entry.path().join("profile.json");
        if entry.file_type()?.is_dir()
            && let Ok(name) = entry.file_name().into_string()
            && validate_name("profile template", &name).is_ok()
            && settings
                .symlink_metadata()
                .is_ok_and(|metadata| metadata.is_file())
            && read_profile_settings(&settings).is_ok()
        {
            names.push(name);
        }
    }
    names.sort_unstable();
    Ok(names)
}

impl Default for ProfileSettings {
    fn default() -> Self {
        Self {
            language: DEFAULT_LANGUAGE.to_owned(),
            theme: DEFAULT_THEME.to_owned(),
            bookmarks: Vec::new(),
        }
    }
}

fn read_profile_settings(path: &Path) -> Result<ProfileSettings> {
    let value: Value = serde_json::from_slice(&fs::read(path)?)?;
    profile_settings_from_value(&value)
        .map_err(other_error)
        .map_err(Into::into)
}

fn profile_settings_from_value(value: &Value) -> std::result::Result<ProfileSettings, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "profile JSON must be an object".to_string())?;
    for key in object.keys() {
        if !matches!(key.as_str(), "language" | "theme" | "bookmarks") {
            return Err(format!("unsupported profile field: {key}"));
        }
    }

    let language = match object.get("language") {
        None => DEFAULT_LANGUAGE.to_owned(),
        Some(Value::String(language)) => language.clone(),
        Some(_) => return Err("language must be a string".to_string()),
    };
    if !is_language_tag(&language) {
        return Err("language must be a valid 2-64 character language tag".to_string());
    }

    let theme = match object.get("theme") {
        None => DEFAULT_THEME.to_owned(),
        Some(Value::String(theme)) => theme.clone(),
        Some(_) => return Err("theme must be a string".to_string()),
    };
    if !matches!(theme.as_str(), "system" | "light" | "dark") {
        return Err("theme must be system, light, or dark".to_string());
    }

    let entries = object
        .get("bookmarks")
        .map(|value| {
            value
                .as_array()
                .ok_or_else(|| "bookmarks must be an array".to_string())
        })
        .transpose()?
        .cloned()
        .unwrap_or_default();
    if entries.len() > MAX_BOOKMARKS {
        return Err(format!(
            "bookmarks may contain at most {MAX_BOOKMARKS} entries"
        ));
    }
    let bookmarks = entries
        .iter()
        .map(|entry| {
            let object = entry
                .as_object()
                .ok_or_else(|| "each bookmark must be an object".to_string())?;
            if object
                .keys()
                .any(|key| !matches!(key.as_str(), "name" | "url"))
            {
                return Err("bookmarks may contain only name and url fields".to_string());
            }
            let name = object
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| "bookmark name must be a string".to_string())?;
            if name.trim().is_empty() || name.len() > 256 {
                return Err("bookmark name must be 1-256 characters".to_string());
            }
            let url = object
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| "bookmark url must be a string".to_string())?;
            validate_bookmark_url(url)?;
            Ok(Bookmark {
                name: name.to_owned(),
                url: url::Url::parse(url)
                    .map_err(|error| error.to_string())?
                    .to_string(),
            })
        })
        .collect::<std::result::Result<Vec<_>, String>>()?;

    Ok(ProfileSettings {
        language,
        theme,
        bookmarks,
    })
}

fn is_language_tag(language: &str) -> bool {
    let mut subtags = language.split('-');
    let primary = subtags.next().unwrap_or_default();
    language.len() <= 64
        && (2..=8).contains(&primary.len())
        && primary.bytes().all(|byte| byte.is_ascii_alphabetic())
        && subtags.all(|part| {
            !part.is_empty()
                && part.len() <= 8
                && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
}

fn validate_bookmark_url(value: &str) -> std::result::Result<(), String> {
    let parsed =
        url::Url::parse(value).map_err(|error| format!("invalid bookmark URL: {error}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("bookmark URLs must use http or https".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("credentials in bookmark URLs are not allowed".to_string());
    }
    Ok(())
}

fn write_profile_settings(path: &Path, settings: &ProfileSettings) -> Result<()> {
    write_json_atomic(path, &settings_json(settings))
}

fn settings_json(settings: &ProfileSettings) -> Value {
    json!({
        "language": settings.language,
        "theme": settings.theme,
        "bookmarks": settings.bookmarks.iter().map(|bookmark| json!({
            "name": bookmark.name,
            "url": bookmark.url
        })).collect::<Vec<_>>()
    })
}

fn write_project_config(config: &ProjectConfig, template: bool) -> Result<()> {
    let mut value = json!({ "name": config.name, "target": config.target });
    if let Some(profile) = &config.profile {
        value["profile"] = json!(profile);
    }
    if let Some(run) = &config.run {
        value["run"] = json!({
            "cwd": run.cwd,
            "argv": run.argv,
        });
    }
    let directory = config_dir(template)?;
    fs::create_dir_all(&directory)?;
    write_json_atomic(&directory.join(format!("{}.json", config.name)), &value)
}

fn read_project_config(name: &str, template: bool) -> Result<ProjectConfig> {
    let path = config_dir(template)?.join(format!("{name}.json"));
    let value: Value = serde_json::from_slice(&fs::read(path)?)?;
    let object = value
        .as_object()
        .ok_or("project config must be an object")?;
    if object
        .keys()
        .any(|key| !matches!(key.as_str(), "name" | "target" | "profile" | "run"))
    {
        return Err("unsupported project config field".into());
    }
    let config_name = object
        .get("name")
        .and_then(Value::as_str)
        .ok_or("project config is missing name")?;
    let target = object
        .get("target")
        .and_then(Value::as_str)
        .ok_or("project config is missing target")?;
    validate_name("project", config_name).map_err(other_error)?;
    validate_target(target)?;
    let profile = object
        .get("profile")
        .map(|value| {
            value
                .as_str()
                .ok_or("project profile must be a string")
                .map(ToOwned::to_owned)
        })
        .transpose()?;
    if let Some(profile) = &profile {
        validate_name("profile", profile).map_err(other_error)?;
    }
    let run = object.get("run").map(project_run_from_value).transpose()?;
    if run.is_some() {
        validate_run_target(target)?;
    }
    if config_name != name {
        return Err("project config name does not match its filename".into());
    }
    Ok(ProjectConfig {
        name: config_name.to_owned(),
        target: target.to_owned(),
        profile,
        run,
    })
}

fn config_dir(template: bool) -> Result<PathBuf> {
    Ok(local::root()?.join(if template {
        "project-templates"
    } else {
        "projects"
    }))
}

fn validate_target(target: &str) -> Result<()> {
    if target.starts_with("http://") || target.starts_with("https://") {
        let parsed = url::Url::parse(target)?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err("project URL must use http or https".into());
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err("credentials in project URLs are not allowed".into());
        }
        return Ok(());
    }
    let path = Path::new(target);
    if !path.is_absolute() {
        return Err("static project targets must be absolute paths".into());
    }
    if !path.is_dir() {
        return Err(format!("project target must be an existing directory: {target}").into());
    }
    Ok(())
}

fn parse_run_argv(value: &str) -> Result<Vec<String>> {
    let argv: Vec<String> = serde_json::from_str(value)?;
    if argv.is_empty()
        || argv.len() > 128
        || argv[0].is_empty()
        || argv.iter().any(|argument| argument.contains('\0'))
        || argv.iter().map(String::len).sum::<usize>() > 16 * 1024
    {
        return Err(
            "--run-json must be a non-empty argv array of at most 16 KiB and 128 arguments".into(),
        );
    }
    Ok(argv)
}

fn project_run_from_value(value: &Value) -> Result<ProjectRun> {
    let object = value
        .as_object()
        .ok_or("project run config must be an object")?;
    if object
        .keys()
        .any(|key| !matches!(key.as_str(), "cwd" | "argv"))
    {
        return Err("unsupported project run config field".into());
    }
    let cwd = object
        .get("cwd")
        .and_then(Value::as_str)
        .ok_or("project run config is missing cwd")?;
    let argv = object
        .get("argv")
        .ok_or("project run config is missing argv")?;
    let argv = parse_run_argv(&argv.to_string())?;
    let cwd = Path::new(cwd);
    if !cwd.is_absolute() {
        return Err("project run directory must be absolute".into());
    }
    let cwd = fs::canonicalize(cwd)?;
    if !cwd.is_dir() {
        return Err("project run directory must be a directory".into());
    }
    Ok(ProjectRun { cwd, argv })
}

pub(crate) fn parse_worker_run(value: &str) -> Result<ProjectRun> {
    project_run_from_value(&serde_json::from_str(value)?)
}

fn validate_run_target(target: &str) -> Result<()> {
    let parsed = url::Url::parse(target)?;
    let loopback = match parsed.host() {
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        None => false,
    };
    if parsed.scheme() != "http" || !loopback {
        return Err(
            "project run targets must use an HTTP URL on localhost or a loopback IP".into(),
        );
    }
    Ok(())
}

fn safe_suggested_name(value: &str) -> String {
    let mut result = String::new();
    for character in value.chars() {
        let character = if character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '-')
        {
            character
        } else {
            '-'
        };
        if result.is_empty() && !character.is_ascii_alphanumeric() {
            result.push('p');
        }
        if result.len() + character.len_utf8() > 64 {
            break;
        }
        result.push(character);
    }
    if result.is_empty() {
        "project".to_string()
    } else {
        result
    }
}

fn other_error(message: impl Into<String>) -> std::io::Error {
    std::io::Error::other(message.into())
}

fn write_json_atomic(path: &Path, value: &Value) -> Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let filename = path.file_name().ok_or("output path must name a file")?;
    let temporary_name = format!(".{}.{}.tmp", filename.to_string_lossy(), std::process::id());
    let temporary = path.with_file_name(temporary_name);
    let bytes = serde_json::to_vec_pretty(value)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let result = (|| -> Result<()> {
        file.write_all(&bytes)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Apply the imported allowlisted settings to the Chrome user-data profile.
pub fn prepare(profile_dir: &Path) -> Result<()> {
    let settings_path = profile_dir.join("profile.json");
    if !settings_path.exists() {
        return Ok(());
    }
    apply_profile_settings(profile_dir, &read_profile_settings(&settings_path)?)
}

pub(crate) fn prepare_template(profile_dir: &Path, name: &str) -> Result<()> {
    let path = template_profile_dir(name)?.join("profile.json");
    let settings = read_profile_settings(&path)
        .map_err(|error| format!("could not load profile template {name}: {error}"))?;
    apply_profile_settings(profile_dir, &settings)
}

fn apply_profile_settings(profile_dir: &Path, settings: &ProfileSettings) -> Result<()> {
    let chrome_profile = profile_dir.join("browser").join("Default");
    fs::create_dir_all(&chrome_profile)?;

    let preferences_path = chrome_profile.join("Preferences");
    let mut preferences = if preferences_path.exists() {
        serde_json::from_slice::<Value>(&fs::read(&preferences_path)?)?
    } else {
        json!({})
    };
    set_json_path(
        &mut preferences,
        &["intl", "accept_languages"],
        json!(settings.language),
    );
    set_json_path(
        &mut preferences,
        &["intl", "selected_languages"],
        json!(settings.language),
    );
    let scheme = match settings.theme.as_str() {
        "light" => 1,
        "dark" => 2,
        _ => 0,
    };
    set_json_path(
        &mut preferences,
        &["browser", "theme", "color_scheme"],
        json!(scheme),
    );
    set_json_path(
        &mut preferences,
        &["browser", "theme", "color_scheme2"],
        json!(scheme),
    );
    write_json_atomic(&preferences_path, &preferences)?;

    let path = chrome_profile.join("Bookmarks");
    if !settings.bookmarks.is_empty() {
        let mut saved = if path.exists() {
            serde_json::from_slice(&fs::read(&path)?)?
        } else {
            chrome_bookmarks(&[])
        };
        let children = saved["roots"]["bookmark_bar"]["children"]
            .as_array_mut()
            .ok_or("unsupported bookmark format")?;
        for item in chrome_bookmarks(&settings.bookmarks)["roots"]["bookmark_bar"]["children"]
            .as_array()
            .unwrap()
        {
            if !children.iter().any(|old| old["url"] == item["url"]) {
                let mut item = item.clone();
                item["id"] = json!(u64::from_str_radix(&local::unique()?[..13], 16)?.to_string());
                children.push(item);
            }
        }
        write_json_atomic(&path, &saved)?;
    }
    Ok(())
}

fn set_json_path(value: &mut Value, path: &[&str], replacement: Value) {
    let mut current = value;
    if !current.is_object() {
        *current = json!({});
    }
    for key in &path[..path.len() - 1] {
        let object = current.as_object_mut().expect("object initialized");
        let child = object.entry((*key).to_owned()).or_insert_with(|| json!({}));
        if !child.is_object() {
            *child = json!({});
        }
        current = child;
    }
    current
        .as_object_mut()
        .expect("object initialized")
        .insert(path[path.len() - 1].to_owned(), replacement);
}

fn chrome_bookmarks(bookmarks: &[Bookmark]) -> Value {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64
        + 11_644_473_600_000_000;
    let children = bookmarks
        .iter()
        .enumerate()
        .map(|(index, bookmark)| {
            let timestamp = now.saturating_add(index as u64);
            let guid = format!("{:016x}{:016x}", now, index as u64 + 1);
            json!({
                "date_added": timestamp.to_string(),
                "date_last_used": "0",
                "guid": guid,
                "id": (index + 4).to_string(),
                "name": bookmark.name,
                "type": "url",
                "url": bookmark.url
            })
        })
        .collect::<Vec<_>>();
    let empty_folder = |id: &str, name: &str| {
        json!({
            "children": [],
            "date_added": now.to_string(),
            "date_modified": "0",
            "guid": format!("{:016x}{:016x}", now, id.parse::<u64>().unwrap_or_default()),
            "id": id,
            "name": name,
            "type": "folder"
        })
    };
    json!({
        "roots": {
            "bookmark_bar": {
                "children": children,
                "date_added": now.to_string(),
                "date_modified": now.to_string(),
                "guid": format!("{:016x}{:016x}", now, 1),
                "id": "1",
                "name": "Bookmarks bar",
                "type": "folder"
            },
            "other": empty_folder("2", "Other bookmarks"),
            "synced": empty_folder("3", "Mobile bookmarks")
        },
        "version": 1
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_projects_require_named_config_and_valid_app() -> Result<()> {
        let root = std::env::temp_dir().join(format!("appbox-android-config-{}", local::unique()?));
        let config = android_project_path(&root, "demo")?;
        fs::create_dir_all(config.parent().unwrap())?;
        let result = (|| {
            let empty = android_project_at(&root, "demo")?;
            assert_eq!(empty["configured"], false);
            assert!(empty["config"].is_null());
            assert!(empty["avds"].is_array());
            assert!(android_project_at(&root, "../demo").is_err());
            let apk = root.join("test app.apk");
            fs::write(&apk, [])?;
            let app = json!({"avd": "Pixel_API_35", "apk": apk, "package": "com.example.app"});
            write_json_atomic(&root.join("projects/demo.json"), &app)?;
            assert!(read_android_project(&root, "demo").is_err());
            write_json_atomic(&config, &app)?;
            let loaded = read_android_project(&root, "demo")?;
            assert_eq!(loaded.apk, fs::canonicalize(&apk)?);
            assert_eq!(loaded.avd, "Pixel_API_35");
            assert_eq!(loaded.package, "com.example.app");
            assert!(read_android_project(&root, "../demo").is_err());
            std::os::unix::fs::symlink(&config, android_project_path(&root, "alias")?)?;
            assert!(read_android_project(&root, "alias").is_err());
            assert!(android_project_at(&root, "alias").is_err());
            for (field, value) in [
                ("avd", json!("../Pixel")),
                ("package", json!("com;invalid.package")),
                ("apk", json!("relative.apk")),
                ("apk", json!(root)),
                ("command", json!("ignored")),
            ] {
                let mut invalid = app.clone();
                invalid[field] = value;
                write_json_atomic(&config, &invalid)?;
                assert!(read_android_project(&root, "demo").is_err(), "{field}");
            }
            write_json_atomic(&config, &app)?;
            fs::remove_file(apk)?;
            assert!(read_android_project(&root, "demo").is_err());
            let editable = android_project_at(&root, "demo")?;
            assert_eq!(editable["configured"], true);
            assert_eq!(editable["config"], app);
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }

    #[test]
    fn native_projects_load_only_the_named_native_config() -> Result<()> {
        let root = std::env::temp_dir().join(format!("appbox-native-config-{}", local::unique()?));
        let config = native_project_path(&root, "demo")?;
        fs::create_dir_all(config.parent().unwrap())?;
        let result = (|| {
            let run = json!({"cwd": root, "argv": ["xterm", "-fa", "monospace"]});
            fs::write(root.join("projects").join("demo.json"), run.to_string())?;
            assert!(read_native_project(&root, "demo").is_err());
            fs::write(&config, run.to_string())?;
            assert_eq!(
                read_native_project(&root, "demo")?.argv,
                ["xterm", "-fa", "monospace"]
            );
            assert!(read_native_project(&root, "other").is_err());
            assert!(read_native_project(&root, "../demo").is_err());
            std::os::unix::fs::symlink(&config, native_project_path(&root, "alias")?)?;
            assert!(read_native_project(&root, "alias").is_err());
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }
}
