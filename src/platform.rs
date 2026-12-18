use crate::local::Result;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::TcpListener;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const BOOT_TIMEOUT: Duration = Duration::from_secs(120);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
const KVM_DEVICE: &str = "/dev/kvm";
const EMULATOR_PORTS: std::ops::RangeInclusive<u16> = 5554..=5584;
const SESSION_ENV: &str = "APPBOX_PLATFORM_SESSION";

static START_INTERRUPTED: AtomicBool = AtomicBool::new(false);

struct StartupSignals {
    interrupt: libc::sigaction,
    terminate: libc::sigaction,
}

impl StartupSignals {
    fn install() -> Result<Self> {
        START_INTERRUPTED.store(false, Ordering::Relaxed);
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        let mut interrupt: libc::sigaction = unsafe { std::mem::zeroed() };
        let mut terminate: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = interrupt_startup as *const () as usize;
        action.sa_flags = libc::SA_RESTART;
        unsafe { libc::sigemptyset(&mut action.sa_mask) };
        if unsafe { libc::sigaction(libc::SIGINT, &action, &mut interrupt) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if unsafe { libc::sigaction(libc::SIGTERM, &action, &mut terminate) } != 0 {
            let error = std::io::Error::last_os_error();
            unsafe { libc::sigaction(libc::SIGINT, &interrupt, std::ptr::null_mut()) };
            return Err(error.into());
        }
        Ok(Self {
            interrupt,
            terminate,
        })
    }
}

impl Drop for StartupSignals {
    fn drop(&mut self) {
        unsafe {
            libc::sigaction(libc::SIGINT, &self.interrupt, std::ptr::null_mut());
            libc::sigaction(libc::SIGTERM, &self.terminate, std::ptr::null_mut());
        }
        START_INTERRUPTED.store(false, Ordering::Relaxed);
    }
}

extern "C" fn interrupt_startup(_: libc::c_int) {
    START_INTERRUPTED.store(true, Ordering::Relaxed);
}

fn check_interrupted() -> Result<()> {
    if START_INTERRUPTED.load(Ordering::Relaxed) {
        return Err("platform startup interrupted".into());
    }
    Ok(())
}

#[derive(Clone, Debug)]
struct OwnedProcess {
    pid: u32,
    start_ticks: u64,
}

#[derive(Debug)]
struct ProcessStat {
    state: char,
    process_group: u32,
    session_id: u32,
    start_ticks: u64,
}

#[derive(Debug)]
struct AndroidStartOptions {
    avd: String,
    gpu: String,
    port: Option<u16>,
}

#[derive(Debug)]
struct VmStartOptions {
    image: PathBuf,
    memory_mib: u32,
    cpus: u32,
    gpu: bool,
}

struct SessionBuilder {
    id: String,
    dir: PathBuf,
    processes: Vec<OwnedProcess>,
    committed: bool,
}

impl SessionBuilder {
    fn new(id: String, dir: PathBuf) -> Self {
        Self {
            id,
            dir,
            processes: Vec::new(),
            committed: false,
        }
    }

    fn spawn(&mut self, mut command: Command) -> Result<OwnedProcess> {
        fs::create_dir_all(self.dir.join("config"))?;
        fs::create_dir_all(self.dir.join("cache"))?;
        command
            .env(SESSION_ENV, &self.id)
            .env("HOME", &self.dir)
            .env("XDG_CONFIG_HOME", self.dir.join("config"))
            .env("XDG_CACHE_HOME", self.dir.join("cache"))
            .env("TMPDIR", &self.dir)
            .stdin(Stdio::null());

        // Each session has its own process group so helpers can be stopped with it.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        check_interrupted()?;
        let mut child = command.spawn()?;
        let start_ticks = match read_process_stat(child.id()) {
            Ok(Some(stat)) => stat.start_ticks,
            result => {
                let _ = child.kill();
                let _ = child.wait();
                result?;
                return Err("managed process exited during startup".into());
            }
        };
        let owner = OwnedProcess {
            pid: child.id(),
            start_ticks,
        };
        self.processes.push(owner.clone());
        reap_child(child);
        self.write_startup_record()?;
        Ok(owner)
    }

    fn write_startup_record(&self) -> Result<()> {
        write_json_atomic(
            &self.dir.join("starting.json"),
            &json!({
                "id": self.id,
                "boot_id": boot_id()?,
                "processes": self.processes.iter().map(process_json).collect::<Vec<_>>(),
            }),
        )
    }

    fn commit(mut self, mut metadata: Value) -> Result<()> {
        check_interrupted()?;
        metadata["boot_id"] = json!(boot_id()?);
        write_json_atomic(&self.dir.join("session.json"), &metadata)?;
        let _ = fs::remove_file(self.dir.join("starting.json"));
        self.committed = true;
        Ok(())
    }
}

impl Drop for SessionBuilder {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let mut stopped = true;
        for process in self.processes.iter().rev() {
            if terminate_group(process, &self.id).is_err() {
                stopped = false;
            }
        }
        if stopped {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

pub fn run(args: &[String]) -> Result<()> {
    if args.first().map(String::as_str) != Some("platform") {
        return Err(usage().into());
    }
    match args.get(1).map(String::as_str) {
        None | Some("help" | "-h" | "--help") if args.len() <= 2 => {
            println!("{}", usage());
            Ok(())
        }
        Some("check") if args.len() == 2 => check(None),
        Some("check") if args.len() == 3 && matches!(args[2].as_str(), "android" | "vm") => {
            check(Some(&args[2]))
        }
        Some("list") if args.len() == 2 => list_sessions(),
        Some("android") => run_android(&args[2..]),
        Some("vm") => run_vm(&args[2..]),
        _ => Err(usage().into()),
    }
}

fn usage() -> &'static str {
    "usage: appbox platform check [android|vm] | list | android start AVD [--gpu auto|host|software] [--port PORT] | android screenshot SESSION_ID OUTPUT | android tap SESSION_ID X Y | android install SESSION_ID APK | android launch SESSION_ID PACKAGE | android record SESSION_ID [SECONDS] | android finish SESSION_ID | android stop SESSION_ID | vm start DISK_IMAGE [--memory MIB] [--cpus N] [--gpu] | vm stop SESSION_ID"
}

fn run_android(args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("start") => {
            let id = android_start(parse_android_start(&args[1..])?, None, None, &|| Ok(()))?;
            let session = load_session(&id, Some("android"))?;
            println!("SESSION_ID={id}");
            println!("ANDROID_SERIAL={}", string_field(&session, "serial")?);
            Ok(())
        }
        Some("screenshot") if args.len() == 3 => android_screenshot(&args[1], Path::new(&args[2])),
        Some("tap") if args.len() == 4 => android_tap(&args[1], &args[2], &args[3]),
        Some("install") if args.len() == 3 => android_install(&args[1], Path::new(&args[2])),
        Some("launch") if args.len() == 3 => android_launch(&args[1], &args[2]),
        Some("record") if matches!(args.len(), 2 | 3) => {
            let seconds = args
                .get(2)
                .map(|value| value.parse())
                .transpose()?
                .unwrap_or(60);
            println!("{}", android_record(&args[1], seconds)?.display());
            Ok(())
        }
        Some("finish") if args.len() == 2 => {
            if let Some(path) = android_finish(&args[1])? {
                println!("{}", path.display());
            }
            Ok(())
        }
        Some("record-worker") if args.len() == 3 => {
            let id = &args[1];
            let dir = session_dir(id)?;
            crate::android_recording::worker(
                id,
                &dir,
                || android_recording_device(id),
                args[2].parse()?,
            )
        }
        Some("watch") if args.len() == 4 => {
            let owner = args[2].parse::<u32>()?;
            let start_ticks = args[3].parse::<u64>()?;
            watch_mcp_owner(&args[1], owner, start_ticks)
        }
        Some("stop") if args.len() == 2 => {
            stop_session(&args[1], Some("android"), false)?;
            println!("Stopped {}", args[1]);
            Ok(())
        }
        _ => Err(usage().into()),
    }
}

fn run_vm(args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("start") => vm_start(parse_vm_start(&args[1..])?),
        Some("stop") if args.len() == 2 => {
            stop_session(&args[1], Some("vm"), false)?;
            println!("Stopped {}", args[1]);
            Ok(())
        }
        _ => Err(usage().into()),
    }
}

fn parse_android_start(args: &[String]) -> Result<AndroidStartOptions> {
    let Some(avd) = args.first() else {
        return Err("android start requires an AVD name".into());
    };
    if !valid_avd_name(avd) {
        return Err(
            "AVD names may contain only letters, digits, dot, underscore, and hyphen".into(),
        );
    }
    let mut options = AndroidStartOptions {
        avd: avd.clone(),
        gpu: "auto".to_owned(),
        port: None,
    };
    let mut gpu_seen = false;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--gpu" if index + 1 < args.len() && !gpu_seen => {
                let gpu = args[index + 1].as_str();
                if !matches!(gpu, "auto" | "host" | "software") {
                    return Err("--gpu must be auto, host, or software".into());
                }
                options.gpu = gpu.to_owned();
                gpu_seen = true;
                index += 2;
            }
            "--port" if index + 1 < args.len() && options.port.is_none() => {
                let port = args[index + 1].parse::<u16>()?;
                if !EMULATOR_PORTS.contains(&port) || port % 2 != 0 {
                    return Err(
                        "Android console port must be an even number from 5554 through 5584".into(),
                    );
                }
                options.port = Some(port);
                index += 2;
            }
            _ => return Err(usage().into()),
        }
    }
    Ok(options)
}

