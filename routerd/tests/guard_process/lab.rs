//! The lab script refuses to start by accident. Nothing here runs it.

use std::process::Command;

const SCRIPT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/lab/p35_stalled_store.sh"
);

#[test]
fn the_lab_script_needs_to_be_told_that_the_machine_is_disposable() {
    for args in [&[][..], &["--guard", "/bin/true", "--tests", "/bin/true"]] {
        let output = Command::new("bash")
            .arg(SCRIPT)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        let text = String::from_utf8(output.stderr).unwrap();
        assert!(text.contains("--disposable-vm"), "{text}");
    }
    let parsed = Command::new("bash").args(["-n", SCRIPT]).status().unwrap();
    assert!(parsed.success());
}
