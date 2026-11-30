use serde_json::{json, Value};
use std::process::Command;
use time::{format_description::well_known::Rfc3339, OffsetDateTime, UtcOffset};

fn response(command: &mut Command, expected_exit: i32) -> Value {
    let output=command.env("NO_COLOR","1").output().unwrap();
    assert_eq!(output.status.code(),Some(expected_exit),
        "stdout: {}\nstderr: {}",String::from_utf8_lossy(&output.stdout),String::from_utf8_lossy(&output.stderr));
    assert!(!output.stdout.contains(&27));
    assert!(!output.stderr.contains(&27));
    let mut value:Value=serde_json::from_slice(&output.stdout).unwrap();
    let fields=value.as_object_mut().unwrap();
    let timestamp=fields.remove("timestamp").unwrap();
    assert_eq!(OffsetDateTime::parse(timestamp.as_str().unwrap(),&Rfc3339).unwrap().offset(),UtcOffset::UTC);
    assert_eq!(fields["schema_version"],1);
    value
}

#[test]
fn invalid_arguments_have_one_versioned_error() {
    let mut command=Command::new(binary());
    command.args(["--invalid-option","--","--json"]);
    let mut value=response(&mut command,1);
    let message=value.as_object_mut().unwrap().remove("error").unwrap();
    assert!(message.as_str().is_some_and(|message|!message.trim().is_empty()));
    assert_eq!(value,json!({"schema_version":1}));
}