fn parse_vm_start(args: &[String]) -> Result<VmStartOptions> {
    let Some(image) = args.first() else {
        return Err("vm start requires a disk image".into());
    };
    if image.starts_with('-') {
        return Err("vm start requires a disk image path before its options".into());
    }
    let mut options = VmStartOptions {
        image: PathBuf::from(image),
        memory_mib: 4096,
        cpus: 2,
        gpu: false,
    };
    let mut memory_seen = false;
    let mut cpus_seen = false;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--memory" if index + 1 < args.len() && !memory_seen => {
                options.memory_mib = args[index + 1].parse::<u32>()?;
                if !(512..=65536).contains(&options.memory_mib) {
                    return Err("--memory must be from 512 through 65536 MiB".into());
                }
                memory_seen = true;
                index += 2;
            }
            "--cpus" if index + 1 < args.len() && !cpus_seen => {
                options.cpus = args[index + 1].parse::<u32>()?;
                if !(1..=64).contains(&options.cpus) {
                    return Err("--cpus must be from 1 through 64".into());
                }
                cpus_seen = true;
                index += 2;
            }
            "--gpu" if !options.gpu => {
                options.gpu = true;
                index += 1;
            }
            _ => return Err(usage().into()),
        }
    }
    Ok(options)
}

pub(crate) fn valid_avd_name(name: &str) -> bool {
    !name.is_empty()
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name.len() <= 80
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn check(which: Option<&str>) -> Result<()> {
    println!("AppBox platform capabilities");
    match ensure_pidfds() {
        Ok(()) => println!("Process ownership: Linux pidfds available"),
        Err(error) => println!("Process ownership: {error}"),
    }
    if which != Some("vm") {
        println!("Android");
        match android_emulator() {
            Some(path) => println!("  emulator: {}", path.display()),
            None => println!("  emulator: missing (install Android SDK Emulator)"),
        }
        match adb_binary() {
            Some(path) => println!("  adb: {}", path.display()),
            None => println!("  adb: missing (install Android SDK Platform-Tools)"),
        }
        let roots = avd_roots();
        let names = avd_names(&roots);
        if roots.is_empty() {
            println!("  AVD directory: missing");
        } else {
            println!("  AVD directories: {}", display_paths(&roots));
        }
        println!(
            "  AVDs: {}",
            if names.is_empty() {
                "none".into()
            } else {
                names.join(", ")
            }
        );
        println!("  Android acceleration: {}", kvm_diagnostic());
        println!("  GPU render nodes: {}", gpu_diagnostic());
        println!(
            "  GPU modes: auto and software are emulator-managed; host requires a working host GPU driver"
        );
    }
    if which != Some("android") {
        println!("QEMU VM");
        match qemu_binary() {
            Some(path) => println!("  qemu: {}", path.display()),
            None => println!(
                "  qemu: missing (install QEMU for host architecture {})",
                env::consts::ARCH
            ),
        }
        match qemu_img_binary() {
            Some(path) => println!("  qemu-img: {}", path.display()),
            None => println!("  qemu-img: missing (install QEMU image tools)"),
        }
        println!("  KVM: {}", kvm_diagnostic());
        println!("  CPU virtualization flags: {}", virtualization_flags());
        println!("  GPU render nodes: {}", gpu_diagnostic());
        if let Some(qemu) = qemu_binary() {
            println!("  GPU backend: {}", qemu_gpu_diagnostic(&qemu));
        }
        println!("  Viewer: QEMU VNC binds to 127.0.0.1 only");
    }
    Ok(())
}

fn qemu_gpu_diagnostic(qemu: &Path) -> &'static str {
    let supported = [
        (["-display", "help"], "egl-headless"),
        (["-device", "help"], "virtio-vga-gl"),
    ];
    for (args, feature) in supported {
        let Ok(output) = command_output(qemu, &args, Duration::from_secs(2)) else {
            return "QEMU capability probe failed";
        };
        if !output.status.success()
            || !String::from_utf8_lossy(&output.stdout).contains(feature)
                && !String::from_utf8_lossy(&output.stderr).contains(feature)
        {
            return "QEMU does not advertise both egl-headless and virtio-vga-gl";
        }
    }
    "QEMU advertises egl-headless and virtio-vga-gl"
}

fn open_kvm() -> Result<()> {
    let device = OpenOptions::new().read(true).write(true).open(KVM_DEVICE)?;
    // KVM_GET_API_VERSION is an argument-free ioctl. It does not create a VM.
    let version = unsafe { libc::ioctl(device.as_raw_fd(), 0xae00) };
    if version < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    if version != 12 {
        return Err(format!("unsupported KVM API version {version}").into());
    }
    Ok(())
}

fn kvm_diagnostic() -> String {
    if !Path::new(KVM_DEVICE).exists() {
        return "unavailable (/dev/kvm is missing)".to_owned();
    }
    match open_kvm() {
        Ok(()) => "available (KVM API version 12)".to_owned(),
        Err(error) => format!("unavailable (/dev/kvm access failed: {error})"),
    }
}

fn virtualization_flags() -> String {
    let Ok(cpuinfo) = fs::read_to_string("/proc/cpuinfo") else {
        return "unknown".to_owned();
    };
    let flags = cpuinfo.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        matches!(key.trim(), "flags" | "Features").then_some(value)
    });
    match flags {
        Some(flags)
            if flags
                .split_whitespace()
                .any(|flag| matches!(flag, "vmx" | "svm")) =>
        {
            flags
                .split_whitespace()
                .filter(|flag| matches!(*flag, "vmx" | "svm"))
                .collect::<Vec<_>>()
                .join(", ")
        }
        Some(_) => "no vmx/svm flag exposed".to_owned(),
        None => "unknown".to_owned(),
    }
}

fn gpu_render_nodes() -> Vec<PathBuf> {
    let mut nodes = fs::read_dir("/dev/dri")
        .ok()
        .into_iter()
        .flatten()
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("renderD"))
                && fs::metadata(path).is_ok_and(|metadata| metadata.file_type().is_char_device())
        })
        .collect::<Vec<_>>();
    nodes.sort();
    nodes
}

fn available_gpu() -> Option<PathBuf> {
    gpu_render_nodes()
        .into_iter()
        .find(|node| OpenOptions::new().read(true).write(true).open(node).is_ok())
}

