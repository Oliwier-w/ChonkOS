include!("../../../tests/json_contract.rs");

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_seal")
}

#[test]
fn command_json_contract() {
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(binary());
    cmd.args(["list", "--json", "--store"]).arg(dir.path());
    assert_eq!(
        response(&mut cmd, 0),
        json!({"schema_version":1,"snapshots":[]})
    );
}
