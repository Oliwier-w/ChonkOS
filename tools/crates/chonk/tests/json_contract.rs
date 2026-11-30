include!("../../../tests/json_contract.rs");

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_chonk")
}

#[test]
fn command_json_contract() {
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(binary());
    cmd.args(["init", "--json"])
        .env("XDG_CONFIG_HOME", dir.path())
        .env("PATH", dir.path());
    let first = response(&mut cmd, 0);
    assert_eq!(first["files"].as_array().unwrap().len(), 8);
    let base = dir.path().join("chonkos");
    let config = base.join("chonk.toml");
    assert!(config.is_file());
    for folder in ["sway", "waybar", "foot", "fuzzel", "mako", "tmux"] {
        assert!(base.join("overrides").join(folder).is_dir());
    }
    let override_path = base.join("overrides/sway/custom.conf");
    let custom = b"# Local override\n";
    std::fs::write(&override_path, custom).unwrap();
    let saved = b"schema_version = 1\n# Local configuration\n";
    std::fs::write(&config, saved).unwrap();
    assert_eq!(
        response(&mut cmd, 0),
        json!({"schema_version":1,"dry_run":false,"files":[],"warnings":[]})
    );
    assert_eq!(std::fs::read(&config).unwrap(), saved);
    response(cmd.arg("--force"), 0);
    assert_ne!(std::fs::read(&config).unwrap(), saved);
    assert_eq!(std::fs::read(override_path).unwrap(), custom);
}
