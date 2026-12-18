use crate::{browser::Process, local::Result};
use serde_json::Value;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

pub(crate) struct Desktop {
    display: String,
    directory: PathBuf,
    width: u16,
    height: u16,
    window_manager: Process,
    touch_down: bool,
}

impl Desktop {
    pub(crate) fn start(directory: &Path, display: &str, size: (u16, u16)) -> Result<Self> {
        let mut command = Command::new("openbox");
        configure_environment(&mut command, directory, display)?;
        crate::local::terminate_with_worker(&mut command);
        let window_manager = Process(
            command
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?,
        );
        Ok(Self {
            display: display.into(),
            directory: directory.into(),
            width: size.0,
            height: size.1,
            window_manager,
            touch_down: false,
        })
    }

    fn command(&self, tool: &str) -> Command {
        let mut command = Command::new(tool);
        command
            .env("DISPLAY", &self.display)
            .env("XAUTHORITY", self.directory.join("auth"));
        command
    }

    pub(crate) fn running(&mut self) -> Result<bool> {
        Ok(self.window_manager.0.try_wait()?.is_none())
    }

    pub(crate) fn wait_for_window_manager(&mut self) -> Result<()> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if !self.running()? {
                return Err("native window manager exited".into());
            }
            if self
                .command("xdotool")
                .arg("get_desktop")
                .output()?
                .status
                .success()
            {
                return Ok(());
            }
            if std::time::Instant::now() >= deadline {
                return Err("native window manager did not become ready".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    pub(crate) fn ready(&self) -> Result<bool> {
        let output = self.command("xdotool").arg("getactivewindow").output()?;
        Ok(output.status.success()
            && String::from_utf8_lossy(&output.stdout)
                .trim()
                .parse::<u64>()
                .is_ok_and(|id| id != 0))
    }

    pub(crate) fn capture(&self, jpeg: bool) -> Result<Vec<u8>> {
        let mut command = self.command("magick");
        command.args(["import", "-window", "root"]);
        if jpeg {
            command.args(["-quality", "75", "jpeg:-"]);
        } else {
            command.arg("png:-");
        }
        checked_output(command.output()?, "native screenshot")
    }

    fn input(&self, args: &[&str]) -> Result<()> {
        checked_output(self.command("xdotool").args(args).output()?, "native input")?;
        Ok(())
    }

    pub(crate) fn click(&self, x: u32, y: u32) -> Result<()> {
        if x >= u32::from(self.width) || y >= u32::from(self.height) {
            return Err("click is outside the desktop".into());
        }
        self.input(&["mousemove", &x.to_string(), &y.to_string(), "click", "1"])
    }

    pub(crate) fn drag(&mut self, x: u32, y: u32, to_x: u32, to_y: u32) -> Result<()> {
        let width = u32::from(self.width);
        let height = u32::from(self.height);
        if x >= width || to_x >= width || y >= height || to_y >= height {
            return Err("drag is outside the desktop".into());
        }
        self.release_touch()?;
        let result = self.input(&[
            "mousemove",
            &x.to_string(),
            &y.to_string(),
            "mousedown",
            "1",
            "sleep",
            "0.05",
            "mousemove",
            &to_x.to_string(),
            &to_y.to_string(),
            "sleep",
            "0.05",
            "mouseup",
            "1",
        ]);
        if result.is_err() {
            let _ = self.input(&["mouseup", "1"]);
        }
        result
    }

    pub(crate) fn type_text(&self, text: &str) -> Result<()> {
        if text.len() > 4096 || text.contains('\0') {
            return Err("native text must be at most 4096 bytes and contain no NUL".into());
        }
        self.input(&["type", "--clearmodifiers", "--delay", "1", "--", text])
    }

    pub(crate) fn release_touch(&mut self) -> Result<()> {
        if self.touch_down {
            self.input(&["mouseup", "1"])?;
            self.touch_down = false;
        }
        Ok(())
    }

    pub(crate) fn remote_input(&mut self, op: &str, data: &Value) -> Result<()> {
        match op {
            "type" => return self.type_text(data["text"].as_str().ok_or("expected text")?),
            "key" => {
                let key = match data["key"].as_str().ok_or("expected key")? {
                    "Enter" => "Return",
                    "ArrowLeft" => "Left",
                    "ArrowRight" => "Right",
                    "ArrowUp" => "Up",
                    "ArrowDown" => "Down",
                    " " => "space",
                    key @ ("Backspace" | "Tab" | "Escape" | "Delete") => {
                        if key == "Backspace" {
                            "BackSpace"
                        } else {
                            key
                        }
                    }
                    _ => return Err("unsupported key".into()),
                };
                return self.input(&["key", "--clearmodifiers", key]);
            }
            _ => {}
        }
        let coord = |name: &str, dimension: u16| -> Result<u32> {
            let value = data[name]
                .as_f64()
                .filter(|value| (0.0..=1.0).contains(value))
                .ok_or("bad coordinate")?;
            Ok((value * f64::from(dimension - 1)).round() as u32)
        };
        let (x, y) = (coord("x", self.width)?, coord("y", self.height)?);
        match op {
            "click" => self.click(x, y),
            "touch" => {
                let phase = data["phase"].as_str().ok_or("expected touch phase")?;
                let x = x.to_string();
                let y = y.to_string();
                match phase {
                    "touchStart" => {
                        self.release_touch()?;
                        self.input(&["mousemove", &x, &y, "mousedown", "1"])?;
                        self.touch_down = true;
                        Ok(())
                    }
                    "touchMove" if self.touch_down => self.input(&["mousemove", &x, &y]),
                    "touchEnd" if self.touch_down => {
                        let movement = self.input(&["mousemove", &x, &y]);
                        self.release_touch()?;
                        movement
                    }
                    "touchCancel" => self.release_touch(),
                    "touchMove" | "touchEnd" => Ok(()),
                    _ => Err("unsupported touch phase".into()),
                }
            }
            "drag" => self.drag(x, y, coord("toX", self.width)?, coord("toY", self.height)?),
            "scroll" => {
                let dy = data["dy"].as_f64().ok_or("bad scroll")?;
                if dy == 0.0 {
                    return Ok(());
                }
                let count = (dy.abs() / 120.0).ceil().clamp(1.0, 10.0) as u32;
                self.input(&[
                    "mousemove",
                    &x.to_string(),
                    &y.to_string(),
                    "click",
                    "--repeat",
                    &count.to_string(),
                    if dy < 0.0 { "4" } else { "5" },
                ])
            }
            _ => Err("unsupported native input".into()),
        }
    }
}

pub(crate) fn configure_environment(
    command: &mut Command,
    directory: &Path,
    display: &str,
) -> Result<()> {
    let home = directory.join("native-home");
    fs::create_dir_all(&home)?;
    command
        .env("DISPLAY", display)
        .env("XAUTHORITY", directory.join("auth"))
        .env("HOME", &home)
        .env("GDK_BACKEND", "x11")
        .env("QT_QPA_PLATFORM", "xcb")
        .env("SDL_VIDEODRIVER", "x11")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env_remove("SESSION_MANAGER");
    for (key, name) in [
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_CACHE_HOME", "cache"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_RUNTIME_DIR", "runtime"),
        ("XDG_STATE_HOME", "state"),
        ("TMPDIR", "tmp"),
    ] {
        let path = home.join(name);
        fs::create_dir_all(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        command.env(key, path);
    }
    Ok(())
}

fn checked_output(output: Output, operation: &str) -> Result<Vec<u8>> {
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(format!(
            "{operation} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into())
    }
}
