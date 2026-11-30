include!("../../../tests/json_contract.rs");

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_whisker")
}

#[test]
fn command_json_contract() {
    let mut cmd = Command::new(binary());
    cmd.args(["shield", "status", "--json"]);
    let mut value = response(&mut cmd, 0);
    let pending = value.as_object_mut().unwrap().remove("pending").unwrap();
    assert!(pending.is_null() || pending.is_object());
    assert_eq!(value, json!({"schema_version":1}));
}

#[test]
fn successful_watch_has_versioned_metadata() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cmd = Command::new(binary());
    cmd.args([
        "watch",
        &listener.local_addr().unwrap().to_string(),
        "--timeout",
        "2",
        "--json",
    ]);
    let mut value = response(&mut cmd, 0);
    assert!(value
        .as_object_mut()
        .unwrap()
        .remove("wait_ms")
        .unwrap()
        .is_u64());
    assert_eq!(value, json!({"schema_version":1,"open":true}));
}
