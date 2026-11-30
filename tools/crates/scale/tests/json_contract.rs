include!("../../../tests/json_contract.rs");

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_scale")
}

#[test]
fn command_json_contract() {
    let mut cmd = Command::new(binary());
    cmd.args(["ram", "--top", "0", "--json"]);
    let mut value = response(&mut cmd, 0);
    assert!(value.as_object_mut().unwrap().remove("zram").is_some());
    assert_eq!(value, json!({"schema_version":1,"rows":[],"unit":"bytes"}));
}
