//! What the rest needs from the machine: the network, the time, and what this computer is called.
//! Tests put their own in its place.

use nix::time::{ClockId, clock_gettime};
use rustls::pki_types::CertificateDer;
use std::{
    fs, io,
    net::{Ipv4Addr, TcpStream, ToSocketAddrs},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub trait Platform: Send + Sync {
    fn connect(&self, host: &str, port: u16, limit: Duration) -> io::Result<TcpStream> {
        let end = Instant::now() + limit;
        let mut last = io::ErrorKind::NotFound.into();
        for address in (host, port).to_socket_addrs()? {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match TcpStream::connect_timeout(&address, left) {
                Ok(socket) => return Ok(socket),
                Err(error) => last = error,
            }
        }
        Err(last)
    }

    /// Routers of the wired and WiFi networks this machine is on.
    fn gateways(&self) -> Vec<Ipv4Addr> {
        let table = fs::read_to_string("/proc/net/route").unwrap_or_default();
        // Type 1 is Ethernet, which WiFi reports as well; tunnels and VPNs have others.
        default_routes(&table, |interface| {
            fs::read_to_string(format!("/sys/class/net/{interface}/type"))
                .is_ok_and(|kind| kind.trim() == "1")
        })
    }

    /// The time of day, in milliseconds since 1970.
    fn wall_ms(&self) -> i64 {
        let since = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
    }

    /// Time that never jumps and goes on while the machine sleeps.
    fn uptime(&self) -> Duration {
        clock_gettime(ClockId::CLOCK_BOOTTIME).map_or(Duration::ZERO, Duration::from)
    }

    /// Certificates to trust besides the system's.
    fn extra_roots(&self) -> Vec<CertificateDer<'static>> {
        Vec::new()
    }

    fn user_agent(&self) -> String {
        format!(
            "unifi-remote-linux/{} (Linux; {})",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::ARCH
        )
    }

    /// What the administrator sees this device as: its host name and its maker.
    fn device(&self) -> (String, String) {
        let name = nix::unistd::gethostname()
            .ok()
            .and_then(|name| name.into_string().ok())
            .unwrap_or_else(|| "Linux".into());
        let maker = fs::read_to_string("/sys/class/dmi/id/sys_vendor").unwrap_or_default();
        let maker = match maker.trim() {
            "" => "Linux".to_owned(),
            maker => maker.chars().take(64).collect(),
        };
        (name, maker)
    }

    /// Whether signatures keep their base64 padding. No specification says what the servers want.
    fn pad_signatures(&self) -> bool {
        false
    }
}

/// This computer.
pub struct Machine;

impl Platform for Machine {}

fn default_routes(table: &str, wanted: impl Fn(&str) -> bool) -> Vec<Ipv4Addr> {
    let mut found = Vec::new();
    for line in table.lines().skip(1) {
        let mut fields = line.split_whitespace();
        let (Some(interface), Some("00000000"), Some(gateway)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        // The kernel prints the address as a number in this machine's byte order.
        let Ok(gateway) = u32::from_str_radix(gateway, 16) else {
            continue;
        };
        let gateway = Ipv4Addr::from(gateway.to_ne_bytes());
        if gateway.is_private() && !found.contains(&gateway) && wanted(interface) {
            found.push(gateway);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateways_are_the_private_default_routes_of_real_networks() {
        let table = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\n\
            eth0\t00000000\t014DA8C0\t0003\t0\t0\t100\t00000000\n\
            wlan0\t00000000\t014DA8C0\t0003\t0\t0\t600\t00000000\n\
            wg0\t00000000\t0100000A\t0003\t0\t0\t50\t00000000\n\
            eth1\t00000000\t08080808\t0003\t0\t0\t100\t00000000\n\
            eth0\t004DA8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\n\
            torn\t00000000\n";
        let found = default_routes(table, |interface| interface != "wg0");
        assert_eq!(found, [Ipv4Addr::new(192, 168, 77, 1)]);
        assert!(default_routes("", |_| true).is_empty());
    }
}
