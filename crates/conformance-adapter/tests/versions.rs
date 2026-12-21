use serde_json::Value;
use std::process::Command;

#[test]
fn packages_match_sdk_version() {
    let output = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version=1", "--no-deps", "--offline"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let workspace: Value = serde_json::from_slice(&output.stdout).unwrap();
    for package in workspace["packages"].as_array().unwrap() {
        assert_eq!(
            package["version"],
            duckpanel::SDK_VERSION,
            "{}",
            package["name"]
        );
    }

    let guest: Value = serde_json::from_str(include_str!(
        "../../tauri-plugin-duckpanel/guest-js/package.json"
    ))
    .unwrap();
    assert_eq!(guest["version"], duckpanel::SDK_VERSION, "guest-js");
}
