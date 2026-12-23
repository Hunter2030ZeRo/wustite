//! Black-box tests of the installed command interface.
#![allow(
    unused_crate_dependencies,
    reason = "the tests run the CLI as a separate process"
)]
use std::process::{Command, Output};

fn fixture(name: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_wrt"))
        .arg("run")
        .arg(format!("tests/fixtures/{name}"))
        .arg("--example")
        .output()
        .unwrap()
}

#[test]
fn typescript_imports_host_and_loop() {
    let out = fixture("main.ts");
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("passed"));
}

#[test]
fn rejected_entry_stops_event_loop() {
    let out = fixture("reject.mjs");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("entry failed"));
}

#[cfg(unix)]
#[test]
fn child_stdout_and_duplex_descriptor() {
    let out = fixture("child.js");
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
}
