use anyhow::{ensure, Context, Result};
use std::{
    fs,
    io::{self, IsTerminal, Write},
    path::Path,
    process::Command,
};

pub const LID_CONFIG: &str = "/etc/systemd/logind.conf.d/90-chonkos-lid.conf";
pub const SEAL_STORE: &str = "/var/lib/chonkos/seals";
pub mod config;
pub mod metrics;

pub const SHIELD_PENDING: &str = "/var/lib/chonkos/shield-pending.json";

pub fn utc_now() -> Result<String> {
    utc_after(0)
}

pub fn utc_after(seconds: u64) -> Result<String> {
    let now = time::OffsetDateTime::now_utc()
        .checked_add(time::Duration::seconds(seconds.try_into()?))
        .context("UTC deadline overflow")?;
    let (year, month, day) = now.to_calendar_date();
    let (hour, minute, second, nanos) = now.to_hms_nano();
    ensure!(
        (0..=9999).contains(&year),
        "UTC year is outside the RFC 3339 range"
    );
    let mut timestamp = format!(
        "{year:04}-{:02}-{day:02}T{hour:02}:{minute:02}:{second:02}",
        u8::from(month)
    );
    if nanos != 0 {
        timestamp.push('.');
        timestamp.push_str(format!("{nanos:09}").trim_end_matches('0'));
    }
    timestamp.push('Z');
    Ok(timestamp)
}

pub fn unit_active(unit: &str) -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", unit])
        .output()
        .is_ok_and(|o| o.status.success())
}

pub enum LidMode {
    Sleep,
    Ignore,
}

impl LidMode {
    pub fn action(&self) -> &'static str {
        match self {
            Self::Sleep => "suspend",
            Self::Ignore => "ignore",
        }
    }

    #[cfg(any(test, target_os = "linux"))]
    fn config(&self) -> String {
        let action = self.action();
        format!("[Login]\nHandleLidSwitch={action}\nHandleLidSwitchExternalPower={action}\n")
    }
}

pub fn write_public_config(path: &Path, contents: &str) -> Result<()> {
    write_config(path, contents, true)
}
pub fn write_private_config(path: &Path, contents: &str) -> Result<()> {
    write_config(path, contents, false)
}
fn write_config(path: &Path, contents: &str, public: bool) -> Result<()> {
    #[cfg(not(unix))]
    let _ = public;
    let dir = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(contents.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(if public {
                0o644
            } else {
                0o600
            }))?;
    }
    tmp.as_file().sync_all()?;
    tmp.persist(path)
        .with_context(|| path.display().to_string())?;
    #[cfg(unix)]
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn apply_lid(mode: &LidMode) -> Result<()> {
    write_public_config(Path::new(LID_CONFIG), &mode.config())?;
    if !Command::new("/usr/bin/systemctl")
        .args(["reload", "systemd-logind"])
        .output()
        .is_ok_and(|o| o.status.success())
    {
        eprintln!("Configuration saved. It takes effect when systemd-logind next reads it.");
    }
    Ok(())
}

pub fn output(cmd: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(cmd)
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .with_context(|| cmd.to_owned())?;
    ensure!(
        out.status.success(),
        "{}: {}",
        cmd,
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}
pub fn root() -> bool {
    root_at(Path::new("/"))
}

pub fn root_at(root_dir: &Path) -> bool {
    fs::read_to_string(root_dir.join("proc/self/status"))
        .unwrap_or_default()
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))
        .and_then(|v| v.split_whitespace().nth(1))
        == Some("0")
}

pub fn run_cli<C: clap::Parser>(
    run: impl FnOnce(C, bool) -> Result<i32>,
) -> std::process::ExitCode {
    let machine = std::env::args_os().skip(1).any(|arg| arg == "--json");
    let code = match C::try_parse() {
        Ok(cli) => match run(cli, machine) {
            Ok(code) => code,
            Err(error) => report_error(&format!("{error:#}"), machine),
        },
        Err(error) if machine && error.use_stderr() => {
            report_error(error.to_string().trim_end(), true)
        }
        Err(error) => error.exit(),
    };
    std::process::ExitCode::from(code as u8)
}

fn report_error(error: &str, machine: bool) -> i32 {
    report_failure(serde_json::json!({}), error, machine, 1)
}

pub fn report_failure(mut value: serde_json::Value, error: &str, machine: bool, code: i32) -> i32 {
    if machine {
        value["error"] = error.into();
        value["schema_version"] = 1.into();
        value["timestamp"] = utc_now()
            .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into())
            .into();
        println!("{value}");
    } else {
        eprintln!("{error}");
    }
    code
}

