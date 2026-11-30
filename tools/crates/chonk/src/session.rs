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
    let config = dir.join("chonk.toml");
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
        let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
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

pub fn other_manager() -> Result<Option<String>> {
    match fs::read_link("/etc/systemd/system/display-manager.service") {
        Ok(path) => {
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
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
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
            Some("homelab") => greetd || !dashboard || target.trim() != "multi-user.target",
            _ => true,
        };
        return Ok(
            json!({"mode":saved,"default_target":target.trim(),"greetd_active":greetd,"dashboard_active":dashboard,"ups_armed":Path::new("/var/lib/chonkos/nap-dive.enabled").try_exists()?,"drift":drift}),
        );
    }
    ensure!(dry || chonk_lib::root(), "Run with sudo");
    // The login session may disappear while systemd switches the active console.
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
        steps.push(vec!["systemctl", "set-default", "multi-user.target"]);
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
        if dark {
            steps.push(vec!["nap", "dark", "on"]);
        }
        if let Some(unit) = manager.as_deref() {
            steps.push(vec!["systemctl", "disable", "--now", unit]);
        }
        if Path::new("/usr/lib/systemd/system/greetd.service").exists() {
            steps.push(vec!["systemctl", "disable", "--now", "greetd.service"]);
        }
        steps.push(vec!["systemctl", "enable", dash]);
        steps.push(vec!["systemctl", "start", dash]);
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
            vec!["nap", "dive", "disable"],
            vec!["nap", "dark", "off"],
            vec!["nap", "lid", "sleep"],
            vec!["systemctl", "set-default", "graphical.target"],
            vec!["systemctl", "enable", "--force", "greetd.service"],
            vec!["systemctl", "start", "greetd.service"],
        ]);
    }
    if !dry {
        for step in &steps {
            let mut cmd = std::process::Command::new(step[0]);
            cmd.args(&step[1..]);
            if step.starts_with(&["nap", "dive"]) {
                cmd.env("CHONKOS_MODE_DIVE", "1");
            }
            let recovery = || {
                format!(
                    "Failed step {}. Correct the reported problem and rerun chonk mode {name}",
                    step.join(" ")
                )
            };
            let result = cmd.output().with_context(recovery)?;
            ensure!(
                result.status.success(),
                "{}: {}",
                recovery(),
                String::from_utf8_lossy(&result.stderr)
            );
        }
        write_public_config(state, &format!("{name}\n"))?;
    }
    Ok(json!({"mode":name,"dry_run":dry,"steps":steps}))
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
