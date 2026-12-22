//! The tunnel to one site. The crate `vpn` keeps it up, with its sessions and its reconnection;
//! which traffic goes into it is decided for all sites together in `ways`.

use crate::{
    forward::{Server, ask},
    message::{A, Question},
    ways::mark,
};
use account::{Account, Caller, Owner, SiteId};
use nix::sys::socket::SockType;
use std::{
    fs,
    net::{IpAddr, SocketAddr, TcpStream},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use vpn::{
    Dns, Linux, Peer, Reason, Request, Status, System, Traffic, Tunnel, Vpn, kernel, plan::Device,
    system::connect_with,
};

/// What the owner was allowed was checked before.
const OURSELVES: Caller = Caller {
    uid: 0,
    administrator: true,
};

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// This computer, with a tunnel that takes no traffic by itself.
struct Machine {
    linux: Linux,
    number: u8,
    worked: AtomicBool,
}

impl Machine {
    fn device(&self) -> Device {
        Device::Site(self.number)
    }
}

impl System for Machine {
    fn uptime(&self) -> Duration {
        self.linux.uptime()
    }
    fn awake(&self) -> Duration {
        self.linux.awake()
    }
    fn wall(&self) -> i64 {
        self.linux.wall()
    }
    fn network(&self) -> Vec<String> {
        self.linux.network()
    }
    fn resolve(&self, tunnel: &Tunnel, _held: bool) -> Vec<SocketAddr> {
        // Our own name server leaves these names to the usual servers.
        self.linux.resolve(tunnel, false)
    }
    fn configure(&self, tunnel: &Tunnel, server: SocketAddr) -> Result<(), Reason> {
        kernel::configure(self.device(), tunnel, server)?;
        // A strict reverse path filter then looks at the site's own table.
        let name = self.device().name();
        fs::write(
            format!("/proc/sys/net/ipv4/conf/{name}/src_valid_mark"),
            "1",
        )
        .map_err(|error| Reason::Kernel("a setting of the tunnel", error.to_string()))
    }
    fn hold(&self, _: &Tunnel, _: SocketAddr) -> Result<Dns, Reason> {
        self.worked.store(true, Ordering::Relaxed);
        Ok(Dns::Set)
    }
    fn peer(&self) -> Result<Option<Peer>, Reason> {
        kernel::peer(self.device())
    }
    fn ask_gateway(&self, gateway: IpAddr) -> bool {
        connect(gateway, 443, self.number, Duration::from_secs(5)).is_some()
    }
    fn remove(&self) -> Result<(), Reason> {
        self.worked.store(false, Ordering::Relaxed);
        kernel::remove_interface(self.device())
    }
}

/// A connection through this site, whatever the rules say.
fn connect(to: IpAddr, port: u16, number: u8, limit: Duration) -> Option<TcpStream> {
    let socket = kernel::marked(to, SockType::Stream, mark(number)).ok()?;
    connect_with(socket, (to, port).into(), limit).ok()
}

/// How many milliseconds a connection through this site takes. Without a place to connect to, how
/// long its DNS server takes.
pub fn measure(number: u8, dns: &[IpAddr], test: Option<&(String, u16)>) -> Option<u32> {
    const LIMIT: Duration = Duration::from_secs(3);
    let servers: Vec<Server> = dns.iter().map(|ip| (*ip, mark(number))).collect();
    let time = |work: &dyn Fn() -> Option<()>| {
        let start = Instant::now();
        work().and_then(|()| u32::try_from(start.elapsed().as_millis()).ok())
    };
    let work: Box<dyn Fn() -> Option<()>> = match test {
        Some((host, port)) => {
            let to = host.parse().ok().or_else(|| {
                let (_, answer) = ask(&servers, &Question::new(host, A)?)?;
                answer.follow(host)?.addresses.first().copied()
            })?;
            Box::new(move || connect(to, *port, number, LIMIT).map(drop))
        }
        None => Box::new(move || ask(&servers, &Question::new("localhost", A)?).map(drop)),
    };
    // The first packet can wait for a handshake.
    (0..2).filter_map(|_| time(&*work)).min()
}

pub struct Site {
    pub number: u8,
    machine: Arc<Machine>,
    pub vpn: Vpn,
    /// A person was asked to sign in for it.
    pub asked: AtomicBool,
    /// Why the last try did not even start, and when the next one is due.
    refused: Mutex<(Option<Reason>, Duration)>,
    pub milliseconds: Mutex<Option<u32>>,
    stopped: Mutex<bool>,
    wake: Condvar,
}

impl Site {
    pub fn new(number: u8) -> Result<Arc<Self>, Reason> {
        let machine = Arc::new(Machine {
            linux: Linux::new(),
            number,
            worked: AtomicBool::new(false),
        });
        let site = Arc::new(Self {
            number,
            vpn: Vpn::new(machine.clone())?,
            machine,
            asked: AtomicBool::new(false),
            refused: Mutex::default(),
            milliseconds: Mutex::default(),
            stopped: Mutex::new(false),
            wake: Condvar::new(),
        });
        let own = site.clone();
        // One each, since a hub or server that does not answer must not hold up the others.
        thread::spawn(move || own.run());
        Ok(site)
    }

    fn run(&self) {
        loop {
            self.vpn.run_due();
            let left = self.vpn.next_due().unwrap_or(Duration::from_secs(3600));
            let stopped = lock(&self.stopped);
            if *stopped {
                return;
            }
            if !left.is_zero() {
                drop(self.wake.wait_timeout(stopped, left));
            }
        }
    }

    pub fn connect(
        &self,
        account: &Arc<Account>,
        owner: Owner,
        (site, vpn, mtu): (SiteId, String, Option<u32>),
        ask: bool,
        next: Duration,
    ) {
        let request = Request {
            site,
            vpn,
            // The tunnel may carry anything, since a name can lead anywhere.
            traffic: Some(Traffic::All),
            mtu,
            unattended: !ask,
        };
        self.asked.store(ask, Ordering::Relaxed);
        let refused = self.vpn.connect(account, owner, request).err();
        *lock(&self.refused) = (refused, next);
        self.look();
    }

    /// Why there is no tunnel, and when to try again.
    pub fn ended(&self) -> (Option<Reason>, Duration) {
        let (refused, next) = lock(&self.refused).clone();
        (refused.or_else(|| self.vpn.ended()), next)
    }

    /// Whether the tunnel worked since it was made.
    pub fn worked(&self) -> bool {
        self.machine.worked.load(Ordering::Relaxed)
    }

    pub fn status(&self) -> Status {
        self.vpn.status()
    }

    /// Looks at the tunnel at once.
    pub fn look(&self) {
        self.vpn.network_changed();
        self.wake.notify_all();
    }

    pub fn answer(&self, link: &str) -> Result<(), Reason> {
        self.vpn.answer(OURSELVES, link)?;
        self.look();
        Ok(())
    }

    pub fn renew(&self) -> Result<(), Reason> {
        self.vpn.renew(OURSELVES)
    }

    /// Takes the tunnel away. A request that still runs ends by itself and changes nothing.
    pub fn stop(&self) {
        let _ = self.vpn.disconnect(OURSELVES);
        *lock(&self.stopped) = true;
        self.wake.notify_all();
    }
}
