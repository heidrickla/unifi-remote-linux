//! The name server for the names of the rules. systemd-resolved sends it those domains and nothing
//! else. Before a program gets an address from here, the way to that address is set.

use crate::message::{
    A, AAAA, ANY, Answer, FAILED, Found, GOOD, HTTPS, NOT_DONE, Question, SHORT, SVCB,
};
use nix::sys::socket::SockType;
use std::{
    hash::{BuildHasher, Hasher, RandomState},
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use vpn::{
    kernel::{self, MARK},
    plan::is_unicast,
    system::connect_with,
};

/// On an interface of our own. Only this machine can ask there: packets that claim to come from
/// this address and do not are dropped by the kernel.
pub const PLACE: Ipv4Addr = Ipv4Addr::new(169, 254, 75, 53);
/// So many questions are worked on at the same time.
const QUESTIONS: usize = 128;
/// A chain of aliases that no server follows by itself is asked for in so many steps.
const STEPS: usize = 8;
/// One question may take this long. systemd-resolved waits a little longer.
const PATIENCE: Duration = Duration::from_secs(5);
/// How soon the threads notice that they should stop.
const BEAT: Duration = Duration::from_millis(250);

/// A server with the mark that leads to it.
pub type Server = (IpAddr, u32);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Way {
    /// Not a name of a VPN: the servers the machine usually asks.
    Usual,
    /// The servers of the site, none while it cannot be reached.
    Site(Vec<Server>),
}

/// What the answers depend on.
pub trait Names: Send + Sync {
    fn way(&self, name: &str) -> Way;
    /// Asks the machine's usual servers, and hands the answer on as it is.
    fn ask_usual(&self, question: &Question) -> Option<Vec<u8>>;
    fn ask(&self, servers: &[Server], question: &Question) -> Option<(Vec<u8>, Answer)>;
    /// Leads traffic for the addresses of this name where its rule says. `false` when that did not
    /// work, and the addresses must not be used.
    fn lead(&self, name: &str, found: &Found) -> bool;
}

/// The answer to a program here, `None` for something that is not a question.
pub fn respond(bytes: &[u8], names: &dyn Names) -> Option<Vec<u8>> {
    let question = Question::read(bytes)?;
    let servers = match names.way(&question.name) {
        Way::Site(servers) => servers,
        Way::Usual => {
            let answer = names.ask_usual(&question);
            let answer = answer.and_then(|bytes| hand_on(&bytes, &question, names));
            return Some(answer.unwrap_or_else(|| question.empty(FAILED)));
        }
    };
    let answer = match question.kind {
        A => chase(&question, &servers, names),
        // Through the sites there is only IPv4. With an empty answer nothing tries IPv6 beside them.
        AAAA | SVCB | HTTPS => Some(question.empty(GOOD)),
        ANY => Some(question.empty(NOT_DONE)),
        _ => names.ask(&servers, &question).and_then(|(bytes, answer)| {
            let harmless = !answer.has_addresses();
            harmless.then(|| answer.alone(&bytes, &question))
        }),
    };
    Some(answer.unwrap_or_else(|| question.empty(FAILED)))
}

fn hand_on(bytes: &[u8], question: &Question, names: &dyn Names) -> Option<Vec<u8>> {
    let id = u16::from_be_bytes(*bytes.first_chunk()?);
    let answer = Answer::read(bytes, id, question)?;
    if matches!(question.kind, A | AAAA)
        && let Some(found) = answer.follow(&question.name)
        && !names.lead(&question.name, &found)
    {
        return None;
    }
    Some(answer.alone(bytes, question))
}

/// The addresses of a name, through all its aliases.
fn chase(question: &Question, servers: &[Server], names: &dyn Names) -> Option<Vec<u8>> {
    let mut next = question.clone();
    let mut ttl = u32::MAX;
    for _ in 0..STEPS {
        let (_, answer) = names.ask(servers, &next)?;
        if answer.code != GOOD {
            return Some(question.empty(answer.code));
        }
        let mut found = answer.follow(&next.name)?;
        ttl = ttl.min(found.ttl);
        found.ttl = ttl;
        if found.addresses.is_empty() && found.last != next.name {
            next = Question::new(&found.last, A)?;
            continue;
        }
        // An address of this machine or of nobody could reach something here that trusts it.
        found.addresses.retain(|ip| ip.is_ipv4() && is_unicast(*ip));
        let led = found.addresses.is_empty() || names.lead(&question.name, &found);
        return led.then(|| question.addresses(&found));
    }
    None
}

/// Asks one server after the other, each through the site its mark stands for.
pub fn ask(servers: &[Server], question: &Question) -> Option<(Vec<u8>, Answer)> {
    let end = Instant::now() + PATIENCE;
    let mut refused = None;
    // Twice, since a packet can get lost.
    for (server, mark) in servers.iter().chain(servers) {
        let left = end.saturating_duration_since(Instant::now());
        let limit = left.min(Duration::from_millis(1500));
        if limit.is_zero() {
            break;
        }
        match ask_one(*server, *mark, question, limit) {
            // Another server may know more.
            Ok((bytes, answer)) if answer.code == FAILED || answer.code > 3 => {
                refused = Some((bytes, answer));
            }
            Ok(answer) => return Some(answer),
            Err(error) => log::debug!("a DNS server did not answer: {error}"),
        }
    }
    refused
}

fn ask_one(
    server: IpAddr,
    mark: u32,
    question: &Question,
    limit: Duration,
) -> io::Result<(Vec<u8>, Answer)> {
    let end = Instant::now() + limit;
    let id = RandomState::new().build_hasher().finish() as u16;
    let bytes = question.bytes(id);
    let socket: UdpSocket = kernel::marked(server, SockType::Datagram, mark)?.into();
    socket.connect((server, 53))?;
    socket.send(&bytes)?;
    let mut buffer = [0; 4096];
    let answer = loop {
        let left = end.saturating_duration_since(Instant::now());
        socket.set_read_timeout(Some(left.max(Duration::from_millis(1))))?;
        let length = socket.recv(&mut buffer)?;
        // Anything else is somebody's guess, and the real answer can still come.
        if let Some(answer) = Answer::read(&buffer[..length], id, question) {
            break (buffer[..length].to_vec(), answer);
        }
    };
    if !answer.1.cut {
        return Ok(answer);
    }
    let socket = kernel::marked(server, SockType::Stream, mark)?;
    let mut stream = connect_with(socket, (server, 53).into(), limit)?;
    stream.set_read_timeout(Some(limit))?;
    write_long(&mut stream, &bytes)?;
    let bytes = read_long(&mut stream)?;
    let answer = Answer::read(&bytes, id, question).filter(|answer| !answer.cut);
    let answer = answer.ok_or(io::ErrorKind::InvalidData)?;
    Ok((bytes, answer))
}

/// The machine's usual servers, past every tunnel.
pub fn ask_usual(question: &Question) -> Option<Vec<u8>> {
    let servers = vpn::dns::usual_servers(&[PLACE.into()]);
    let servers: Vec<_> = servers.into_iter().map(|server| (server, MARK)).collect();
    ask(&servers, question).map(|(bytes, _)| bytes)
}

fn write_long(stream: &mut TcpStream, bytes: &[u8]) -> io::Result<()> {
    let length = u16::try_from(bytes.len()).map_err(|_| io::ErrorKind::InvalidData)?;
    stream.write_all(&[&length.to_be_bytes(), bytes].concat())
}

fn read_long(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut length = [0; 2];
    stream.read_exact(&mut length)?;
    let mut bytes = vec![0; usize::from(u16::from_be_bytes(length))];
    stream.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// The running name server. It ends when this is dropped.
pub struct Forwarder {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Forwarder {
    /// The address has to be on an interface already.
    pub fn start(names: Arc<dyn Names>) -> io::Result<Self> {
        let socket = Arc::new(UdpSocket::bind((PLACE, 53))?);
        socket.set_read_timeout(Some(BEAT))?;
        let listener = TcpListener::bind((PLACE, 53))?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let busy = Arc::new(AtomicUsize::new(0));
        let short = {
            let (stop, busy, names) = (stop.clone(), busy.clone(), names.clone());
            move || {
                let mut buffer = [0; 4096];
                while !stop.load(Ordering::Relaxed) {
                    let Ok((length, from)) = socket.recv_from(&mut buffer) else {
                        // Nothing came, or the interface is gone for a moment.
                        continue;
                    };
                    let (question, socket) = (buffer[..length].to_vec(), socket.clone());
                    work(&busy, from, &names, move |names| {
                        if let Some(answer) = respond(&question, names)
                            && let Some(question) = Question::read(&question)
                        {
                            let _ = socket.send_to(&question.cut(answer, SHORT), from);
                        }
                    });
                }
            }
        };
        let long = {
            let stop = stop.clone();
            move || {
                while !stop.load(Ordering::Relaxed) {
                    let Ok((mut stream, from)) = listener.accept() else {
                        thread::sleep(BEAT);
                        continue;
                    };
                    work(&busy, from, &names, move |names| {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(PATIENCE));
                        let _ = stream.set_write_timeout(Some(PATIENCE));
                        while let Ok(question) = read_long(&mut stream) {
                            let answer = respond(&question, names);
                            if answer.is_none_or(|a| write_long(&mut stream, &a).is_err()) {
                                break;
                            }
                        }
                    });
                }
            }
        };
        Ok(Self {
            stop,
            threads: vec![thread::spawn(short), thread::spawn(long)],
        })
    }
}

impl Drop for Forwarder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

/// Does this for one of our own programs, on a thread of its own, unless there is too much to do.
fn work(
    busy: &Arc<AtomicUsize>,
    from: SocketAddr,
    names: &Arc<dyn Names>,
    task: impl FnOnce(&dyn Names) + Send + 'static,
) {
    if from.ip() != IpAddr::V4(PLACE) {
        return;
    }
    if busy.fetch_add(1, Ordering::Relaxed) >= QUESTIONS {
        busy.fetch_sub(1, Ordering::Relaxed);
        return;
    }
    let (busy, names) = (busy.clone(), names.clone());
    thread::spawn(move || {
        task(&*names);
        busy.fetch_sub(1, Ordering::Relaxed);
    });
}

/// Whatever comes from a program and from a server, no address gets out that was not led.
#[doc(hidden)]
pub fn fuzz(bytes: &[u8]) {
    use std::sync::Mutex;
    struct Any<'a>(&'a [u8], Mutex<Vec<IpAddr>>);
    impl Names for Any<'_> {
        fn way(&self, name: &str) -> Way {
            match name.starts_with('u') {
                true => Way::Usual,
                false => Way::Site(Vec::new()),
            }
        }
        fn ask_usual(&self, _: &Question) -> Option<Vec<u8>> {
            Some(self.0.to_vec())
        }
        fn ask(&self, _: &[Server], question: &Question) -> Option<(Vec<u8>, Answer)> {
            let id = u16::from_be_bytes(*self.0.first_chunk()?);
            Some((self.0.to_vec(), Answer::read(self.0, id, question)?))
        }
        fn lead(&self, _: &str, found: &Found) -> bool {
            self.1.lock().expect("one thread").extend(&found.addresses);
            true
        }
    }
    let half = usize::from(bytes.first().copied().unwrap_or_default()) + 1;
    let Some((question, server)) = bytes.split_at_checked(half) else {
        return;
    };
    let any = Any(server, Mutex::default());
    let Some(answer) = respond(&question[1..], &any) else {
        return;
    };
    let question = Question::read(&question[1..]).expect("it was answered");
    let read = Answer::read(&answer, question.id, &question).expect("our own answer");
    if let Way::Site(_) = any.way(&question.name) {
        if question.kind != A {
            return assert!(!read.has_addresses());
        }
        let led = any.1.into_inner().expect("one thread");
        let found = read.follow(&question.name).expect("no aliases");
        assert!(
            found
                .addresses
                .iter()
                .all(|ip| led.contains(ip) && is_unicast(*ip))
        );
    }
}
