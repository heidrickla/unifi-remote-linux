//! HTTPS on this machine, with faults on demand.

use crate::{
    broker::{self, Broker, Viewer},
    clock::Clock,
    names,
    routes::{self, Reply, Request},
    seal,
    world::World,
};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use rustls::{
    ServerConfig, ServerConnection, StreamOwned,
    crypto::aws_lc_rs,
    pki_types::{CertificateDer, PrivateKeyDer},
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
};
use sha1::{Digest, Sha1};
use std::{
    collections::HashMap,
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use tungstenite::{
    Message,
    protocol::{Role, WebSocket},
};

pub(crate) type Stream = StreamOwned<ServerConnection, TcpStream>;

/// Which of the invented servers was reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Place {
    Cloud,
    Console9443,
    Console443,
}

/// What goes wrong with a request instead of an answer.
#[derive(Clone, Debug)]
pub enum Fault {
    /// An error in the usual envelope.
    Code(u16, String),
    /// Any answer at all.
    Reply(Reply),
    /// The connection is cut before an answer.
    Cut,
    /// Nothing happens until the client gives up.
    Hang,
    /// The raw bytes in place of an HTTP answer.
    Raw(Vec<u8>),
}

pub(crate) struct Shared {
    clock: Clock,
    pub world: Mutex<World>,
    pub broker: Broker,
    faults: Mutex<Vec<(String, Fault, u32)>>,
    seen: Mutex<Vec<Request>>,
    strangers: Mutex<Vec<String>>,
    listeners: Mutex<Vec<mpsc::Sender<String>>>,
    console_key: ConsoleKey,
    stop: AtomicBool,
}

#[derive(Debug)]
struct ConsoleKey(Mutex<Arc<CertifiedKey>>);

impl ResolvesServerCert for ConsoleKey {
    fn resolve(&self, _: ClientHello) -> Option<Arc<CertifiedKey>> {
        Some(lock(&self.0).clone())
    }
}

/// The console's key, shared with the TLS side.
#[derive(Debug)]
struct Resolver(Arc<Shared>);

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Shared")
    }
}