fn gpu_diagnostic() -> String {
    let nodes = gpu_render_nodes();
    if nodes.is_empty() {
        "no /dev/dri/renderD* device found".to_owned()
    } else {
        nodes
            .iter()
            .map(|node| {
                let access = if OpenOptions::new().read(true).write(true).open(node).is_ok() {
                    "accessible"
                } else {
                    "unavailable to current user"
                };
                format!("{} ({access})", node.display())
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn android_emulator() -> Option<PathBuf> {
    sdk_binary("emulator", "emulator").or_else(|| find_program("emulator"))
}

fn adb_binary() -> Option<PathBuf> {
    sdk_binary("platform-tools", "adb").or_else(|| find_program("adb"))
}

fn sdk_roots() -> impl Iterator<Item = PathBuf> {
    ["ANDROID_SDK_ROOT", "ANDROID_HOME"]
        .into_iter()
        .filter_map(env::var_os)
        .map(PathBuf::from)
        .chain(env::var_os("HOME").map(|home| PathBuf::from(home).join("Android/Sdk")))
}

fn sdk_binary(directory: &str, name: &str) -> Option<PathBuf> {
    sdk_roots()
        .map(|root| root.join(directory).join(name))
        .find(|path| is_executable(path))
        .and_then(|path| path.canonicalize().ok())
}

fn qemu_binary() -> Option<PathBuf> {
    let name = match env::consts::ARCH {
        "x86_64" => "qemu-system-x86_64",
        _ => return None,
    };
    find_program(name)
}

fn qemu_img_binary() -> Option<PathBuf> {
    find_program("qemu-img")
}

fn find_program(name: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .map(|directory| directory.join(name))
        .find(|path| is_executable(path))
        .and_then(|path| path.canonicalize().ok())
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

fn avd_roots() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(path) = env::var_os("ANDROID_AVD_HOME") {
        candidates.push(PathBuf::from(path));
    }
    if let Some(path) = env::var_os("ANDROID_USER_HOME") {
        candidates.push(PathBuf::from(path).join("avd"));
    }
    if let Some(path) = env::var_os("HOME") {
        candidates.push(PathBuf::from(path).join(".android/avd"));
    }
    if let Some(path) = env::var_os("ANDROID_SDK_HOME") {
        candidates.push(PathBuf::from(path).join(".android/avd"));
    }
    let mut roots = Vec::new();
    for path in candidates {
        if path.is_dir()
            && let Ok(canonical) = path.canonicalize()
            && !roots.contains(&canonical)
        {
            roots.push(canonical);
        }
    }
    roots
}

fn avd_names(roots: &[PathBuf]) -> Vec<String> {
    let mut names = Vec::new();
    for root in roots {
        if let Ok(entries) = fs::read_dir(root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|extension| extension == "ini")
                    && let Some(name) = path.file_stem().and_then(|name| name.to_str())
                    && valid_avd_name(name)
                {
                    names.push(name.to_owned());
                }
            }
        }
    }
    names.sort();
    names.dedup();
    names
}

pub(crate) fn available_avds() -> Vec<String> {
    avd_names(&avd_roots())
}

fn resolve_avd_root(name: &str) -> Result<PathBuf> {
    for root in avd_roots() {
        let ini = root.join(format!("{name}.ini"));
        if ini.is_file() {
            return Ok(root);
        }
    }
    let available = avd_names(&avd_roots());
    Err(format!(
        "AVD {name:?} was not found. Available AVDs: {}",
        if available.is_empty() {
            "none".to_owned()
        } else {
            available.join(", ")
        }
    )
    .into())
}

fn stage_avd(source_root: &Path, name: &str, dir: &Path) -> Result<PathBuf> {
    let descriptor = fs::read_to_string(source_root.join(format!("{name}.ini")))?;
    let source = descriptor
        .lines()
        .find_map(|line| line.strip_prefix("path="))
        .map(|path| PathBuf::from(path.trim()))
        .filter(|path| path.is_absolute() && path.is_dir())
        .unwrap_or_else(|| source_root.join(format!("{name}.avd")));
    let config = fs::read_to_string(source.join("config.ini"))
        .map_err(|error| format!("cannot read AVD {name} config: {error}"))?;
    let avd_home = dir.join("avd");
    let staged = avd_home.join(format!("{name}.avd"));
    fs::create_dir_all(&staged)?;
    let staged_path = staged
        .to_str()
        .ok_or("Android session path must be UTF-8")?;
    if staged_path.contains(['\r', '\n']) {
        return Err("Android session path contains a line break".into());
    }
    let mut staged_descriptor = format!("avd.ini.encoding=UTF-8\npath={staged_path}\n");
    if let Some(target) = descriptor.lines().find(|line| line.starts_with("target=")) {
        staged_descriptor.push_str(target);
        staged_descriptor.push('\n');
    }
    fs::write(avd_home.join(format!("{name}.ini")), staged_descriptor)?;
    fs::write(staged.join("config.ini"), disposable_avd_config(&config))?;
    Ok(avd_home)
}

fn disposable_avd_config(config: &str) -> String {
    // Use the installed system image and device settings with fresh writable storage.
    let mut disposable = String::new();
    for line in config.lines() {
        let key = line.split_once('=').map_or("", |(key, _)| key.trim());
        if key.starts_with("disk.") && key.to_ascii_lowercase().contains("path")
            || matches!(
                key,
                "sdcard.path"
                    | "sdcard.size"
                    | "hw.sdCard"
                    | "snapshot.present"
                    | "fastboot.forceFastBoot"
                    | "fastboot.forceColdBoot"
            )
        {
            continue;
        }
        disposable.push_str(line);
        disposable.push('\n');
    }
    disposable.push_str("hw.sdCard=no\nfastboot.forceColdBoot=yes\n");
    disposable
}

fn android_start(
    options: AndroidStartOptions,
    owner_watch: Option<(u32, u64)>,
    project: Option<(&str, &crate::projects::AndroidProject)>,
    check_cancel: &impl Fn() -> Result<()>,
) -> Result<String> {
    let check = || {
        check_interrupted()?;
        check_cancel()
    };
    check()?;
    let emulator = android_emulator().ok_or("Android Emulator is missing. Install Android SDK Emulator and rerun `appbox platform check android`.")?;
    let adb = adb_binary().ok_or("adb is missing. Install Android SDK Platform-Tools and rerun `appbox platform check android`.")?;
    let avd_source = resolve_avd_root(&options.avd)?;
    if options.gpu == "host" && available_gpu().is_none() {
        return Err("--gpu host requires an accessible /dev/dri/renderD* device. Check GPU permissions or use --gpu software.".into());
    }
    ensure_pidfds()?;
    let _signals = StartupSignals::install()?;
    let _lock = startup_lock()?;
    recover_incomplete_sessions()?;
    check()?;
    let emulator_port = choose_emulator_port(options.port)?;
    let adb_port = choose_ephemeral_port()?;
    let id = unique_id("android")?;
    let dir = create_session_dir(&id)?;
    let mut builder = SessionBuilder::new(id.clone(), dir.clone());
    builder.write_startup_record()?;
    if let Some((owner, start_ticks)) = owner_watch {
        spawn_android_owner_watch(&id, owner, start_ticks)?;
    }
    let avd_home = stage_avd(&avd_source, &options.avd, &dir)?;
    fs::create_dir(dir.join(".android"))?;
    let mut keygen = Command::new(&adb);
    adb_environment(&mut keygen, &dir)
        .arg("keygen")
        .arg(dir.join(".android/adbkey"));
    let keygen = timed_output_checked(keygen, COMMAND_TIMEOUT, None, &check)?;
    if !keygen.status.success() {
        return Err(format!(
            "Private ADB key generation failed: {}",
            output_text(&keygen)
        )
        .into());
    }
    let adb_log = File::create(dir.join("adb.log"))?;
    let mut adb_server = Command::new(&adb);
    adb_environment(&mut adb_server, &dir)
        .env("ADB_LOCAL_TRANSPORT_MAX_PORT", "0")
        .args([
            "-L",
            &format!("tcp:{adb_port}"),
            "--one-device",
            "appbox-disposable-emulator",
            "nodaemon",
            "server",
        ])
        .stdout(Stdio::from(adb_log.try_clone()?))
        .stderr(Stdio::from(adb_log));
    check()?;
    let adb_owner = builder.spawn(adb_server)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        check()?;
        if !process_group_running(&adb_owner, &id)? || Instant::now() >= deadline {
            return Err(format!(
                "Private ADB server did not start. {}",
                read_log_tail(&dir.join("adb.log"))
            )
            .into());
        }
        if owns_loopback_listener(&adb_owner, &id, adb_port)? {
            break;
        }
        thread::sleep(Duration::from_millis(75));
    }

    let emulator_log = File::create(dir.join("emulator.log"))?;
    let mut emulator_command = Command::new(&emulator);
    emulator_command
        .args([
            "-avd",
            &options.avd,
            "-read-only",
            "-no-snapshot",
            "-no-boot-anim",
            "-no-audio",
            "-no-window",
            "-gpu",
            &options.gpu,
            "-port",
            &emulator_port.to_string(),
        ])
        .stdout(Stdio::from(emulator_log.try_clone()?))
        .stderr(Stdio::from(emulator_log))
        .env("ANDROID_AVD_HOME", avd_home)
        .env("ANDROID_USER_HOME", dir.join(".android"))
        .env("ANDROID_EMULATOR_HOME", dir.join(".android"))
        .env("ANDROID_SDK_HOME", &dir)
        .env("ANDROID_ADB_SERVER_PORT", adb_port.to_string())
        .env("ANDROID_ADB_SERVER_ADDRESS", "127.0.0.1")
        .env_remove("ADB_SERVER_SOCKET")
        .env_remove("ADB_VENDOR_KEYS");
    // Find the conventional SDK before replacing HOME in the child.
    if let Some(sdk) = sdk_roots().find(|path| path.join("system-images").is_dir()) {
        let sdk = sdk.canonicalize()?;
        emulator_command
            .env("ANDROID_HOME", &sdk)
            .env("ANDROID_SDK_ROOT", &sdk);
    }
    check()?;
    let emulator_owner = builder.spawn(emulator_command)?;
    let device_port = emulator_port + 1;
    let serial = wait_for_android_boot(&adb, adb_port, device_port, &builder, &check)?;

    if let Some((_, application)) = project {
        let run = |args: &[&str], timeout| {
            check()?;
            if !owns_loopback_listener(&adb_owner, &id, adb_port)?
                || !owns_loopback_listener(&emulator_owner, &id, device_port)?
            {
                return Err("the session no longer owns its ADB endpoints".into());
            }
            let mut command = adb_client_command(&adb, adb_port, &dir);
            command.args(["-s", &serial]).args(args);
            timed_output_checked(command, timeout, None, &check)
        };
        install_apk(&application.apk, &run)?;
        launch_package(&application.package, &run)?;
    }
    check()?;
    builder.commit(json!({
        "id": id,
        "kind": "android",
        "project": project.map(|(name, _)| name),
        "serial": serial,
        "adb_port": adb_port,
        "device_port": device_port,
        "adb": adb,
        "processes": [process_json(&adb_owner), process_json(&emulator_owner)],
    }))?;
    Ok(id)
}

pub(crate) fn start_android_project(name: &str, mcp_owned: bool) -> Result<String> {
    let project = crate::projects::load_android_project(name)?;
    let owner = mcp_owned.then(current_android_owner).transpose()?;
    let options = parse_android_start(std::slice::from_ref(&project.avd))?;
    android_start(options, owner, Some((name, &project)), &|| Ok(()))
}

pub(crate) struct AndroidSession {
    id: String,
    dimensions: Cell<Option<(u32, u32)>>,
    next_check: Instant,
    running: bool,
}

impl AndroidSession {
    pub(crate) fn start(project: &str, check_cancel: impl Fn() -> Result<()>) -> Result<Self> {
        check_cancel()?;
        let application = crate::projects::load_android_project(project)?;
        let options = parse_android_start(std::slice::from_ref(&application.avd))?;
        let id = android_start(
            options,
            Some(current_android_owner()?),
            Some((project, &application)),
            &check_cancel,
        )?;
        let session = Self {
            id,
            dimensions: Cell::new(None),
            next_check: Instant::now(),
            running: true,
        };
        check_cancel()?;
        Ok(session)
    }

    fn png(&self) -> Result<Vec<u8>> {
        let png = android_screenshot_bytes(&self.id)?;
        let header = png
            .get(12..24)
            .filter(|header| header.starts_with(b"IHDR"))
            .ok_or("Android screenshot has no PNG dimensions")?;
        let width = u32::from_be_bytes(header[4..8].try_into()?);
        let height = u32::from_be_bytes(header[8..12].try_into()?);
        if width == 0 || height == 0 {
            return Err("Android screenshot has invalid dimensions".into());
        }
        self.dimensions.set(Some((width, height)));
        Ok(png)
    }

    pub(crate) fn screenshot(&self, jpeg: bool) -> Result<String> {
        let png = self.png()?;
        if !jpeg {
            return Ok(STANDARD.encode(png));
        }

        let mut command =
            Command::new(env::var_os("APPBOX_FFMPEG").unwrap_or_else(|| "ffmpeg".into()));
        command.args([
            "-loglevel",
            "error",
            "-threads",
            "1",
            "-f",
            "image2pipe",
            "-c:v",
            "png",
            "-i",
            "pipe:0",
            "-frames:v",
            "1",
            "-an",
            "-threads",
            "1",
            "-filter_threads",
            "1",
            "-c:v",
            "mjpeg",
            "-q:v",
            "5",
            "-f",
            "image2pipe",
            "pipe:1",
        ]);
        let output = timed_output_checked(command, COMMAND_TIMEOUT, Some(png), &check_interrupted)
            .map_err(|error| {
                format!("could not convert Android screenshot with ffmpeg: {error}")
            })?;
        if !output.status.success() || !output.stdout.starts_with(b"\xff\xd8") {
            return Err(format!(
                "Android screenshot conversion failed: {}",
                output_text(&output)
            )
            .into());
        }
        Ok(STANDARD.encode(output.stdout))
    }

    pub(crate) fn dimensions(&self) -> Result<(u32, u32)> {
        if self.dimensions.get().is_none() {
            self.png()?;
        }
        self.dimensions
            .get()
            .ok_or_else(|| "Android dimensions unavailable".into())
    }

    pub(crate) fn click(&self, x: u32, y: u32) -> Result<()> {
        self.input(&["tap", &x.to_string(), &y.to_string()])
    }

    pub(crate) fn drag(&self, x1: u32, y1: u32, x2: u32, y2: u32, duration_ms: u64) -> Result<()> {
        if duration_ms > 10_000 {
            return Err("Android swipe duration must be at most 10000 ms".into());
        }
        self.input(&[
            "swipe",
            &x1.to_string(),
            &y1.to_string(),
            &x2.to_string(),
            &y2.to_string(),
            &duration_ms.to_string(),
        ])
    }

    pub(crate) fn key(&self, key: &str) -> Result<()> {
        let code = match key {
            "Enter" => "KEYCODE_ENTER",
            "Backspace" => "KEYCODE_DEL",
            "Delete" => "KEYCODE_FORWARD_DEL",
            "Tab" => "KEYCODE_TAB",
            "Escape" => "KEYCODE_ESCAPE",
            "Back" => "KEYCODE_BACK",
            "Home" => "KEYCODE_HOME",
            "ArrowLeft" => "KEYCODE_DPAD_LEFT",
            "ArrowRight" => "KEYCODE_DPAD_RIGHT",
            "ArrowUp" => "KEYCODE_DPAD_UP",
            "ArrowDown" => "KEYCODE_DPAD_DOWN",
            " " => "KEYCODE_SPACE",
            _ => return Err("unsupported Android key".into()),
        };
        self.input(&["keyevent", code])
    }

    pub(crate) fn type_text(&self, mut text: &str) -> Result<()> {
        if !text.bytes().all(|byte| (b' '..=b'~').contains(&byte)) {
            return Err("Android keyboard text must contain only printable ASCII".into());
        }
        // Android's input command interprets %s as a space, so pass a literal
        // percent and the following s in separate invocations.
        while let Some(index) = text.find("%s") {
            self.type_chunk(&text[..=index])?;
            text = &text[index + 1..];
        }
        if !text.is_empty() {
            self.type_chunk(text)?;
        }
        Ok(())
    }

    fn type_chunk(&self, text: &str) -> Result<()> {
        let escaped = text.replace(' ', "%s").replace('\'', "'\\''");
        self.input(&["text", &format!("'{escaped}'")])
    }

    fn input(&self, args: &[&str]) -> Result<()> {
        let mut command = vec!["shell", "input"];
        command.extend(args);
        let output = android_adb_command(&self.id, &command, COMMAND_TIMEOUT)?;
        if !output.status.success() {
            return Err(format!("Android input failed: {}", output_text(&output)).into());
        }
        Ok(())
    }

    pub(crate) fn running(&mut self) -> bool {
        let now = Instant::now();
        if self.running && now >= self.next_check {
            self.running = load_session(&self.id, Some("android"))
                .and_then(|session| require_running(&session, &process_list(&session)?, &self.id))
                .is_ok();
            self.next_check = now + Duration::from_secs(1);
        }
        self.running
    }

    pub(crate) fn stop(&mut self) -> Result<()> {
        if !self.id.is_empty() {
            stop_session(&self.id, Some("android"), true)?;
            self.id.clear();
            self.running = false;
        }
        Ok(())
    }
}

impl Drop for AndroidSession {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn current_android_owner() -> Result<(u32, u64)> {
    let owner = std::process::id();
    let start_ticks = read_process_stat(owner)?
        .ok_or("could not identify Android session owner process")?
        .start_ticks;
    Ok((owner, start_ticks))
}

pub(crate) fn android_record(id: &str, seconds: u32) -> Result<PathBuf> {
    let dir = session_dir(id)?;
    let _lock = lock_file(&dir.join("lock"))?;
    android_recording_device(id)?;
    crate::android_recording::start(id, &dir, seconds)
}

pub(crate) fn android_finish(id: &str) -> Result<Option<PathBuf>> {
    let dir = session_dir(id)?;
    let _lock = lock_file(&dir.join("lock"))?;
    load_session(id, Some("android"))?;
    crate::android_recording::finish(id, &dir)
}

fn android_recording_device(id: &str) -> Result<Command> {
    let dir = session_dir(id)?;
    let session = load_session(id, Some("android"))?;
    verify_android_ports(&session, &process_list(&session)?, id)?;
    let mut command = Command::new(path_field(&session, "adb")?);
    adb_environment(&mut command, &dir).args([
        "-H",
        "127.0.0.1",
        "-P",
        &u16_field(&session, "adb_port")?.to_string(),
        "-s",
        string_field(&session, "serial")?,
    ]);
    Ok(command)
}

fn spawn_android_owner_watch(id: &str, owner: u32, start_ticks: u64) -> Result<()> {
    let executable = env::current_exe()?;
    let mut command = Command::new(executable);
    command
        .args([
            "platform",
            "android",
            "watch",
            id,
            &owner.to_string(),
            &start_ticks.to_string(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    reap_child(command.spawn()?);
    Ok(())
}

fn reap_child(mut child: std::process::Child) {
    thread::spawn(move || {
        let _ = child.wait();
    });
}

fn watch_mcp_owner(id: &str, owner: u32, start_ticks: u64) -> Result<()> {
    loop {
        let Ok(dir) = session_dir(id) else {
            return Ok(());
        };
        if !dir.exists() {
            return Ok(());
        }
        let owner_alive = read_process_stat(owner)?.is_some_and(|stat| {
            stat.start_ticks == start_ticks && !matches!(stat.state, 'Z' | 'X')
        });
        if !owner_alive {
            let startup_guard = loop {
                if !dir.exists() {
                    return Ok(());
                }
                if let Ok(lock) = startup_lock() {
                    break lock;
                }
                thread::sleep(Duration::from_millis(100));
            };
            if !dir.exists() {
                return Ok(());
            }
            if !dir.join("session.json").is_file() {
                return recover_incomplete_session(id);
            }
            drop(startup_guard);
            if let Err(error) = stop_session(id, Some("android"), true)
                && dir.exists()
            {
                return Err(error);
            }
            return Ok(());
        }
        thread::sleep(Duration::from_secs(1));
    }
}

pub(crate) fn android_install(id: &str, apk: &Path) -> Result<()> {
    install_apk(apk, &|args, timeout| android_adb_command(id, args, timeout))
}

pub(crate) fn android_launch(id: &str, package: &str) -> Result<()> {
    launch_package(package, &|args, timeout| {
        android_adb_command(id, args, timeout)
    })
}

fn install_apk(apk: &Path, run: &impl Fn(&[&str], Duration) -> Result<Output>) -> Result<()> {
    let apk = apk
        .canonicalize()
        .map_err(|error| format!("cannot access APK {}: {error}", apk.display()))?;
    if !apk.is_file() {
        return Err("APK path must refer to a regular file".into());
    }
    let output = run(
        &[
            "install",
            "--no-incremental",
            "-r",
            apk.to_str().ok_or("APK path must be UTF-8")?,
        ],
        Duration::from_secs(120),
    )?;
    if !output.status.success() {
        return Err(format!("APK installation failed: {}", output_text(&output)).into());
    }
    Ok(())
}

fn launch_package(package: &str, run: &impl Fn(&[&str], Duration) -> Result<Output>) -> Result<()> {
    if !valid_package_name(package) {
        return Err("package must be a valid dotted Android package name".into());
    }
    let resolved = run(
        &[
            "shell",
            "cmd",
            "package",
            "resolve-activity",
            "--brief",
            "-a",
            "android.intent.action.MAIN",
            "-c",
            "android.intent.category.LAUNCHER",
            "-p",
            package,
        ],
        COMMAND_TIMEOUT,
    )?;
    let candidates = String::from_utf8_lossy(&resolved.stdout);
    let component = candidates.lines().map(str::trim).find(|line| {
        line.split_once('/').is_some_and(|(owner, activity)| {
            owner == package
                && !activity.is_empty()
                && activity
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'$'))
        })
    });
    let component = component
        .filter(|_| resolved.status.success())
        .ok_or_else(|| {
            format!(
                "Android Launcher Activity could not be resolved: {}",
                output_text(&resolved)
            )
        })?;
    // Component names may contain a literal dollar sign. Quote for the device shell.
    let component = format!("'{component}'");
    let output = run(
        &["shell", "am", "start", "-W", "-n", &component],
        COMMAND_TIMEOUT,
    )?;
    if !output.status.success()
        || !String::from_utf8_lossy(&output.stdout)
            .lines()
            .any(|line| line.trim() == "Status: ok")
    {
        return Err(format!("Android app launch failed: {}", output_text(&output)).into());
    }
    Ok(())
}

pub(crate) fn valid_package_name(package: &str) -> bool {
    let mut segments = package.split('.');
    segments.all(|segment| {
        !segment.is_empty()
            && segment.as_bytes()[0].is_ascii_alphabetic()
            && segment
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    }) && package.contains('.')
}

fn android_adb_command(id: &str, args: &[&str], timeout: Duration) -> Result<Output> {
    let dir = session_dir(id)?;
    let _lock = lock_file(&dir.join("lock"))?;
    let session = load_session(id, Some("android"))?;
    let adb = path_field(&session, "adb")?;
    let port = u16_field(&session, "adb_port")?;
    let serial = string_field(&session, "serial")?;
    verify_android_ports(&session, &process_list(&session)?, id)?;
    adb_device_output(&adb, port, &dir, serial, args, timeout)
}

fn adb_device_output(
    adb: &Path,
    port: u16,
    dir: &Path,
    serial: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<Output> {
    let mut adb_args = vec!["-s", serial];
    adb_args.extend_from_slice(args);
    adb_output(adb, port, dir, &adb_args, timeout)
}

fn wait_for_android_boot(
    adb: &Path,
    port: u16,
    device_port: u16,
    builder: &SessionBuilder,
    check: &impl Fn() -> Result<()>,
) -> Result<String> {
    let [server, emulator] = builder.processes.as_slice() else {
        return Err("invalid Android startup process count".into());
    };
    let emulator_serial = format!("emulator-{}", device_port - 1);
    let tcp_serial = format!("127.0.0.1:{device_port}");
    let run = |args: &[&str], timeout| {
        let mut command = adb_client_command(adb, port, &builder.dir);
        command.args(args);
        timed_output_checked(command, timeout, None, check)
    };
    let deadline = Instant::now() + BOOT_TIMEOUT;
    while Instant::now() < deadline {
        check()?;
        if !verify_processes(&builder.processes, &builder.id)? {
            break;
        }
        if owns_loopback_listener(server, &builder.id, port)?
            && owns_loopback_listener(emulator, &builder.id, device_port)?
        {
            let listed = run(&["devices"], Duration::from_secs(2));
            check()?;
            let registered = listed.is_ok_and(|output| {
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout)
                        .lines()
                        .any(|line| line.split_whitespace().next() == Some(&emulator_serial))
            });
            let serial = if registered {
                &emulator_serial
            } else {
                let _ = run(&["connect", &tcp_serial], Duration::from_secs(2));
                check()?;
                &tcp_serial
            };
            let output = run(
                &["-s", serial, "shell", "getprop", "sys.boot_completed"],
                Duration::from_secs(3),
            );
            check()?;
            if output
                .is_ok_and(|output| output.status.success() && output.stdout.trim_ascii() == b"1")
            {
                return Ok(serial.clone());
            }
        }
        for _ in 0..10 {
            check()?;
            thread::sleep(Duration::from_millis(100));
        }
    }
    Err(format!(
        "Android emulator stopped or failed to finish boot. Boot timeout: {} seconds. {} {}",
        BOOT_TIMEOUT.as_secs(),
        read_log_tail(&builder.dir.join("emulator.log")),
        read_log_tail(&builder.dir.join("adb.log"))
    )
    .into())
}

fn vm_start(options: VmStartOptions) -> Result<()> {
    if env::consts::ARCH != "x86_64" {
        return Err("QEMU sessions currently require an x86_64 Linux host".into());
    }
    let qemu = qemu_binary().ok_or_else(|| format!("QEMU for host architecture {} is missing. Install QEMU and rerun `appbox platform check vm`.", env::consts::ARCH))?;
    let qemu_img = qemu_img_binary().ok_or(
        "qemu-img is missing. Install QEMU image tools and rerun `appbox platform check vm`.",
    )?;
    ensure_kvm_available()?;
    let image = options.image.canonicalize().map_err(|error| {
        format!(
            "cannot read VM disk image {}: {error}",
            options.image.display()
        )
    })?;
    if !image.is_file() {
        return Err(format!("VM disk image is not a regular file: {}", image.display()).into());
    }
    let image_format = inspect_image_format(&qemu_img, &image)?;
    let render_node = if options.gpu {
        Some(available_gpu().ok_or("--gpu requires an accessible /dev/dri/renderD* device")?)
    } else {
        None
    };
    ensure_pidfds()?;
    let _signals = StartupSignals::install()?;
    let _lock = startup_lock()?;
    recover_incomplete_sessions()?;
    let vnc_port = (5901..=6099)
        .find(|port| TcpListener::bind(("127.0.0.1", *port)).is_ok())
        .ok_or("no free QEMU viewer port in 5901..6099")?;
    let id = unique_id("vm")?;
    let dir = create_session_dir(&id)?;
    let mut builder = SessionBuilder::new(id.clone(), dir.clone());
    let overlay = dir.join("overlay.qcow2");
    if overlay.to_str().is_none() || image.to_str().is_none() {
        return Err("QEMU image and session paths must be UTF-8".into());
    }
    create_overlay(&qemu_img, &image, &image_format, &overlay)?;

    let mut command = Command::new(&qemu);
    let arguments = qemu_arguments(
        &id,
        &overlay,
        options.memory_mib,
        options.cpus,
        vnc_port,
        render_node.as_deref(),
    );
    command
        .args(arguments)
        .stdout(Stdio::null())
        .stderr(Stdio::from(File::create(dir.join("qemu.log"))?));
    let owner = builder.spawn(command)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        check_interrupted()?;
        if !process_group_running(&owner, &id)? || Instant::now() >= deadline {
            return Err(format!(
                "QEMU did not open its loopback viewer. {}",
                read_log_tail(&dir.join("qemu.log"))
            )
            .into());
        }
        if owns_loopback_listener(&owner, &id, vnc_port)? {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    let metadata = json!({
        "id": id,
        "kind": "vm",
        "image": image,
        "overlay": overlay,
        "vnc_port": vnc_port,
        "gpu": options.gpu,
        "processes": [process_json(&owner)],
    });
    builder.commit(metadata)?;
    println!("SESSION_ID={id}");
    println!("VIEWER=vnc://127.0.0.1:{vnc_port}");
    println!("Overlay disk: {}", overlay.display());
    println!("Stop with: appbox platform vm stop {id}");
    Ok(())
}

fn qemu_arguments(
    id: &str,
    overlay: &Path,
    memory_mib: u32,
    cpus: u32,
    vnc_port: u16,
    render_node: Option<&Path>,
) -> Vec<String> {
    let mut arguments = vec![
        "-name".to_owned(),
        format!("appbox-{id}"),
        "-machine".to_owned(),
        "q35,accel=kvm".to_owned(),
        "-cpu".to_owned(),
        "host".to_owned(),
        "-m".to_owned(),
        memory_mib.to_string(),
        "-smp".to_owned(),
        cpus.to_string(),
        "-drive".to_owned(),
        format!(
            "file={},if=virtio,format=qcow2",
            overlay.to_string_lossy().replace(',', ",,")
        ),
        "-nic".to_owned(),
        "none".to_owned(),
        "-vnc".to_owned(),
        format!("127.0.0.1:{}", vnc_port - 5900),
    ];
    if let Some(render_node) = render_node {
        arguments.extend([
            "-vga".to_owned(),
            "none".to_owned(),
            "-device".to_owned(),
            "virtio-vga-gl".to_owned(),
            "-display".to_owned(),
            format!("egl-headless,rendernode={}", render_node.display()),
        ]);
    } else {
        arguments.extend([
            "-display".to_owned(),
            "none".to_owned(),
            "-vga".to_owned(),
            "virtio".to_owned(),
        ]);
    }
    arguments
}

fn ensure_kvm_available() -> Result<()> {
    match open_kvm() {
        Ok(()) => Ok(()),
        Err(error) => Err(format!("KVM is unavailable: cannot open {KVM_DEVICE}: {error}. Check host virtualization support and the current user's device permissions. Run `appbox platform check vm` for diagnostics.").into()),
    }
}

fn inspect_image_format(qemu_img: &Path, image: &Path) -> Result<String> {
    let output = command_output(
        qemu_img,
        &["info", "--output=json", &image.to_string_lossy()],
        COMMAND_TIMEOUT,
    )?;
    if !output.status.success() {
        return Err(format!(
            "qemu-img could not inspect {}: {}",
            image.display(),
            output_text(&output)
        )
        .into());
    }
    let info: Value = serde_json::from_slice(&output.stdout)?;
    let format = info["format"]
        .as_str()
        .ok_or("qemu-img did not report a disk format")?;
    if !matches!(format, "raw" | "qcow2")
        || !info["backing-filename"].is_null()
        || !info["format-specific"]["data"]["data-file"].is_null()
    {
        return Err("VM base image must be a standalone raw or qcow2 file".into());
    }
    Ok(format.to_owned())
}

fn create_overlay(qemu_img: &Path, base: &Path, base_format: &str, overlay: &Path) -> Result<()> {
    let output = command_output(
        qemu_img,
        &[
            "create",
            "-f",
            "qcow2",
            "-F",
            base_format,
            "-b",
            &base.to_string_lossy(),
            &overlay.to_string_lossy(),
        ],
        COMMAND_TIMEOUT,
    )?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "could not create disposable QEMU overlay: {}",
            output_text(&output)
        )
        .into())
    }
}

fn android_screenshot(id: &str, output_path: &Path) -> Result<()> {
    fs::write(output_path, android_screenshot_bytes(id)?)?;
    Ok(())
}

fn android_screenshot_bytes(id: &str) -> Result<Vec<u8>> {
    let output = android_adb_command(id, &["exec-out", "screencap", "-p"], COMMAND_TIMEOUT)?;
    if !output.status.success() {
        return Err(format!("adb screenshot failed: {}", output_text(&output)).into());
    }
    if !output.stdout.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("adb returned an invalid PNG screenshot".into());
    }
    Ok(output.stdout)
}

