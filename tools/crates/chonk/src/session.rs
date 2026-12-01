use anyhow::{ensure, Context, Result};
use chonk_lib::{config::Config, metrics::read, output, write_public_config};
use serde_json::{json, Value};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

fn base() -> Result<PathBuf> {
    Ok(env::var_os("XDG_CONFIG_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
        .context("Set HOME or XDG_CONFIG_HOME")?
        .join("chonkos"))
}

fn load(path: Option<&Path>) -> Result<Config> {
    let default = base()?.join("chonk.toml");
    match fs::read_to_string(path.unwrap_or(&default)) {
        Ok(s) => Config::parse(&s).map_err(anyhow::Error::msg),
        Err(e) if path.is_none() && e.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e.into()),
    }
}

fn themes(c: &Config) -> [(&'static str, String); 8] {
    let [bg, surface, border, fg, muted, accent, cyan, warn, alert, ok] = c.colors();
    let font = &c.font_mono;
    let size = c.font_size;
    let opacity = if c.chonky_waybar { 1 } else { 0 };
    [
        ("sway-colors.conf",format!("client.focused {accent} {surface} {fg} {cyan} {accent}\nclient.unfocused {border} {bg} {muted} {border} {border}\nfont pango:{font} {size}\n")),
        ("waybar-colors.css",format!("* {{ font-family: \"{font}\"; font-size: {size}pt; }}\nwindow#waybar {{ background: {bg}; color: {fg}; }}\n#custom-chonky {{ opacity: {opacity}; color: {ok}; }}\n#custom-chonky.state-hot {{ color: {alert}; }}\n#custom-chonky.state-alert {{ color: {warn}; }}\n#custom-chonky.state-seal {{ color: {cyan}; }}\n")),
        ("foot-theme.ini",format!("[main]\nfont={font}:size={size}\n[colors]\nbackground={}\nforeground={}\nregular4={}\n",&bg[1..],&fg[1..],&accent[1..])),
        ("fuzzel-theme.ini",format!("[main]\nfont={font}:size={size}\n[colors]\nbackground={}ff\ntext={}ff\nselection={}ff\nborder={}ff\n",&bg[1..],&fg[1..],&surface[1..],&border[1..])),
        ("mako-theme.conf",format!("font={font} {size}\nbackground-color={surface}\ntext-color={fg}\nborder-color={accent}\n")),
        ("tmux-theme.conf",format!("set -g status-style 'bg={surface},fg={fg}'\nset -g pane-active-border-style 'fg={accent}'\n")),
        ("shell-palette.sh",format!("export FZF_DEFAULT_OPTS='--color=bg:{bg},fg:{fg},hl:{cyan},pointer:{accent}'\n")),
        ("session-env",if c.nvidia_wayland_experimental {"CHONKOS_NVIDIA_EXPERIMENTAL=1\n".into()} else {String::new()}),
    ]
}

#[cfg(target_os = "linux")]
fn open_generated(dir: &Path) -> Result<fs::File> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::Component;
    ensure!(dir.is_absolute(), "Expected an absolute configuration path");
    let privileged = chonk_lib::root();
    let mut parent = fs::File::open("/")?;
    for component in dir.components() {
        if component == Component::RootDir {
            continue;
        }
        let Component::Normal(name) = component else {
            anyhow::bail!("Invalid configuration path")
        };
        let path = PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd())).join(name);
        match fs::create_dir(&path) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
        parent = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)?;
        let metadata = parent.metadata()?;
        ensure!(
            !privileged
                || (metadata.uid() == 0
                    && (metadata.mode() & 0o022 == 0 || metadata.mode() & 0o1000 != 0)),
            "Run chonk apply as the owner of this configuration directory"
        );
    }
    Ok(parent)
}

