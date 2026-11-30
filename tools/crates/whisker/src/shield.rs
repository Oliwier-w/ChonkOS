use crate::cli::Shield;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    fs, io,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

fn now_ms() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}

const DIR: &str = "/var/lib/chonkos";
const WORKER: &str = "/usr/bin/whisker";

fn pending(path: &Path) -> Result<Option<Value>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn restore(
    path: &Path,
    backup: &str,
    execute: &mut impl FnMut(&str, &[&str]) -> Result<String>,
) -> Result<()> {
    execute("nft", &["-f", backup]).context("Restoring firewall snapshot")?;
    fs::remove_file(path)?;
    Ok(())
}

pub fn run(action: Shield) -> Result<Value> {
    if !matches!(action, Shield::Status) {
        ensure!(chonk_lib::root(), "Run with sudo");
    }
    if matches!(action, Shield::Apply { .. }) {
        let installed = chonk_lib::output(WORKER, &["--version"])
            .context("The installed rollback worker must be executable")?;
        ensure!(
            installed.trim() == concat!("whisker ", env!("CARGO_PKG_VERSION")),
            "The installed rollback worker must match this version"
        );
    }
    run_at(action, Path::new(DIR), chonk_lib::output)
}

fn run_at(
    action: Shield,
    dir: &Path,
    mut execute: impl FnMut(&str, &[&str]) -> Result<String>,
) -> Result<Value> {
    let marker = dir.join(Path::new(chonk_lib::SHIELD_PENDING).file_name().unwrap());
    let backup_path = dir.join("shield-backup.nft");
    let backup = backup_path
        .to_str()
        .context("Expected a UTF-8 backup path")?;
    if matches!(action, Shield::Status) {
        return Ok(json!({"pending":pending(&marker)?}));
    }
    fs::create_dir_all(dir)?;
    let lock = fs::File::create(dir.join("shield.lock"))?;
    lock.lock()?;
    let state = pending(&marker)?;
    match action {
        Shield::Apply { file, confirm } => {
            ensure!(state.is_none(), "A firewall change is pending");
            let target = fs::canonicalize(file)?;
            let mut ruleset = fs::read_to_string(&target)?;
            let include = "include \"/etc/nftables.d/*.nft\"";
            if target == Path::new("/usr/share/chonkos/nftables/default.nft") {
                let mut snippets = Vec::new();
                for entry in fs::read_dir("/etc/nftables.d")? {
                    let path = entry?.path();
                    if path.extension().is_some_and(|ext| ext == "nft")
                        && !path.file_name().unwrap().to_string_lossy().starts_with('.')
                    {
                        snippets.push(path);
                    }
                }
                snippets.sort_unstable();
                let mut expanded = String::new();
                for path in snippets {
                    expanded.push_str(&fs::read_to_string(path)?);
                    expanded.push('\n');
                }
                ruleset = ruleset.replace(include, &expanded);
            }
            // Accept only self-contained batches after expanding the packaged drop-ins.
            ensure!(
                !ruleset
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .any(|word| word == "include"),
                "Shield requires a self-contained ruleset"
            );
            let candidate = dir.join("shield-candidate.nft");
            chonk_lib::write_private_config(&candidate, &ruleset)?;
            let file = candidate
                .to_str()
                .context("Expected a UTF-8 staged ruleset path")?;
            execute("nft", &["-c", "-f", file])?;
            let rules = execute("nft", &["list", "ruleset"])?;
            chonk_lib::write_private_config(&backup_path, &format!("flush ruleset\n{rules}"))?;
            execute("nft", &["-c", "-f", backup]).context("Checking rollback snapshot")?;
            let token = chonk_lib::utc_now()?;
            let unit = format!("chonkos-shield-rollback-{}", std::process::id());
            let deadline = chonk_lib::utc_after(confirm)?;
            let state = json!({"deadline":deadline,"target":target,"backup":backup,"token":token,"unit":unit,"deadline_ms":now_ms()?+confirm*1000});
            chonk_lib::write_public_config(&marker, &state.to_string())?;
            // Arm before applying so a lost connection cannot strand the new policy.
            if let Err(error) = execute(
                "systemd-run",
                &[
                    "--collect",
                    "--unit",
                    &unit,
                    "--on-active",
                    &format!("{confirm}s"),
                    "--timer-property=AccuracySec=1s",
                    "--property=Restart=on-failure",
                    "--property=RestartSec=2s",
                    "--property=StartLimitIntervalSec=0",
                    "--",
                    WORKER,
                    "shield",
                    "rollback",
                    &token,
                ],
            ) {
                fs::remove_file(&marker)?;
                return Err(error).context("Scheduling firewall rollback");
            }
            if let Err(error) = execute(
                "timeout",
                &[
                    "--kill-after=2s",
                    &format!("{}s", confirm - 3),
                    "nft",
                    "-f",
                    file,
                ],
            ) {
                restore(&marker, backup, &mut execute)?;
                return Err(error);
            }
            Ok(state)
        }
        Shield::Confirm => {
            let state = state.context("No firewall change is pending")?;
            ensure!(
                state["deadline_ms"].as_u64().unwrap_or(0) > now_ms()?,
                "Confirmation deadline expired. Wait for firewall rollback"
            );
            let unit = state["unit"].as_str().context("Missing timer unit")?;
            fs::remove_file(&marker)?;
            let timer_stopped = execute("systemctl", &["stop", &format!("{unit}.timer")]).is_ok();
            Ok(json!({"confirmed":true,"timer_stopped":timer_stopped}))
        }
        Shield::Rollback { token } => {
            if state.as_ref().is_some_and(|s| s["token"] == token) {
                restore(&marker, backup, &mut execute)?;
            }
            Ok(json!({"pending":pending(&marker)?}))
        }
        Shield::Status => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn shield_duration_bounds() {
        for (duration, valid) in [
            ("15s", true),
            ("60s", true),
            ("10m", true),
            ("5s", false),
            ("11m", false),
            ("60s; rm -rf /", false),
        ] {
            assert_eq!(
                crate::cli::Cli::try_parse_from([
                    "whisker",
                    "shield",
                    "apply",
                    "--confirm",
                    duration
                ])
                .is_ok(),
                valid,
                "{duration}"
            );
        }
    }

    #[test]
    fn confirmation_and_timer_delivery() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        let target = path.join("target.nft");
        fs::write(&target, "table inet target {}")?;
        let marker = path.join("shield-pending.json");
        let mut calls = Vec::new();
        let mut execute = |program: &str, args: &[&str]| {
            if program == "systemd-run" {
                assert!(marker.exists());
                assert!(args.windows(2).any(|pair| pair == ["--on-active", "15s"]));
            }
            calls.push((program.to_owned(), args.join(" ")));
            Ok("table inet original {}\n".into())
        };
        for confirm in [true, false] {
            let state = run_at(
                Shield::Apply {
                    file: target.clone(),
                    confirm: 15,
                },
                path,
                &mut execute,
            )?;
            assert_eq!(pending(&marker)?, Some(state.clone()));
            let token = state["token"].as_str().unwrap().to_owned();
            if confirm {
                assert_eq!(
                    run_at(Shield::Confirm, path, &mut execute)?["confirmed"],
                    true
                );
            }
            if !confirm {
                let mut expired = state;
                expired["deadline_ms"] = 0.into();
                fs::write(&marker, expired.to_string())?;
                assert!(run_at(Shield::Confirm, path, &mut execute).is_err());
                assert!(marker.exists());
            }
            // Deliver the callback that the fake timer would invoke at expiration.
            run_at(Shield::Rollback { token }, path, &mut execute)?;
            assert!(!marker.exists());
        }
        assert_eq!(
            fs::read_to_string(path.join("shield-backup.nft"))?,
            "flush ruleset\ntable inet original {}\n"
        );
        assert_eq!(
            calls
                .iter()
                .filter(|(cmd, args)| cmd == "nft"
                    && args.starts_with("-f ")
                    && args.ends_with("shield-backup.nft"))
                .count(),
            1
        );
        Ok(())
    }
}
