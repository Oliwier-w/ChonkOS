include!("../../../tests/json_contract.rs");

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_nap")
}

#[cfg(target_os = "linux")]
#[test]
fn command_json_contract() {
    let mut cmd = Command::new(binary());
    cmd.args(["status", "--json"]);
    let value = response(&mut cmd, 0);
    assert_eq!(
        value.as_object().unwrap().keys().collect::<Vec<_>>(),
        [
            "ac",
            "batteries",
            "battery_status",
            "lid",
            "schema_version",
            "temperatures"
        ]
    );
    for field in ["ac", "batteries", "temperatures"] {
        assert!(value[field].is_array());
    }
}