pub fn apply(path: Option<&Path>, dry: bool) -> Result<Value> {
    let files = themes(&load(path)?);
    let base = base()?;
    let dir = base.join("generated");
    for p in [&base, &dir] {
        match fs::symlink_metadata(p) {
            Ok(m) => ensure!(m.is_dir(), "Expected a directory at {}", p.display()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    #[cfg(target_os = "linux")]
    let pinned = (!dry).then(|| open_generated(&dir)).transpose()?;
    #[cfg(target_os = "linux")]
    let destination = {
        use std::os::fd::AsRawFd;
        pinned.as_ref().map_or_else(
            || dir.clone(),
            |fd| PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd())),
        )
    };
    #[cfg(not(target_os = "linux"))]
    let destination = dir.clone();
    let mut changed = Vec::new();
    for (name, contents) in &files {
        let path = destination.join(name);
        if path.is_symlink() || fs::read(&path).ok().as_deref() != Some(contents.as_bytes()) {
            changed.push(dir.join(name));
        }
    }
    let mut warnings = Vec::new();
    if !dry {
        if chonk_lib::root() {
            let _ = output("seal", &["mark", "pre-apply"]);
        }
        for (name, data) in files {
            let path = dir.join(name);
            if changed.contains(&path) {
                write_public_config(&destination.join(name), &data)?;
            }
        }
        reload(&mut warnings);
    }
    Ok(json!({"dry_run":dry,"files":changed,"warnings":warnings}))
}

fn reload(warnings: &mut Vec<String>) {
    let Some(uid) = read("/proc/self/status").and_then(|s| {
        s.lines().find_map(|line| {
            line.strip_prefix("Uid:")?
                .split_whitespace()
                .nth(1)?
                .parse::<u32>()
                .ok()
        })
    }) else {
        return;
    };
    let uid = uid.to_string();
    for (process, program, args) in [
        ("sway", "swaymsg", &["reload"][..]),
        ("mako", "makoctl", &["reload"]),
        (
            "waybar",
            "pkill",
            &["-u", uid.trim(), "-SIGUSR2", "-x", "waybar"],
        ),
        ("tmux", "tmux", &["source-file", "/etc/tmux.conf"]),
    ] {
        let active = if process == "tmux" {
            output("tmux", &["list-sessions"]).is_ok()
        } else {
            output("pgrep", &["-u", uid.trim(), "-x", process]).is_ok()
        };
        if active {
            if let Err(e) = output(program, args) {
                warnings.push(e.to_string());
            }
        }
    }
}

pub fn init(force: bool) -> Result<Value> {
    let dir = base()?;
    for name in [
        "generated",
        "overrides/sway",
        "overrides/waybar",
        "overrides/foot",
        "overrides/fuzzel",
        "overrides/mako",
        "overrides/tmux",
    ] {
        #[cfg(target_os = "linux")]
        open_generated(&dir.join(name))?;
        #[cfg(not(target_os = "linux"))]
        fs::create_dir_all(dir.join(name))?;
    }
    #[cfg(target_os = "linux")]
    let pinned = open_generated(&dir)?;
    #[cfg(target_os = "linux")]
    let destination = {
        use std::os::fd::AsRawFd;
        PathBuf::from(format!("/proc/self/fd/{}", pinned.as_raw_fd()))
    };
    #[cfg(not(target_os = "linux"))]
    let destination = dir.clone();
    let config = destination.join("chonk.toml");
    let contents = r#"schema_version = 1

[system]
mode = "desktop"
profile = "dev"

[power]
battery_guard = "auto"
lid_homelab = "ignore"
dive_shutdown_percent = 20

[appearance]
palette = "arctic-slate"
chonky_waybar = true
font_mono = "JetBrains Mono"
font_size = 11
"#;
    if force {
        write_public_config(&config, contents)?;
    } else {
        use std::io::Write;
        let mut temp = tempfile::NamedTempFile::new_in(&destination)?;
        temp.write_all(contents.as_bytes())?;
        temp.as_file().sync_all()?;
        if let Err(e) = temp.persist_noclobber(&config) {
            if e.error.kind() != io::ErrorKind::AlreadyExists {
                return Err(e.error.into());
            }
        }
    }
    apply(None, false)
}

const DISPLAY_MANAGER: &str = "/etc/systemd/system/display-manager.service";
const TTY1: &str = "/dev/tty1";
const PERSIST_MODE: &[&str] = &["persist-mode"];
const ACTIVATE_TTY1: &[&str] = &["activate-vt", "1"];

#[cfg(target_os = "linux")]
fn activate_tty1(consoles: &[&str]) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::time::Duration;

    // Linux VT ioctls from linux/vt.h.
    const VT_ACTIVATE: libc::Ioctl = 0x5606;
    const VT_WAITACTIVE: libc::Ioctl = 0x5607;
    const VT1: libc::c_ulong = 1;

    for path in consoles {
        let console = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(console) => console,
            Err(error) if vt_unavailable(&error) => continue,
            Err(error) => return Err(error),
        };
        let fd = console.as_raw_fd();
        if unsafe { libc::ioctl(fd, VT_ACTIVATE, VT1) } < 0 {
            let error = io::Error::last_os_error();
            if vt_unavailable(&error) {
                continue;
            }
            return Err(error);
        }

        // A compositor can delay releasing its VT. The waiting thread owns the
        // console descriptor and exits with the mode worker on timeout.
        let (send, receive) = mpsc::channel();
        std::thread::Builder::new().spawn(move || {
            let result = if unsafe { libc::ioctl(console.as_raw_fd(), VT_WAITACTIVE, VT1) } < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            };
            let _ = send.send(result);
        })?;
        return match receive.recv_timeout(Duration::from_secs(5)) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "VT 1 did not become active",
            )),
            Err(RecvTimeoutError::Disconnected) => Err(io::Error::other("VT wait ended early")),
        };
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn vt_unavailable(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(
            libc::ENOENT
                | libc::ENODEV
                | libc::ENXIO
                | libc::ENOTTY
                | libc::EACCES
                | libc::EPERM
                | libc::ENOSYS
        )
    )
}

