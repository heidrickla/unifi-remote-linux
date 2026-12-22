//! For tests that change the machine they run on: a virtual machine made for them, never another.

use std::{fs, process::Command};

/// Whether this is that machine. Everywhere else such a test does nothing and says so.
pub fn is_ours() -> bool {
    let name = fs::read_to_string("/etc/uur-test-machine");
    let ours = name.is_ok_and(|name| name.trim() == "net-files");
    if !ours {
        println!("not run: only in the virtual machine of tests/net-files-vm");
    }
    ours
}

/// Runs a script and gives its output; stops the test when it fails.
pub fn sh(script: &str) -> String {
    let (good, text) = try_sh(script);
    assert!(good, "{script}\n{text}");
    text
}

pub fn try_sh(script: &str) -> (bool, String) {
    let output = Command::new("bash").args(["-c", script]).output();
    let output = output.expect("bash runs");
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text += &String::from_utf8_lossy(&output.stderr);
    (output.status.success(), text.trim_end().to_owned())
}

/// Says that something was shown.
pub fn ok(what: &str) {
    println!("ok: {what}");
}