fn android_tap(id: &str, x: &str, y: &str) -> Result<()> {
    let x = x
        .parse::<u32>()
        .map_err(|_| "tap X must be a non-negative integer")?;
    let y = y
        .parse::<u32>()
        .map_err(|_| "tap Y must be a non-negative integer")?;
    let dir = session_dir(id)?;
    let _lock = lock_file(&dir.join("lock"))?;
    let session = load_session(id, Some("android"))?;
    let adb = path_field(&session, "adb")?;
    let port = u16_field(&session, "adb_port")?;
    let serial = string_field(&session, "serial")?;
    verify_android_ports(&session, &process_list(&session)?, id)?;
    let x = x.to_string();
    let y = y.to_string();
    let output = adb_output(
        &adb,
        port,
        &dir,
        &["-s", serial, "shell", "input", "tap", &x, &y],
        COMMAND_TIMEOUT,
    )?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!("adb tap failed: {}", output_text(&output)).into())
    }
}

fn verify_android_ports(session: &Value, processes: &[OwnedProcess], id: &str) -> Result<()> {
    require_running(session, processes, id)?;
    if !owns_loopback_listener(&processes[0], id, u16_field(session, "adb_port")?)?
        || !owns_loopback_listener(&processes[1], id, u16_field(session, "device_port")?)?
    {
        return Err("the session no longer owns its ADB endpoints".into());
    }
    Ok(())
}

