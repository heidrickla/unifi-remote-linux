//! What the agent tells about this machine.

use proto::setup::{Agent, PLATFORM, mac_address, version_field};
use std::{fs, path::Path};

pub const CAPABILITIES: proto::setup::Capabilities = proto::setup::Capabilities {
    desktop: true,
    input: true,
    clipboard: true,
    privileged_control: true,
};
pub const RELAY_PING: Option<std::time::Duration> = None;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The most addresses a pairing may name.
const MAX_ADDRESSES: usize = 64;

pub fn arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    }
}

pub fn user_agent() -> String {
    format!("unifi-remote-linux/{VERSION} (Linux; {})", arch())
}

pub fn agent() -> Agent {
    let release = fs::read_to_string("/etc/os-release").unwrap_or_default();
    Agent {
        version: version_field(VERSION),
        platform: PLATFORM,
        os_version: version_field(&os_version(&release)),
        arch: arch(),
    }
}

fn os_version(release: &str) -> String {
    release
        .lines()
        .find_map(|line| line.strip_prefix("VERSION_ID="))
        .unwrap_or_default()
        .trim_matches(['"', '\''])
        .into()
}

/// The machine's hardware addresses: those in use first, real cards before virtual ones.
pub fn mac_addresses() -> Vec<String> {
    interfaces(Path::new("/sys/class/net"))
}

fn interfaces(net: &Path) -> Vec<String> {
    const ETHERNET: &str = "1";
    let mut found: Vec<(bool, bool, String)> = fs::read_dir(net)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let read = |name: &str| {
                let text = fs::read_to_string(path.join(name)).unwrap_or_default();
                text.trim().to_owned()
            };
            if read("type") != ETHERNET {
                return None;
            }
            let address = usable(&read("address"))?;
            // The kernel says "unknown" for drivers that do not report a state.
            let down = read("operstate") == "down";
            Some((down, !path.join("device").exists(), address))
        })
        .collect();
    found.sort();
    let mut addresses: Vec<String> = Vec::new();
    for (_, _, address) in found {
        if !addresses.contains(&address) && addresses.len() < MAX_ADDRESSES {
            addresses.push(address);
        }
    }
    addresses
}

fn usable(text: &str) -> Option<String> {
    let address = mac_address(text)?;
    let first = u8::from_str_radix(address.get(..2)?, 16).ok()?;
    let multicast = first & 1 == 1;
    let nobody = matches!(address.as_str(), "00:00:00:00:00:00" | "02:00:00:00:00:00");
    (!multicast && !nobody).then_some(address)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_version_is_digits_and_dots() {
        assert_eq!(os_version("NAME=\"X\"\nVERSION_ID=\"26.10\"\n"), "26.10");
        assert_eq!(os_version("VERSION_ID=13"), "13");
        assert_eq!(os_version("NAME=Arch"), "");
    }

    #[test]
    fn addresses_are_ordered_and_filtered() {
        let net = std::env::temp_dir().join(format!("uur-net-{}", std::process::id()));
        for (name, kind, address, state, real) in [
            ("lo", "772", "00:00:00:00:00:00", "unknown", false),
            ("bridge0", "1", "0a:00:00:00:00:01", "up", false),
            ("eth0", "1", "AA:00:00:00:00:02", "up", true),
            ("eth1", "1", "aa:00:00:00:00:03", "down", true),
            ("ppp0", "512", "aa:00:00:00:00:04", "up", false),
            ("odd0", "1", "01:00:00:00:00:05", "up", true),
            ("vlan0", "1", "aa:00:00:00:00:02", "up", false),
            ("null0", "1", "02:00:00:00:00:00", "up", true),
        ] {
            let dir = net.join(name);
            fs::create_dir_all(&dir).unwrap();
            for (file, text) in [("type", kind), ("address", address), ("operstate", state)] {
                fs::write(dir.join(file), format!("{text}\n")).unwrap();
            }
            if real {
                fs::create_dir_all(dir.join("device")).unwrap();
            }
        }
        let found = interfaces(&net);
        fs::remove_dir_all(&net).unwrap();
        assert_eq!(
            found,
            [
                "aa:00:00:00:00:02",
                "0a:00:00:00:00:01",
                "aa:00:00:00:00:03"
            ]
        );
    }
}