#[cfg(not(target_os = "linux"))]
fn activate_tty1(_: &[&str]) -> io::Result<()> {
    Ok(())
}

fn optional_link(path: &Path) -> Result<Option<PathBuf>> {
    match fs::read_link(path) {
        Ok(target) => Ok(Some(target)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("Reading {}", path.display())),
    }
}

#[cfg(unix)]
fn restore_display_alias(path: &Path, previous: Option<&Path>) -> Result<bool> {
    if optional_link(path)?.as_deref() == previous {
        return Ok(false);
    }
    if let Some(target) = previous {
        let temp = tempfile::tempdir_in(
            path.parent()
                .context("Display manager alias has no parent")?,
        )?;
        let link = temp.path().join("display-manager.service");
        std::os::unix::fs::symlink(target, &link)?;
        fs::rename(link, path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(true)
}

pub fn other_manager() -> Result<Option<String>> {
    match optional_link(Path::new(DISPLAY_MANAGER))? {
        Some(path) => {
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .context("Invalid display manager alias")?;
            ensure!(
                name.ends_with(".service") && !name.starts_with('-'),
                "Invalid display manager unit"
            );
            Ok((name != "greetd.service").then(|| name.to_owned()))
        }
        None => Ok(None),
    }
}

pub fn zram_config() -> Value {
    let local = "/etc/chonkos/zramswap";
    let default = "/etc/default/zramswap";
    let source = output(
        "systemctl",
        &[
            "show",
            "-p",
            "BindReadOnlyPaths",
            "--value",
            "zramswap.service",
        ],
    )
    .ok()
    .map(|paths| {
        if paths.contains(&format!("{local}:{default}")) {
            local
        } else {
            default
        }
    });
    json!({"source":source,"settings":source.and_then(read),"chonkos":read(local),"default":read(default)})
}

fn should_arm_dive(power_supply: &Path, force: bool) -> bool {
    force
        || chonk_lib::metrics::battery_paths_at(power_supply)
            .next()
            .is_some()
}

struct SavedSetting {
    path: PathBuf,
    value: Option<String>,
    sysfs: bool,
}

impl SavedSetting {
    fn capture(path: PathBuf) -> Result<Self> {
        let value = match fs::read_to_string(&path) {
            Ok(value) => Some(value),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error).with_context(|| format!("Reading {}", path.display())),
        };
        let sysfs = path.starts_with("/sys");
        Ok(Self { path, value, sysfs })
    }

    fn restore(&self) -> Result<()> {
        if Self::capture(self.path.clone())?.value == self.value {
            return Ok(());
        }
        match &self.value {
            Some(value) if self.sysfs => fs::write(&self.path, value)?,
            Some(value) => write_public_config(&self.path, value)?,
            None => fs::remove_file(&self.path)?,
        }
        Ok(())
    }
}

fn capture_power(step: &[&str]) -> Result<Vec<SavedSetting>> {
    let profile = step.starts_with(&["chonk", "profile"]);
    let mut paths = Vec::new();
    if profile || step.starts_with(&["nap", "lid"]) {
        paths.push(chonk_lib::LID_CONFIG.into());
    }
    if profile {
        paths.push("/var/lib/chonkos/profile".into());
    }
    if profile || step.starts_with(&["nap", "guard"]) {
        paths.push("/etc/tlp.d/95-chonkos-guard.conf".into());
        for entry in chonk_lib::metrics::entries("/sys/class/power_supply") {
            paths.extend(
                [
                    "charge_control_start_threshold",
                    "charge_control_end_threshold",
                ]
                .map(|file| entry.join(file)),
            );
        }
        for entry in chonk_lib::metrics::entries("/sys/bus/platform/drivers/ideapad_acpi") {
            paths.push(entry.join("conservation_mode"));
        }
    }
    if profile || step.starts_with(&["nap", "dark"]) {
        paths.extend(
            [
                "/var/lib/chonkos/backlight-prev",
                "/etc/NetworkManager/conf.d/90-chonkos-wifi.conf",
                "/sys/module/kernel/parameters/consoleblank",
            ]
            .map(PathBuf::from),
        );
        for entry in chonk_lib::metrics::entries("/sys/class/backlight") {
            paths.extend(["brightness", "bl_power"].map(|file| entry.join(file)));
        }
    }
    paths
        .into_iter()
        .filter(|path| !path.starts_with("/sys") || path.is_file())
        .map(SavedSetting::capture)
        .collect()
}

fn restore_dive(operation: &str) -> Result<()> {
    use std::io::Read;
    let path = PathBuf::from("/var/lib/chonkos/nap-dive.enabled");
    let mut file = match fs::File::open(path.with_extension("lock")) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    file.lock()?;
    let mut owner = String::new();
    file.read_to_string(&mut owner)?;
    if !owner.is_empty() {
        let receipt: Value = serde_json::from_slice(owner.as_bytes())?;
        if receipt["operation"] == operation {
            SavedSetting {
                path,
                value: receipt["previous"].as_str().map(str::to_owned),
                sysfs: false,
            }
            .restore()?;
        }
    }
    Ok(())
}

pub fn mode(name: &str, dark: bool, dry: bool, force_dive: bool) -> Result<Value> {
    let state = Path::new("/var/lib/chonkos/mode");
    let dash = "chonkos-tty-dash@tty1.service";
    if name == "status" {
        let saved = read(state);
        let target = output("systemctl", &["get-default"])?;
        let greetd = chonk_lib::unit_active("greetd.service");
        let dashboard = chonk_lib::unit_active(dash);
        let drift = match saved.as_deref() {
            Some("desktop") => !greetd || dashboard || target.trim() != "graphical.target",
            Some("homelab") => {
                greetd
                    || (Path::new(TTY1).exists() && !dashboard)
                    || target.trim() != "multi-user.target"
            }
            _ => true,
        };
        return Ok(
            json!({"mode":saved,"default_target":target.trim(),"greetd_active":greetd,"dashboard_active":dashboard,"ups_armed":Path::new("/var/lib/chonkos/nap-dive.enabled").try_exists()?,"drift":drift}),
        );
    }
    ensure!(dry || chonk_lib::root(), "Run with sudo");
    // Both the CLI and the worker can outlive the terminal that launched the switch.
    #[cfg(target_os = "linux")]
    if !dry
        && name == "homelab"
        && unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) } == libc::SIG_ERR
    {
        return Err(io::Error::last_os_error()).context("Ignoring SIGHUP during mode switch");
    }
    if !dry && env::var_os("CHONKOS_MODE_WORKER").is_none() {
        let mut worker = std::process::Command::new("systemd-run");

        worker.args([
            "--wait",
            "--pipe",
            "--collect",
            "--quiet",
            "--unit=chonkos-mode-switch",
            "--setenv=CHONKOS_MODE_WORKER=1",
        ]);
        for key in ["HOME", "XDG_CONFIG_HOME"] {
            if env::var_os(key).is_some() {
                worker.arg(format!("--setenv={key}"));
            }
        }
        worker.arg(env::current_exe()?).args(["mode", name]);
        if dark {
            worker.arg("--dark");
        }
        if force_dive {
            worker.arg("--force-dive");
        }
        worker.arg("--json");
        let response = worker.output()?;
        ensure!(
            response.status.success(),
            "Mode switch failed: {} {}. Inspect journalctl -u chonkos-mode-switch",
            String::from_utf8_lossy(&response.stdout),
            String::from_utf8_lossy(&response.stderr)
        );
        return Ok(json!({"mode":name,"dry_run":false}));
    }
    let c = load(None)?;
    let threshold = c.dive_shutdown_percent.to_string();
    let manager = other_manager()?;
    let mut steps = vec![vec!["chonk", "profile", &c.profile]];
    if name == "homelab" {
        steps.push(vec!["nap", "lid", &c.lid_homelab]);
        let guard = output("nap", &["guard", "status", "--json"])
            .context("Checking nap guard status. Verify nap and retry the mode switch")?;
        let guard: Value = serde_json::from_slice(guard.as_bytes())?;
        if guard["driver"]
            .as_str()
            .context("Missing battery guard driver")?
            != "unsupported"
        {
            steps.push(match c.battery_guard.as_str() {
                "off" => vec!["nap", "guard", "disable"],
                "auto" => vec!["nap", "guard", "enable"],
                limit => vec!["nap", "guard", "enable", "--limit", limit],
            });
        }
        if should_arm_dive(Path::new("/sys/class/power_supply"), force_dive) {
            steps.push(vec!["nap", "dive", "enable", "--threshold", &threshold]);
        }
        steps.extend(homelab_systemd_steps(
            dash,
            manager.as_deref(),
            Path::new("/usr/lib/systemd/system/greetd.service").exists(),
            dark,
        ));
    } else {
        ensure!(
            ["/usr/sbin/greetd", "/usr/bin/greetd"]
                .iter()
                .any(|p| Path::new(p).is_file()),
            "Install greetd with sudo apt install chonkos-desktop"
        );
        if let Some(unit) = manager.as_deref() {
            steps.push(vec!["systemctl", "disable", "--now", unit]);
        }
        steps.extend([
            vec!["systemctl", "disable", "--now", dash],
            vec!["nap", "dark", "off"],
            vec!["nap", "lid", "sleep"],
            vec!["systemctl", "enable", "--force", "greetd.service"],
            vec!["systemctl", "start", "greetd.service"],
            vec!["systemctl", "set-default", "graphical.target"],
            vec!["nap", "dive", "disable"],
            PERSIST_MODE.to_vec(),
        ]);
    }
    if !dry {
        let old_target = output("systemctl", &["get-default"])?;
        #[cfg(unix)]
        let old_alias = optional_link(Path::new(DISPLAY_MANAGER))?;
        let mut units = Vec::new();
        for step in &steps {
            if step[0] == "systemctl" && step[1] != "set-default" {
                let unit = *step.last().unwrap();
                if !units.iter().any(|(saved, _, _)| *saved == unit) {
                    let enabled = std::process::Command::new("systemctl")
                        .args(["is-enabled", unit])
                        .output()?;
                    let enabled = String::from_utf8_lossy(&enabled.stdout).trim().to_owned();
                    units.push((unit, enabled, chonk_lib::unit_active(unit)));
                }
            }
        }
        let mut systemd_changed = false;
        let operation = format!("{}-{}", std::process::id(), chonk_lib::utc_now()?);
        let mut power = Vec::new();
        let mut tlp_mode = None;
        let mut wifi_power = Vec::new();
        let mut dive = false;
        let transition = (|| -> Result<()> {
            for step in &steps {
                if step == PERSIST_MODE {
                    power.push(SavedSetting::capture(state.to_path_buf())?);
                    write_public_config(state, &format!("{name}\n"))?;
                    continue;
                }
                if step == ACTIVATE_TTY1 {
                    activate_tty1(&["/dev/tty0", "/dev/console"]).context("Activating VT 1")?;
                    continue;
                }
                if step.starts_with(&["systemctl", "start", dash]) && !Path::new(TTY1).exists() {
                    continue;
                }
                let mut cmd = std::process::Command::new(step[0]);
                cmd.args(&step[1..]);
                if step.starts_with(&["nap", "dive"]) {
                    dive = true;
                    cmd.env("CHONKOS_MODE_DIVE", "1")
                        .env("CHONKOS_MODE_OPERATION", &operation);
                }
                let recovery = || {
                    format!(
                        "Failed step {}. Correct the reported problem and rerun chonk mode {name}",
                        step.join(" ")
                    )
                };
                if step.starts_with(&["chonk", "profile"]) {
                    tlp_mode = output("tlp-stat", &["-s"]).ok().and_then(|status| {
                        status.lines().find_map(|line| {
                            let (key, value) = line.split_once('=')?;
                            if !matches!(key.trim(), "TLP profile" | "Mode") {
                                return None;
                            }
                            match value.split_whitespace().next()? {
                                "AC" | "ac" | "AC/Balanced" | "balanced" | "performance" => {
                                    Some("ac")
                                }
                                "BAT" | "bat" | "Battery" | "battery" | "power-saver" => {
                                    Some("bat")
                                }
                                _ => None,
                            }
                        })
                    });
                }
                if step.starts_with(&["nap", "dark", "off"])
                    || step.starts_with(&["chonk", "profile", "dev"])
                {
                    for iface in chonk_lib::metrics::entries("/sys/class/net") {
                        if !iface.join("wireless").is_dir() && !iface.join("phy80211").exists() {
                            continue;
                        }
                        let Some(name) = iface.file_name().and_then(|name| name.to_str()) else {
                            continue;
                        };
                        if let Ok(status) = output("iw", &["dev", name, "get", "power_save"]) {
                            if let Some(value @ ("on" | "off")) =
                                status.trim().strip_prefix("Power save: ")
                            {
                                wifi_power.push((name.to_owned(), value.to_owned()));
                            }
                        }
                    }
                }
                power.extend(capture_power(step)?);
                systemd_changed |= step[0] == "systemctl";
                let result = cmd.output().with_context(recovery)?;
                ensure!(
                    result.status.success(),
                    "{}: {}",
                    recovery(),
                    String::from_utf8_lossy(&result.stderr)
                );
                if step.starts_with(&["systemctl", "start"]) {
                    ensure!(
                        chonk_lib::unit_active(step[2]),
                        "{}: unit did not stay active",
                        recovery()
                    );
                }
            }
            Ok(())
        })();
        if let Err(error) = transition {
            let mut recovery = Vec::new();
            if dive {
                if let Err(error) = restore_dive(&operation) {
                    recovery.push(format!("Restoring UPS policy: {error:#}"));
                }
            }
            if let Some(mode) = tlp_mode {
                if let Err(error) = output("tlp", &[mode]) {
                    recovery.push(format!("Restoring TLP mode: {error:#}"));
                }
            }
            let mut retry = Vec::new();
            for setting in power.iter().rev() {
                if let Err(error) = setting.restore() {
                    if setting.sysfs {
                        retry.push(setting);
                    } else {
                        recovery.push(format!("Restoring {}: {error:#}", setting.path.display()));
                    }
                }
            }
            for setting in retry {
                if let Err(error) = setting.restore() {
                    recovery.push(format!("Restoring {}: {error:#}", setting.path.display()));
                }
            }
            if power.iter().any(|setting| {
                setting.path == Path::new("/etc/NetworkManager/conf.d/90-chonkos-wifi.conf")
            }) && chonk_lib::unit_active("NetworkManager.service")
            {
                if let Err(error) = output("nmcli", &["general", "reload"]) {
                    recovery.push(format!("Reloading NetworkManager settings: {error:#}"));
                }
            }
            for (name, value) in wifi_power.iter().rev() {
                if let Err(error) = output("iw", &["dev", name, "set", "power_save", value]) {
                    recovery.push(format!(
                        "Restoring Wi-Fi power saving for {name}: {error:#}"
                    ));
                }
            }
            if power
                .iter()
                .any(|setting| setting.path == Path::new(chonk_lib::LID_CONFIG))
            {
                if let Err(error) = output("systemctl", &["reload", "systemd-logind"]) {
                    recovery.push(format!("Reloading lid settings: {error:#}"));
                }
            }
            if systemd_changed {
                let mut restore = |args: &[&str]| {
                    if let Err(error) = output("systemctl", args) {
                        recovery.push(format!("systemctl {}: {error:#}", args.join(" ")));
                    }
                };
                for &(unit, _, active) in &units {
                    if !active && chonk_lib::unit_active(unit) {
                        restore(&["stop", unit]);
                    }
                }
                for (unit, enabled, _) in &units {
                    match enabled.as_str() {
                        "enabled" => restore(&["enable", "--force", unit]),
                        "enabled-runtime" => restore(&["enable", "--runtime", "--force", unit]),
                        "disabled" => restore(&["disable", unit]),
                        _ => {}
                    }
                }
                #[cfg(unix)]
                let alias_error =
                    match restore_display_alias(Path::new(DISPLAY_MANAGER), old_alias.as_deref()) {
                        Ok(true) => {
                            restore(&["daemon-reload"]);
                            None
                        }
                        Ok(false) => None,
                        Err(error) => Some(error),
                    };
                restore(&["set-default", old_target.trim()]);
                for &(unit, _, active) in &units {
                    if active && !chonk_lib::unit_active(unit) {
                        restore(&["start", unit]);
                    }
                }
                #[cfg(unix)]
                if let Some(error) = alias_error {
                    recovery.push(format!("Restoring display-manager.service: {error:#}"));
                }
            }
            if recovery.is_empty() {
                return Err(error).context("Restored saved mode settings");
            }
            return Err(error).context(format!(
                "Mode recovery incomplete: {}. Recover from the console",
                recovery.join(", ")
            ));
        }
    }
    Ok(json!({"mode":name,"dry_run":dry,"steps":steps}))
}