fn adb_environment<'a>(command: &'a mut Command, dir: &Path) -> &'a mut Command {
    command
        .env("HOME", dir)
        .env("ANDROID_USER_HOME", dir.join(".android"))
        .env("ANDROID_ADB_LOG_PATH", dir.join("adb-internal.log"))
        .env("TMPDIR", dir)
        .env("ADB_USB", "0")
        .env("ADB_MDNS", "0")
        .env("ADB_MDNS_AUTO_CONNECT", "0")
        .env("ADB_REJECT_KILL_SERVER", "1")
        .env_remove("ADB_SERVER_SOCKET")
        .env_remove("ADB_VENDOR_KEYS")
}

fn adb_output(
    adb: &Path,
    port: u16,
    dir: &Path,
    arguments: &[&str],
    timeout: Duration,
) -> Result<Output> {
    let mut command = adb_client_command(adb, port, dir);
    command.args(arguments);
    timed_output(command, timeout)
}

fn adb_client_command(adb: &Path, port: u16, dir: &Path) -> Command {
    let mut command = Command::new(adb);
    adb_environment(&mut command, dir).args(["-H", "127.0.0.1", "-P", &port.to_string()]);
    command
}

fn command_output(program: &Path, arguments: &[&str], timeout: Duration) -> Result<Output> {
    let mut command = Command::new(program);
    command.args(arguments);
    timed_output(command, timeout)
}

