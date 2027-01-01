#[cfg(target_os = "macos")]
include!("mac.rs");
#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("Use unifi-remote-agent on Linux.");
}