fn homelab_systemd_steps<'a>(
    dash: &'a str,
    manager: Option<&'a str>,
    greetd_installed: bool,
    dark: bool,
) -> Vec<Vec<&'a str>> {
    // Prepare the next boot before stopping any display manager.
    let mut steps = vec![
        vec!["systemctl", "set-default", "multi-user.target"],
        vec!["systemctl", "enable", dash],
        vec!["sync", "-f", "/etc/systemd/system"],
        vec!["systemctl", "start", dash],
        PERSIST_MODE.to_vec(),
        ACTIVATE_TTY1.to_vec(),
    ];
    if let Some(unit) = manager {
        steps.push(vec!["systemctl", "disable", "--now", unit]);
    }
    if greetd_installed {
        steps.push(vec!["systemctl", "disable", "--now", "greetd.service"]);
    }
    if dark {
        steps.push(vec!["nap", "dark", "on"]);
    }
    steps
}

pub fn doctor() -> (String, String, bool) {
    let config = load(None);
    let experimental = config.as_ref().is_ok_and(|c| c.nvidia_wayland_experimental);
    let major = read("/proc/driver/nvidia/version").and_then(|s| {
        s.split_whitespace()
            .filter_map(|t| t.split_once('.').and_then(|(n, _)| n.parse::<u32>().ok()))
            .next()
    });
    let warning =
        major.is_some_and(|n| n <= 550) && Path::new("/usr/bin/sway").is_file() && !experimental;
    let valid = config.is_ok();
    (
        config.map_or_else(|e| e.to_string(), |_| "ok".into()),
        if warning {
            "WARN: sudo apt install chonkos-desktop-x11"
        } else {
            "ok"
        }
        .into(),
        valid,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn desktop_rollback_restores_an_alias_even_for_a_disabled_manager() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let alias = dir.path().join("display-manager.service");
        let old = Path::new("../lightdm.service");
        std::os::unix::fs::symlink("greetd.service", &alias)?;
        assert!(restore_display_alias(&alias, Some(old))?);
        assert_eq!(fs::read_link(&alias)?, old);
        assert!(!restore_display_alias(&alias, Some(old))?);
        assert!(restore_display_alias(&alias, None)?);
        assert_eq!(optional_link(&alias)?, None);
        Ok(())
    }

    #[test]
    fn homelab_persists_mode_and_activates_tty1_before_stopping_display_managers() {
        let dash = "chonkos-tty-dash@tty1.service";
        for dark in [false, true] {
            let mut expected = vec![
                vec!["systemctl", "set-default", "multi-user.target"],
                vec!["systemctl", "enable", dash],
                vec!["sync", "-f", "/etc/systemd/system"],
                vec!["systemctl", "start", dash],
                vec!["persist-mode"],
                vec!["activate-vt", "1"],
                vec!["systemctl", "disable", "--now", "lightdm.service"],
                vec!["systemctl", "disable", "--now", "greetd.service"],
            ];
            if dark {
                expected.push(vec!["nap", "dark", "on"]);
            }
            assert_eq!(
                homelab_systemd_steps(dash, Some("lightdm.service"), true, dark),
                expected
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn missing_and_non_vt_consoles_are_nonfatal() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let missing = dir.path().join("tty0");
        let non_vt = dir.path().join("console");
        fs::File::create(&non_vt)?;
        activate_tty1(&[missing.to_str().unwrap(), non_vt.to_str().unwrap()])?;
        Ok(())
    }

    #[test]
    fn homelab_requires_a_present_battery_unless_forced() -> Result<()> {
        let supply = tempfile::tempdir()?;
        let battery = supply.path().join("BAT0");
        assert!(!should_arm_dive(supply.path(), false));
        assert!(should_arm_dive(supply.path(), true));
        fs::create_dir(&battery)?;
        fs::write(battery.join("type"), "Battery\n")?;
        fs::write(battery.join("present"), "0\n")?;
        assert!(!should_arm_dive(supply.path(), false));
        fs::write(battery.join("present"), "1\n")?;
        assert!(should_arm_dive(supply.path(), false));
        Ok(())
    }
}