fn timed_output(command: Command, timeout: Duration) -> Result<Output> {
    timed_output_checked(command, timeout, None, &check_interrupted)
}

fn timed_output_checked(
    mut command: Command,
    timeout: Duration,
    input: Option<Vec<u8>>,
    check: &impl Fn() -> Result<()>,
) -> Result<Output> {
    check()?;
    let program = PathBuf::from(command.get_program());
    let mut child = command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let input_writer = input
        .zip(child.stdin.take())
        .map(|(bytes, mut stdin)| thread::spawn(move || stdin.write_all(&bytes)));
    let mut stdout = child
        .stdout
        .take()
        .ok_or("failed to capture command stdout")?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or("failed to capture command stderr")?;
    let stdout_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    let stderr_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).map(|_| bytes)
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let cancellation = check();
        if cancellation.is_err() || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            cancellation?;
            return Err(format!(
                "{} timed out after {} seconds",
                program.display(),
                timeout.as_secs()
            )
            .into());
        }
        thread::sleep(Duration::from_millis(25));
    };
    if let Some(writer) = input_writer {
        let result = writer.join().map_err(|_| "command stdin writer panicked")?;
        if status.success() {
            result?;
        }
    }
    let stdout = stdout_reader
        .join()
        .map_err(|_| "command stdout reader panicked")??;
    let stderr = stderr_reader
        .join()
        .map_err(|_| "command stderr reader panicked")??;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn output_text(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    match (stdout.is_empty(), stderr.is_empty()) {
        (true, true) => format!("exit status {}", output.status),
        (false, true) => stdout,
        (true, false) => stderr,
        (false, false) => format!("{stdout}; {stderr}"),
    }
}

fn list_sessions() -> Result<()> {
    println!("SESSION_ID\tKIND\tSTATUS\tVIEWER");
    let root = state_root(false)?;
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let mut sessions = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() || fs::symlink_metadata(&path)?.file_type().is_symlink() {
            continue;
        }
        let Ok(session) = read_session_file(&path.join("session.json")) else {
            continue;
        };
        let Some(id) = session["id"].as_str() else {
            continue;
        };
        if !valid_session_id(id) || path.file_name().and_then(|name| name.to_str()) != Some(id) {
            continue;
        }
        let kind = session["kind"].as_str().unwrap_or("unknown");
        let status = match process_list(&session)
            .and_then(|processes| require_running(&session, &processes, id))
        {
            Ok(()) => "running",
            Err(_) => "stale-or-unverified",
        };
        let viewer = match (status, session["vnc_port"].as_u64()) {
            ("running", Some(port)) => format!("vnc://127.0.0.1:{port}"),
            _ => "-".to_owned(),
        };
        sessions.push((id.to_owned(), kind.to_owned(), status.to_owned(), viewer));
    }
    sessions.sort_by(|left, right| left.0.cmp(&right.0));
    for (id, kind, status, viewer) in sessions {
        println!("{id}\t{kind}\t{status}\t{viewer}");
    }
    Ok(())
}

fn stop_session(id: &str, expected_kind: Option<&str>, blocking: bool) -> Result<()> {
    let dir = session_dir(id)?;
    let lock = open_lock_file(&dir.join("lock"))?;
    if blocking {
        lock.lock()?;
    } else {
        lock.try_lock()?;
    }
    let session = load_session(id, expected_kind)?;
    let processes = process_list(&session)?;
    let recorded_boot = string_field(&session, "boot_id")?;
    if recorded_boot == boot_id()? {
        // Validate every process group before stopping any component.
        for process in &processes {
            owned_group(process, id)?;
        }
        if session["kind"] == "android"
            && let Err(error) = crate::android_recording::finish(id, &dir)
        {
            eprintln!("appbox: could not finish Android recording for {id}: {error}");
        }
        for process in processes.iter().rev() {
            terminate_group(process, id)?;
        }
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

fn load_session(id: &str, expected_kind: Option<&str>) -> Result<Value> {
    if !valid_session_id(id) {
        return Err("invalid platform session ID".into());
    }
    let dir = session_dir(id)?;
    let session = read_session_file(&dir.join("session.json"))?;
    if session["id"].as_str() != Some(id) {
        return Err("session record ID does not match the requested session".into());
    }
    if let Some(expected_kind) = expected_kind
        && session["kind"].as_str() != Some(expected_kind)
    {
        return Err(format!("session {id} is not a {expected_kind} session").into());
    }
    Ok(session)
}

fn session_dir(id: &str) -> Result<PathBuf> {
    if !valid_session_id(id) {
        return Err("invalid platform session ID".into());
    }
    let root = state_root(false)?;
    let path = root.join(id);
    let metadata = fs::symlink_metadata(&path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            format!("platform session {id} was not found")
        } else {
            format!("cannot inspect platform session {id}: {error}")
        }
    })?;
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        return Err("platform session path is not a managed directory".into());
    }
    Ok(path)
}