impl ResolvesServerCert for Resolver {
    fn resolve(&self, hello: ClientHello) -> Option<Arc<CertifiedKey>> {
        self.0.console_key.resolve(hello)
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// All the invented servers. They stop when this is dropped.
pub struct Mock {
    shared: Arc<Shared>,
    root: CertificateDer<'static>,
    places: HashMap<Place, SocketAddr>,
    names: Mutex<Vec<String>>,
    /// Addresses at which the console answers.
    consoles: Mutex<Vec<Ipv4Addr>>,
}

impl Mock {
    /// Servers whose clock a test moves.
    pub fn start() -> Self {
        Self::with_clock(Clock::set())
    }

    pub fn with_clock(clock: Clock) -> Self {
        let shared = Arc::new(Shared {
            world: Mutex::new(World::new(clock.clone())),
            clock,
            broker: Broker::default(),
            faults: Mutex::default(),
            seen: Mutex::default(),
            strangers: Mutex::default(),
            listeners: Mutex::default(),
            console_key: ConsoleKey(Mutex::new(self_signed())),
            stop: AtomicBool::new(false),
        });
        let names = vec![
            names::LOOKUP.to_owned(),
            names::HUB.to_owned(),
            names::CLOUD.to_owned(),
            names::ACCESS.to_owned(),
            names::SETTINGS.to_owned(),
            names::BROKER.to_owned(),
        ];
        let (root, cloud) = cloud_certificate(&names);
        let config = || {
            ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
                .with_safe_default_protocol_versions()
                .expect("TLS versions")
                .with_no_client_auth()
        };
        let console = config().with_cert_resolver(Arc::new(Resolver(shared.clone())));
        let console = Arc::new(console);
        let cloud = config().with_cert_resolver(Arc::new(Fixed(cloud)));
        let places = [
            (Place::Cloud, Arc::new(cloud)),
            (Place::Console9443, console.clone()),
            (Place::Console443, console),
        ];
        let places = places.map(|(place, config)| {
            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a free port");
            let address = listener.local_addr().expect("an address");
            let shared = shared.clone();
            thread::spawn(move || accept(&listener, place, &config, &shared));
            (place, address)
        });
        Self {
            shared,
            root,
            places: places.into(),
            names: Mutex::new(names),
            consoles: Mutex::new(vec![names::CONSOLE]),
        }
    }

    pub fn clock(&self) -> &Clock {
        &self.shared.clock
    }

    /// The authority behind the names' certificates.
    pub fn root(&self) -> CertificateDer<'static> {
        self.root.clone()
    }

    /// Connects as if the names and addresses were real. Any other is refused and noted.
    pub fn connect(&self, host: &str, port: u16) -> io::Result<TcpStream> {
        let place = self.place(host, port).ok_or_else(|| {
            lock(&self.shared.strangers).push(format!("{host}:{port}"));
            io::Error::from(io::ErrorKind::ConnectionRefused)
        })?;
        TcpStream::connect(self.places[&place])
    }

    fn place(&self, host: &str, port: u16) -> Option<Place> {
        let console = host
            .parse()
            .is_ok_and(|address| lock(&self.consoles).contains(&address));
        match port {
            443 if lock(&self.names).iter().any(|name| name == host) => Some(Place::Cloud),
            443 if console => Some(Place::Console443),
            9443 if console => Some(Place::Console9443),
            _ => None,
        }
    }

    /// Where each name and address really is, for a program of its own.
    pub fn directory(&self) -> Vec<(String, SocketAddr)> {
        let names = lock(&self.names).clone();
        let mut all: Vec<_> = names
            .iter()
            .map(|name| (format!("{name}:443"), self.places[&Place::Cloud]))
            .collect();
        for address in lock(&self.consoles).iter() {
            all.push((format!("{address}:443"), self.places[&Place::Console443]));
            all.push((format!("{address}:9443"), self.places[&Place::Console9443]));
        }
        all
    }

    /// Where the console can be reached, instead of its usual address.
    pub fn set_consoles(&self, addresses: Vec<Ipv4Addr>) {
        *lock(&self.consoles) = addresses;
    }

    /// Hosts someone tried to reach that do not exist here.
    pub fn strangers(&self) -> Vec<String> {
        lock(&self.shared.strangers).clone()
    }

    /// Looks at or changes what the servers know.
    pub fn world<T>(&self, look: impl FnOnce(&mut World) -> T) -> T {
        look(&mut lock(&self.shared.world))
    }

    /// Lets the next `times` requests whose path contains `path` fail.
    pub fn fail(&self, path: &str, times: u32, fault: Fault) {
        lock(&self.shared.faults).push((path.into(), fault, times));
    }

    /// Takes back what [`Mock::fail`] set up.
    pub fn heal(&self) {
        lock(&self.shared.faults).clear();
    }

    /// The requests so far whose path contains `path`.
    pub fn seen(&self, path: &str) -> Vec<Request> {
        let seen = lock(&self.shared.seen);
        let wanted = seen.iter().filter(|request| request.path.contains(path));
        wanted.cloned().collect()
    }

    /// A viewer who asks for a screen under these ids.
    pub fn viewer(&self, peer: &str, request: &str) -> Viewer {
        Viewer::new(self.shared.clone(), peer, request)
    }

    /// The message broker's connections and what went through them.
    pub fn broker(&self) -> &Broker {
        &self.shared.broker
    }

    /// Gives the console a new key and certificate, as after a replacement.
    pub fn replace_console_certificate(&self) {
        *lock(&self.shared.console_key.0) = self_signed();
    }

    /// Lets the console present its old certificate without having the key for it.
    pub fn steal_console_certificate(&self) {
        let known = lock(&self.shared.console_key.0).clone();
        let thief = CertifiedKey::new(known.cert.clone(), self_signed().key.clone());
        *lock(&self.shared.console_key.0) = Arc::new(thief);
    }

    /// Sends a message to everyone who listens for notices.
    pub fn notify(&self, message: &str) {
        lock(&self.shared.listeners).retain(|to| to.send(message.into()).is_ok());
    }

    pub fn listening(&self) -> usize {
        lock(&self.shared.listeners).len()
    }

    /// Cuts everyone who listens for notices off.
    pub fn hang_up(&self) {
        lock(&self.shared.listeners).clear();
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.hang_up();
        self.broker().cut();
        for address in self.places.values() {
            // Wakes the listener so that it sees the flag.
            let _ = TcpStream::connect(address);
        }
    }
}

#[derive(Debug)]
struct Fixed(Arc<CertifiedKey>);

impl ResolvesServerCert for Fixed {
    fn resolve(&self, _: ClientHello) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
}

fn certified(certificate: &CertificateDer<'static>, key: &KeyPair) -> Arc<CertifiedKey> {
    let der = PrivateKeyDer::Pkcs8(key.serialize_der().into());
    let key = aws_lc_rs::sign::any_supported_type(&der).expect("a signing key");
    Arc::new(CertifiedKey::new(vec![certificate.clone()], key))
}

fn self_signed() -> Arc<CertifiedKey> {
    let made =
        rcgen::generate_simple_self_signed(["unifi.local".to_owned()]).expect("a certificate");
    certified(made.cert.der(), &made.signing_key)
}

fn cloud_certificate(names: &[String]) -> (CertificateDer<'static>, Arc<CertifiedKey>) {
    let mut authority = CertificateParams::new(Vec::new()).expect("parameters");
    authority.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let key = KeyPair::generate().expect("a key");
    let authority = CertifiedIssuer::self_signed(authority, key).expect("an authority");
    let key = KeyPair::generate().expect("a key");
    let certificate = CertificateParams::new(names.to_vec())
        .and_then(|params| params.signed_by(&key, &authority))
        .expect("a certificate");
    (authority.der().clone(), certified(certificate.der(), &key))
}

fn accept(listener: &TcpListener, place: Place, config: &Arc<ServerConfig>, shared: &Arc<Shared>) {
    for socket in listener.incoming() {
        if shared.stop.load(Ordering::Relaxed) {
            return;
        }
        let (Ok(socket), config, shared) = (socket, config.clone(), shared.clone()) else {
            continue;
        };
        // A client that goes away is part of many tests.
        thread::spawn(move || serve(socket, place, config, &shared).ok());
    }
}

fn serve(
    socket: TcpStream,
    place: Place,
    config: Arc<ServerConfig>,
    shared: &Shared,
) -> io::Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(120)))?;
    let tls = ServerConnection::new(config).map_err(io::Error::other)?;
    let mut stream = StreamOwned::new(tls, socket);
    let request = read_request(&mut stream, place)?;
    lock(&shared.seen).push(request.clone());
    let fault = take_fault(shared, &request.path);
    let reply = match fault {
        Some(Fault::Cut) => return Ok(()),
        Some(Fault::Hang) => {
            // Ends when the client closes.
            let _ = stream.read(&mut [0]);
            return Ok(());
        }
        Some(Fault::Raw(bytes)) => {
            stream.write_all(&bytes)?;
            return finish(stream);
        }
        Some(Fault::Reply(reply)) => reply,
        Some(Fault::Code(status, code)) => Reply::refuse(status, &code),
        None if request.host == names::BROKER => return broker::serve(stream, &request, shared),
        None if request.header("upgrade") == "websocket" => {
            return notices(stream, &request, shared);
        }
        None => routes::answer(&mut lock(&shared.world), &request),
    };
    let chunked = lock(&shared.world).chunked;
    write_reply(&mut stream, &reply, chunked)?;
    finish(stream)
}

