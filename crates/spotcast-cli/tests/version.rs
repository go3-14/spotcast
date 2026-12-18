use std::process::Command;

#[test]
fn version_flag_prints_crate_version() {
    let output = Command::new(env!("CARGO_BIN_EXE_spotcast"))
        .arg("--version")
        .output()
        .expect("failed to run spotcast");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("stdout is not UTF-8");
    assert_eq!(
        stdout.trim(),
        format!("spotcast {}", env!("CARGO_PKG_VERSION"))
    );
}