fn valid_session_id(id: &str) -> bool {
    let Some((prefix, suffix)) = id.split_once('-') else {
        return false;
    };
    matches!(prefix, "android" | "vm")
        && suffix.len() == 16
        && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn state_root(create: bool) -> Result<PathBuf> {
    let base = if let Some(state) = env::var_os("XDG_STATE_HOME") {
        PathBuf::from(state)
    } else {
        PathBuf::from(env::var_os("HOME").ok_or("HOME is not set")?).join(".local/state")
    };
    if !base.is_absolute() {
        return Err("platform state location must be an absolute path".into());
    }
    let root = base.join("appbox/platform");
    if create {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)?;
    }
    match fs::symlink_metadata(&root) {
        Ok(metadata)
            if metadata.is_dir()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.mode() & 0o077 == 0 => {}
        Err(error) if !create && error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
        Ok(_) => {
            return Err(
                "platform state directory must be private and owned by the current user".into(),
            );
        }
    }
    Ok(root)
}

fn startup_lock() -> Result<File> {
    lock_file(&state_root(true)?.join("start.lock"))
}

fn recover_incomplete_sessions() -> Result<()> {
    let root = state_root(false)?;
    let Ok(entries) = fs::read_dir(&root) else {
        return Ok(());
    };
    for entry in entries {
        let entry = entry?;
        let id = entry.file_name().to_string_lossy().into_owned();
        if !valid_session_id(&id) {
            continue;
        }
        if let Err(error) = recover_incomplete_session(&id) {
            eprintln!("appbox platform: could not recover {id}: {error}");
        }
    }
    Ok(())
}

fn recover_incomplete_session(id: &str) -> Result<()> {
    let path = session_dir(id)?;
    if fs::symlink_metadata(path.join("session.json")).is_ok() {
        return Ok(());
    }
    let startup_file = path.join("starting.json");
    let startup = match read_session_file(&startup_file) {
        Ok(startup) if startup["id"].as_str() == Some(id) => startup,
        Ok(_) => return Err(format!("invalid startup ownership record for {id}").into()),
        Err(error) if startup_file.exists() => return Err(error),
        Err(_) => return Ok(()),
    };
    if startup["boot_id"].as_str() == Some(&boot_id()?) {
        let mut processes: BTreeMap<_, _> = processes_marked_for_session(id)?
            .into_iter()
            .map(|process| (process.pid, process))
            .collect();
        for process in startup_process_list(&startup)? {
            processes.insert(process.pid, process);
        }
        for process in processes.values().rev() {
            terminate_group(process, id)?;
        }
    }
    fs::remove_dir_all(path)?;
    Ok(())
}

fn startup_process_list(startup: &Value) -> Result<Vec<OwnedProcess>> {
    let items = startup["processes"]
        .as_array()
        .ok_or("startup process list is missing")?;
    let mut processes = Vec::new();
    for item in items {
        let pid = u32::try_from(item["pid"].as_u64().ok_or("startup PID is invalid")?)?;
        let start_ticks = item["start_ticks"]
            .as_u64()
            .ok_or("startup process start time is invalid")?;
        if pid <= 1
            || pid > i32::MAX as u32
            || processes.iter().any(|p: &OwnedProcess| p.pid == pid)
        {
            return Err("invalid startup process identity".into());
        }
        processes.push(OwnedProcess { pid, start_ticks });
    }
    Ok(processes)
}

fn processes_marked_for_session(id: &str) -> Result<Vec<OwnedProcess>> {
    let marker = format!("{SESSION_ENV}={id}");
    let mut processes = BTreeMap::new();
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let Some(stat) = read_process_stat(pid)? else {
            continue;
        };
        let environment = match fs::read(format!("/proc/{pid}/environ")) {
            Ok(environment) => environment,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        if !environment
            .split(|byte| *byte == 0)
            .any(|item| item == marker.as_bytes())
            || stat.process_group <= 1
            || stat.process_group != stat.session_id
        {
            continue;
        }
        let leader_start = read_process_stat(stat.process_group)?
            .map(|leader| leader.start_ticks)
            .unwrap_or(0);
        processes.insert(
            stat.process_group,
            OwnedProcess {
                pid: stat.process_group,
                start_ticks: leader_start,
            },
        );
    }
    Ok(processes.into_values().collect())
}

fn open_lock_file(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err("invalid platform lock file".into());
    }
    Ok(file)
}

fn lock_file(path: &Path) -> Result<File> {
    let file = open_lock_file(path)?;
    file.try_lock().map_err(|error| {
        format!("platform operation is busy or its lock could not be acquired: {error}")
    })?;
    Ok(file)
}

fn create_session_dir(id: &str) -> Result<PathBuf> {
    let root = state_root(true)?;
    let dir = root.canonicalize()?.join(id);
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    Ok(dir)
}

fn unique_id(kind: &str) -> Result<String> {
    let uuid = fs::read_to_string("/proc/sys/kernel/random/uuid")?;
    let compact = uuid.trim().replace('-', "");
    Ok(format!("{kind}-{}", &compact[..16]))
}

fn choose_ephemeral_port() -> Result<u16> {
    Ok(TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port())
}

fn choose_emulator_port(requested: Option<u16>) -> Result<u16> {
    if let Some(port) = requested {
        if emulator_port_available(port) {
            return Ok(port);
        }
        return Err(format!(
            "Android emulator console/ADB ports {port}/{} are already in use",
            port + 1
        )
        .into());
    }
    for port in EMULATOR_PORTS.step_by(2) {
        if emulator_port_available(port) {
            return Ok(port);
        }
    }
    Err("no free Android emulator console/ADB port pair found in 5554..5585".into())
}

fn emulator_port_available(port: u16) -> bool {
    TcpListener::bind(("127.0.0.1", port)).is_ok()
        && TcpListener::bind(("127.0.0.1", port + 1)).is_ok()
}

fn process_json(process: &OwnedProcess) -> Value {
    json!({"pid": process.pid, "start_ticks": process.start_ticks})
}

fn process_list(session: &Value) -> Result<Vec<OwnedProcess>> {
    let items = session["processes"]
        .as_array()
        .ok_or("session process list is missing")?;
    let count = match session["kind"].as_str() {
        Some("android") => 2,
        Some("vm") => 1,
        _ => return Err("invalid platform session kind".into()),
    };
    if items.len() != count {
        return Err("invalid session process count".into());
    }
    let mut processes = Vec::new();
    for item in items {
        let pid = u32::try_from(item["pid"].as_u64().ok_or("session PID is invalid")?)?;
        if pid <= 1
            || pid > i32::MAX as u32
            || processes.iter().any(|p: &OwnedProcess| p.pid == pid)
        {
            return Err("invalid session process identity".into());
        }
        processes.push(OwnedProcess {
            pid,
            start_ticks: item["start_ticks"]
                .as_u64()
                .ok_or("session process start time is invalid")?,
        });
    }
    Ok(processes)
}

fn boot_id() -> Result<String> {
    Ok(fs::read_to_string("/proc/sys/kernel/random/boot_id")?
        .trim()
        .to_owned())
}

fn require_running(session: &Value, processes: &[OwnedProcess], id: &str) -> Result<()> {
    if session["boot_id"].as_str() != Some(&boot_id()?) || !verify_processes(processes, id)? {
        return Err(format!("session {id} is no longer running").into());
    }
    Ok(())
}