fn take_fault(shared: &Shared, path: &str) -> Option<Fault> {
    let mut faults = lock(&shared.faults);
    let (_, fault, left) = faults
        .iter_mut()
        .find(|(part, _, left)| *left > 0 && path.contains(part.as_str()))?;
    *left -= 1;
    Some(fault.clone())
}

fn finish(mut stream: Stream) -> io::Result<()> {
    stream.conn.send_close_notify();
    stream.flush()
}

fn read_request(stream: &mut Stream, place: Place) -> io::Result<Request> {
    let bad = || io::Error::from(io::ErrorKind::InvalidData);
    let mut bytes = Vec::new();
    loop {
        let mut piece = [0; 4096];
        let length = stream.read(&mut piece)?;
        if length == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        bytes.extend_from_slice(&piece[..length]);
        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut head = httparse::Request::new(&mut headers);
        let httparse::Status::Complete(used) = head.parse(&bytes).map_err(|_| bad())? else {
            continue;
        };
        let headers: Vec<_> = head
            .headers
            .iter()
            .map(|header| {
                let value = String::from_utf8_lossy(header.value).into_owned();
                (header.name.to_ascii_lowercase(), value)
            })
            .collect();
        let target = head.path.unwrap_or_default();
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let pairs = query.split('&').filter_map(|pair| pair.split_once('='));
        let mut request = Request {
            place,
            host: String::new(),
            method: head.method.unwrap_or_default().into(),
            path: path.into(),
            query: pairs.map(|(n, v)| (n.into(), v.into())).collect(),
            headers,
            body: bytes[used..].to_vec(),
        };
        request.host = request.header("host").into();
        let length: usize = request.header("content-length").parse().unwrap_or(0);
        while request.body.len() < length {
            let got = stream.read(&mut piece)?;
            if got == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            request.body.extend_from_slice(&piece[..got]);
        }
        return Ok(request);
    }
}

