//! What the VPN needs from the machine. Tests put their own in its place.

use crate::{
    dns::{self, Dns, Names},
    kernel::{self, Peer},
    plan::{self, Device, SPACE, Tunnel},
    reason::Reason,
};
use account::Platform;
use nix::{
    sys::{
        socket::{SockType, SockaddrStorage, connect, setsockopt, sockopt},
        time::TimeVal,
    },
    time::{ClockId, clock_gettime},
};
use std::{
    io,
    net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs},
    os::fd::{AsRawFd, OwnedFd},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub trait System: Send + Sync {
    /// Time that goes on while the machine sleeps.
    fn uptime(&self) -> Duration;
    /// Time that stands still while it sleeps.
    fn awake(&self) -> Duration;
    /// Seconds since 1970.
    fn wall(&self) -> i64;
    /// What tells this network from another one. Empty means no network.
    fn network(&self) -> Vec<String>;
    /// The server's addresses. While the tunnel is `held` they are asked for past it.
    fn resolve(&self, tunnel: &Tunnel, held: bool) -> Vec<SocketAddr>;
    /// Makes the interface and starts a new handshake. No traffic goes there yet.
    fn configure(&self, tunnel: &Tunnel, server: SocketAddr) -> Result<(), Reason>;
    /// Sends traffic into the tunnel, or puts back what somebody else took away.
    fn hold(&self, tunnel: &Tunnel, server: SocketAddr) -> Result<Dns, Reason>;
    /// `None` when the interface is gone.
    fn peer(&self) -> Result<Option<Peer>, Reason>;
    /// Whether the gateway answers through the tunnel.
    fn ask_gateway(&self, gateway: IpAddr) -> bool;
    /// Removes everything of ours.
    fn remove(&self) -> Result<(), Reason>;
}

/// This computer. It is also the account library's way to the network: while the tunnel holds
/// traffic back without working, the hub is asked past it, or a changed server address could never
/// arrive.
#[derive(Default)]
pub struct Linux {
    held: AtomicBool,
    /// The VPN's servers, which cannot be asked past the VPN.
    dns: Mutex<Vec<IpAddr>>,
    working: AtomicBool,
}

impl Linux {
    pub fn new() -> Self {
        Self::default()
    }

    fn vpn_dns(&self) -> Vec<IpAddr> {
        self.dns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

fn clock(id: ClockId) -> Duration {
    clock_gettime(id).map_or(Duration::ZERO, Duration::from)
}

impl System for Linux {
    fn uptime(&self) -> Duration {
        clock(ClockId::CLOCK_BOOTTIME)
    }

    fn awake(&self) -> Duration {
        clock(ClockId::CLOCK_MONOTONIC)
    }

    fn wall(&self) -> i64 {
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        i64::try_from(since.unwrap_or_default().as_secs()).unwrap_or(i64::MAX)
    }

    fn network(&self) -> Vec<String> {
        kernel::network()
    }

    fn resolve(&self, tunnel: &Tunnel, held: bool) -> Vec<SocketAddr> {
        let (host, port) = (tunnel.host.as_str(), tunnel.port);
        if held {
            let found = dns::ask_outside(host, &tunnel.dns);
            return found.into_iter().map(|ip| (ip, port).into()).collect();
        }
        let mut found: Vec<_> = (host, port)
            .to_socket_addrs()
            .into_iter()
            .flatten()
            .collect();
        found.dedup();
        found
    }

    fn configure(&self, tunnel: &Tunnel, server: SocketAddr) -> Result<(), Reason> {
        self.working.store(false, Ordering::Relaxed);
        kernel::configure(Device::Vpn, tunnel, server)
    }

    fn hold(&self, tunnel: &Tunnel, server: SocketAddr) -> Result<Dns, Reason> {
        let link = kernel::interface(Device::Vpn)?;
        let port = kernel::peer(Device::Vpn)?.unwrap_or_default().port;
        let resolved = dns::uses_resolved();
        let ours_only = resolved && !tunnel.dns.is_empty();
        kernel::set_routes(&SPACE, &plan::routes(tunnel, &kernel::direct()?))?;
        let rules = plan::rules(tunnel, server, port, &kernel::listening(), ours_only);
        kernel::set_rules(&SPACE, &rules)?;
        *self.dns.lock().unwrap_or_else(PoisonError::into_inner) = tunnel.dns.clone();
        self.held.store(true, Ordering::Relaxed);
        Ok(match link {
            _ if tunnel.dns.is_empty() => Dns::NotGiven,
            _ if !resolved => Dns::NoResolved,
            Some(link) => dns::set(&names(tunnel), link),
            None => Dns::Refused,
        })
    }

    fn peer(&self) -> Result<Option<Peer>, Reason> {
        let peer = kernel::peer(Device::Vpn)?;
        let answered = peer.is_some_and(|peer| peer.handshake.is_some());
        self.working.store(answered, Ordering::Relaxed);
        Ok(peer)
    }

    fn ask_gateway(&self, gateway: IpAddr) -> bool {
        TcpStream::connect_timeout(&(gateway, 443).into(), Duration::from_secs(5)).is_ok()
    }

    fn remove(&self) -> Result<(), Reason> {
        self.held.store(false, Ordering::Relaxed);
        self.working.store(false, Ordering::Relaxed);
        kernel::remove()
    }
}

fn names(tunnel: &Tunnel) -> Names {
    let mut domains: Vec<_> = tunnel.search.iter().map(|n| (n.clone(), false)).collect();
    if tunnel.all {
        // Every name, before any other interface's servers.
        domains.push((".".into(), true));
    }
    Names {
        servers: tunnel.dns.clone(),
        domains,
        rest: tunnel.all,
        unsigned: false,
    }
}

impl Platform for Linux {
    fn connect(&self, host: &str, port: u16, limit: Duration) -> io::Result<TcpStream> {
        let blocked = self.held.load(Ordering::Relaxed) && !self.working.load(Ordering::Relaxed);
        if !blocked {
            return account::Machine.connect(host, port, limit);
        }
        connect_past(host, port, limit, &self.vpn_dns())
    }
}

/// Connects past every VPN of ours, without its DNS servers.
pub fn connect_past(
    host: &str,
    port: u16,
    limit: Duration,
    not: &[IpAddr],
) -> io::Result<TcpStream> {
    let end = Instant::now() + limit;
    let mut last = io::ErrorKind::NotFound.into();
    for address in dns::ask_outside(host, not) {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let connected = kernel::outside(address, SockType::Stream)
            .and_then(|socket| connect_with(socket, (address, port).into(), left));
        match connected {
            Ok(stream) => return Ok(stream),
            Err(error) => last = error,
        }
    }
    Err(last)
}

/// Connects a socket that was made with its mark or port.
pub fn connect_with(
    socket: OwnedFd,
    address: SocketAddr,
    limit: Duration,
) -> io::Result<TcpStream> {
    let millis = i64::try_from(limit.as_millis()).unwrap_or(i64::MAX);
    // On Linux this limits the connecting as well.
    let time = TimeVal::new(millis / 1000, millis % 1000 * 1000);
    setsockopt(&socket, sockopt::SendTimeout, &time)?;
    connect(socket.as_raw_fd(), &SockaddrStorage::from(address))?;
    setsockopt(&socket, sockopt::SendTimeout, &TimeVal::new(0, 0))?;
    Ok(socket.into())
}