fn verify_processes(processes: &[OwnedProcess], id: &str) -> Result<bool> {
    for process in processes {
        if !process_group_running(process, id)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn process_group_running(owner: &OwnedProcess, id: &str) -> Result<bool> {
    Ok(!owned_group(owner, id)?.is_empty())
}

fn open_pidfd(pid: u32) -> std::io::Result<OwnedFd> {
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

fn ensure_pidfds() -> Result<()> {
    open_pidfd(std::process::id()).map_err(|error| {
        format!("platform session ownership requires Linux pidfd support: {error}")
    })?;
    Ok(())
}

fn owned_group(owner: &OwnedProcess, id: &str) -> Result<Vec<(u32, OwnedFd)>> {
    if read_process_stat(owner.pid)?.is_some_and(|stat| stat.start_ticks != owner.start_ticks) {
        return Ok(Vec::new());
    }
    let marker = format!("{SESSION_ENV}={id}");
    let mut verified = false;
    let mut members = Vec::new();
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let Some(stat) = read_process_stat(pid)? else {
            continue;
        };
        if stat.process_group != owner.pid
            || stat.session_id != owner.pid
            || matches!(stat.state, 'Z' | 'X')
        {
            continue;
        }
        let fd = match open_pidfd(pid) {
            Ok(fd) => fd,
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => continue,
            Err(error) => {
                return Err(format!("cannot open a process handle for {pid}: {error}").into());
            }
        };
        let Some(current) = read_process_stat(pid)? else {
            continue;
        };
        if current.start_ticks != stat.start_ticks
            || current.process_group != owner.pid
            || current.session_id != owner.pid
            || matches!(current.state, 'Z' | 'X')
        {
            continue;
        }
        if pid == owner.pid && current.start_ticks != owner.start_ticks {
            return Ok(Vec::new());
        }
        match fs::read(format!("/proc/{pid}/environ")) {
            Ok(environment)
                if environment
                    .split(|byte| *byte == 0)
                    .any(|item| item == marker.as_bytes()) =>
            {
                verified = true;
            }
            Ok(_) if pid == owner.pid && !environment_unavailable(pid)? => {
                return Err(format!("process {pid} is not owned by this AppBox session").into());
            }
            Ok(_) => (),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
                ) => {}
            Err(error) => return Err(error.into()),
        }
        members.push((pid, fd));
    }
    if read_process_stat(owner.pid)?.is_some_and(|stat| stat.start_ticks != owner.start_ticks) {
        return Ok(Vec::new());
    }
    if !members.is_empty() && !verified {
        return Err(format!("cannot verify ownership of process group {}", owner.pid).into());
    }
    Ok(members)
}

fn environment_unavailable(pid: u32) -> Result<bool> {
    Ok(read_process_stat(pid)?.is_none_or(|stat| matches!(stat.state, 'Z' | 'X')))
}

fn owns_loopback_listener(owner: &OwnedProcess, id: &str, port: u16) -> Result<bool> {
    let address = format!("0100007F:{port:04X}");
    let table = fs::read_to_string("/proc/net/tcp")?;
    let inodes: Vec<_> = table
        .lines()
        .skip(1)
        .filter_map(|line| {
            let columns: Vec<_> = line.split_whitespace().collect();
            (columns.get(1) == Some(&address.as_str()) && columns.get(3) == Some(&"0A"))
                .then(|| columns.get(9))
                .flatten()
                .map(|inode| format!("socket:[{inode}]"))
        })
        .collect();
    if inodes.is_empty() {
        return Ok(false);
    }
    for (pid, _handle) in owned_group(owner, id)? {
        let entries = match fs::read_dir(format!("/proc/{pid}/fd")) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for entry in entries.flatten() {
            if let Ok(target) = fs::read_link(entry.path())
                && inodes.iter().any(|inode| target == Path::new(inode))
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn read_process_stat(pid: u32) -> Result<Option<ProcessStat>> {
    let contents = match fs::read(format!("/proc/{pid}/stat")) {
        Ok(contents) => contents,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    Ok(parse_process_stat(&String::from_utf8_lossy(&contents)))
}

fn parse_process_stat(contents: &str) -> Option<ProcessStat> {
    let after_name = contents.rsplit_once(')')?.1.trim();
    let fields = after_name.split_whitespace().collect::<Vec<_>>();
    Some(ProcessStat {
        state: fields.first()?.chars().next()?,
        process_group: fields.get(2)?.parse().ok()?,
        session_id: fields.get(3)?.parse().ok()?,
        start_ticks: fields.get(19)?.parse().ok()?,
    })
}

fn terminate_group(owner: &OwnedProcess, id: &str) -> Result<()> {
    for (signal, grace) in [(libc::SIGTERM, 5), (libc::SIGKILL, 2)] {
        let members = owned_group(owner, id)?;
        if members.is_empty() {
            return Ok(());
        }
        for (_, member) in members {
            let result = unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    member.as_raw_fd(),
                    signal,
                    std::ptr::null::<libc::siginfo_t>(),
                    0u32,
                )
            };
            if result < 0 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    return Err(error.into());
                }
            }
        }
        let deadline = Instant::now() + Duration::from_secs(grace);
        while Instant::now() < deadline {
            // Exiting processes can briefly deny reads of /proc/PID/environ.
            // Recheck before escalation, and never signal an unverified group.
            match process_group_running(owner, id) {
                Ok(false) => return Ok(()),
                Ok(true) => (),
                Err(error) if Instant::now() + Duration::from_millis(100) >= deadline => {
                    return Err(error);
                }
                Err(_) => (),
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
    Err(format!("managed process group {} did not stop", owner.pid).into())
}

fn read_session_file(path: &Path) -> Result<Value> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        return Err("platform session metadata must be a private regular file".into());
    }
    Ok(serde_json::from_reader(file)?)
}

fn write_json_atomic(path: &Path, value: &Value) -> Result<()> {
    let temp = path.with_extension("tmp");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    file.write_all(&serde_json::to_vec_pretty(value)?)?;
    file.sync_all()?;
    fs::rename(temp, path)?;
    Ok(())
}

fn string_field<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    value[name]
        .as_str()
        .ok_or_else(|| format!("session field {name} is missing").into())
}

fn path_field(value: &Value, name: &str) -> Result<PathBuf> {
    Ok(PathBuf::from(string_field(value, name)?))
}

fn u16_field(value: &Value, name: &str) -> Result<u16> {
    u16::try_from(
        value[name]
            .as_u64()
            .ok_or_else(|| format!("session field {name} is missing"))?,
    )
    .map_err(Into::into)
}

fn read_log_tail(path: &Path) -> String {
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let Ok(len) = file.metadata().map(|metadata| metadata.len()) else {
        return String::new();
    };
    let _ = file.seek(SeekFrom::Start(len.saturating_sub(4096)));
    let mut contents = Vec::new();
    let _ = file.take(4096).read_to_end(&mut contents);
    let tail = String::from_utf8_lossy(&contents).trim().to_owned();
    if tail.is_empty() {
        String::new()
    } else {
        format!("Last log output: {tail}")
    }
}

fn display_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_android_arguments_and_rejects_invalid_ports() {
        let args = vec![
            "Pixel_API_35".to_owned(),
            "--gpu".to_owned(),
            "software".to_owned(),
            "--port".to_owned(),
            "5560".to_owned(),
        ];
        let parsed = parse_android_start(&args).expect("valid Android arguments");
        assert_eq!(parsed.avd, "Pixel_API_35");
        assert_eq!(parsed.gpu, "software");
        assert_eq!(parsed.port, Some(5560));

        let bad = vec!["Pixel".to_owned(), "--port".to_owned(), "5555".to_owned()];
        assert!(parse_android_start(&bad).is_err());
    }

    #[test]
    fn stages_only_disposable_avd_settings() {
        let config = "image.sysdir.1=system-images/android-35/google_apis/x86_64/
            disk.dataPartition.path=/shared/userdata.img
            disk.cachePartition.path=/shared/cache.img
            sdcard.path=/shared/sdcard.img
            hw.sdCard=yes
            fastboot.forceFastBoot=yes
";
        let staged = disposable_avd_config(config);
        assert!(staged.contains("image.sysdir.1=system-images/"));
        assert!(!staged.contains("/shared"));
        assert!(!staged.contains("forceFastBoot"));
        assert!(staged.contains("hw.sdCard=no"));
    }

    #[test]
    fn rejects_invalid_session_pids_and_process_counts() {
        assert!(process_list(&json!({"kind":"vm","processes":[]})).is_err());
        assert!(
            process_list(&json!({"kind":"vm","processes":[{"pid":1,"start_ticks":1}]})).is_err()
        );
        assert!(
            process_list(&json!({"kind":"android","processes":[
                {"pid":42,"start_ticks":1},{"pid":42,"start_ticks":1}
            ]}))
            .is_err()
        );
    }

    #[test]
    fn rejects_untrusted_avd_names() {
        assert!(valid_avd_name("Pixel_API-35.1"));
        assert!(!valid_avd_name("../Pixel"));
        assert!(!valid_avd_name(""));
    }

    #[test]
    fn parses_vm_limits_and_gpu_option() {
        let args = vec![
            "/images/test.qcow2".to_owned(),
            "--memory".to_owned(),
            "8192".to_owned(),
            "--cpus".to_owned(),
            "4".to_owned(),
            "--gpu".to_owned(),
        ];
        let parsed = parse_vm_start(&args).expect("valid VM arguments");
        assert_eq!(parsed.memory_mib, 8192);
        assert_eq!(parsed.cpus, 4);
        assert!(parsed.gpu);

        let bad = vec![
            "disk.qcow2".to_owned(),
            "--memory".to_owned(),
            "128".to_owned(),
        ];
        assert!(parse_vm_start(&bad).is_err());
    }

    #[test]
    fn qemu_viewer_binds_to_loopback_and_uses_overlay() {
        let arguments = qemu_arguments(
            "vm-0123456789abcdef",
            Path::new("/state/appbox/platform/vm-0123456789abcdef/overlay.qcow2"),
            4096,
            2,
            5901,
            None,
        );
        let vnc = arguments
            .iter()
            .position(|argument| argument == "-vnc")
            .unwrap();
        assert_eq!(arguments[vnc + 1], "127.0.0.1:1");
        let drive = arguments
            .iter()
            .position(|argument| argument == "-drive")
            .unwrap();
        assert!(arguments[drive + 1].contains("overlay.qcow2"));
        assert!(arguments.iter().any(|argument| argument == "-nic"));
        assert!(!arguments[drive + 1].contains("base.qcow2"));
    }

    #[test]
    fn session_ids_are_strictly_scoped() {
        assert!(valid_session_id("android-0123456789abcdef"));
        assert!(valid_session_id("vm-0123456789abcdef"));
        assert!(!valid_session_id("vm-../etc/passwd"));
        assert!(!valid_session_id("local-0123456789abcdef"));
    }

    #[test]
    fn parses_proc_stat_with_parentheses_in_process_name() {
        let stat =
            "42 (a process (worker)) S 1 42 42 0 -1 4194560 10 0 0 0 1 2 0 0 20 0 1 0 98765 0 0 0";
        let parsed = parse_process_stat(stat).expect("proc stat parsed");
        assert_eq!(parsed.state, 'S');
        assert_eq!(parsed.process_group, 42);
        assert_eq!(parsed.session_id, 42);
        assert_eq!(parsed.start_ticks, 98765);
    }

    #[test]
    fn validates_android_package_names() {
        assert!(valid_package_name("org.example.app"));
        assert!(valid_package_name("org.example_app.mobile2"));
        assert!(!valid_package_name(""));
        assert!(!valid_package_name("org.example."));
        assert!(!valid_package_name("org.2example.app"));
        assert!(!valid_package_name("org.example;input keyevent 3"));
    }
}