fn write_reply(stream: &mut Stream, reply: &Reply, chunked: bool) -> io::Result<()> {
    let Reply { status, body } = reply;
    write!(
        stream,
        "HTTP/1.1 {status} Test\r\ncontent-type: application/json\r\n"
    )?;
    if chunked {
        stream.write_all(b"transfer-encoding: chunked\r\n\r\n")?;
        for piece in body.as_bytes().chunks(700) {
            write!(stream, "{:x}\r\n", piece.len())?;
            stream.write_all(piece)?;
            stream.write_all(b"\r\n")?;
        }
        stream.write_all(b"0\r\n\r\n")
    } else {
        write!(stream, "content-length: {}\r\n\r\n{body}", body.len())
    }
}

/// Turns away someone who wanted a WebSocket.
pub(crate) fn refuse(mut stream: Stream, status: u16) -> io::Result<()> {
    let reply = Reply::refuse(status, "CODE_TEST_NO_SESSION");
    write_reply(&mut stream, &reply, false)?;
    finish(stream)
}

/// Answers a request for a WebSocket with one.
pub(crate) fn upgrade(
    mut stream: Stream,
    request: &Request,
    protocol: Option<&str>,
) -> io::Result<WebSocket<Stream>> {
    let mut hash = Sha1::new();
    hash.update(request.header("sec-websocket-key"));
    hash.update("258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let accept = seal::base64(&hash.finalize());
    let protocol = protocol.map_or(String::new(), |name| {
        format!("sec-websocket-protocol: {name}\r\n")
    });
    write!(
        stream,
        "HTTP/1.1 101 Switching\r\nupgrade: websocket\r\nconnection: Upgrade\r\n{protocol}sec-websocket-accept: {accept}\r\n\r\n"
    )?;
    stream.flush()?;
    Ok(WebSocket::from_raw_socket(stream, Role::Server, None))
}

/// The console's notice socket: passes on what [`Mock::notify`] is given.
fn notices(stream: Stream, request: &Request, shared: &Shared) -> io::Result<()> {
    const PATH: &str = "/proxy/users/api/v2/ws/notification";
    let good = request.place == Place::Console443
        && request.path == PATH
        && request.query("client") == "unifi-remote-linux"
        && routes::has_session(&lock(&shared.world), request);
    if !good {
        return refuse(stream, 401);
    }
    let mut socket = upgrade(stream, request, None)?;
    let (to, from) = mpsc::channel::<String>();
    lock(&shared.listeners).push(to);
    while let Ok(message) = from.recv() {
        socket
            .send(Message::text(message))
            .map_err(io::Error::other)?;
    }
    Ok(())
}