pub fn report_versioned(mut value: serde_json::Value, machine: bool, code: i32) -> Result<i32> {
    if machine {
        value["schema_version"] = 1.into();
        if value.get("timestamp").is_none() {
            value["timestamp"] = utc_now()?.into();
        }
    }
    report(&value, machine);
    Ok(code)
}

pub fn bytes(n: u64) -> String {
    if n >= 1 << 30 {
        format!("{:.2} GiB", n as f64 / 1073741824.)
    } else {
        format!("{:.2} MiB", n as f64 / 1048576.)
    }
}
pub fn no_color() -> bool {
    std::env::var_os("NO_COLOR").is_some()
}

pub fn table(rows: &[(String, String)]) {
    table_with_color(rows, true);
}

pub fn table_with_color(rows: &[(String, String)], styled: bool) {
    let stdout = io::stdout();
    let mut output = stdout.lock();
    write_table(
        &mut output,
        rows,
        styled && stdout.is_terminal(),
        no_color(),
    )
    .expect("writing stdout");
}

fn write_table(
    mut output: impl Write,
    rows: &[(String, String)],
    styled_terminal: bool,
    no_color: bool,
) -> io::Result<()> {
    let color = styled_terminal && !no_color;
    let width = rows.iter().map(|r| r.0.chars().count()).max().unwrap_or(0);
    for (k, v) in rows {
        if color {
            writeln!(output, "\x1b[38;5;67m{k:width$}\x1b[0m  \x1b[36m{v}\x1b[0m")?;
        } else {
            writeln!(output, "{k:width$}  {v}")?;
        }
    }
    Ok(())
}
pub fn size(path: &Path) -> Result<u64> {
    if matches!(path.to_str(), Some("/proc" | "/sys" | "/dev")) {
        return Ok(0);
    }
    let m = fs::symlink_metadata(path)?;
    if m.is_symlink() {
        return Ok(0);
    }
    if !m.is_dir() {
        return Ok(m.len());
    }
    let mut total = 0;
    for e in fs::read_dir(path)? {
        total += size(&e?.path())?
    }
    Ok(total)
}

pub fn report(value: &serde_json::Value, machine: bool) {
    if machine {
        println!("{value}")
    } else {
        fn rows(key: &str, v: &serde_json::Value, out: &mut Vec<(String, String)>) {
            match v {
                serde_json::Value::Object(m) if !m.is_empty() => {
                    for (k, item) in m {
                        let label = if key.is_empty() {
                            k.clone()
                        } else {
                            format!("{key} {k}")
                        };
                        rows(&label, item, out);
                    }
                }
                serde_json::Value::Array(a) if !a.is_empty() => {
                    for item in a {
                        rows(key, item, out)
                    }
                }
                _ => out.push((
                    key.into(),
                    v.as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| v.to_string()),
                )),
            }
        }
        let mut data = Vec::new();
        rows("", value, &mut data);
        table(&data);
    }
}

pub fn duration(s: &str) -> Result<u64, String> {
    let mut rest = s;
    let mut total = 0u64;
    while !rest.is_empty() {
        let n = rest.bytes().take_while(u8::is_ascii_digit).count();
        let value = rest[..n].parse::<u64>().map_err(|_| "invalid duration")?;
        let factor = match rest.as_bytes().get(n) {
            Some(b's') => 1,
            Some(b'm') => 60,
            Some(b'h') => 3600,
            _ => return Err("expected s, m or h".into()),
        };
        total = value
            .checked_mul(factor)
            .and_then(|x| total.checked_add(x))
            .ok_or("duration overflow")?;
        rest = &rest[n + 1..];
    }
    if total == 0 {
        Err("duration must be positive".into())
    } else {
        Ok(total)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn no_color_suppresses_ansi_on_a_terminal() {
        let rows = [("Ports".into(), "2".into())];
        let mut output = Vec::new();
        super::write_table(&mut output, &rows, true, false).unwrap();
        assert!(output.windows(2).any(|w| w == b"\x1b["));
        output.clear();
        super::write_table(&mut output, &rows, true, true).unwrap();
        assert_eq!(output, b"Ports  2\n");
    }
    use super::LidMode;

    #[test]
    fn lid_configuration() {
        assert_eq!(
            LidMode::Sleep.config(),
            "[Login]\nHandleLidSwitch=suspend\nHandleLidSwitchExternalPower=suspend\n"
        );
        assert_eq!(
            LidMode::Ignore.config(),
            "[Login]\nHandleLidSwitch=ignore\nHandleLidSwitchExternalPower=ignore\n"
        );
    }
}
