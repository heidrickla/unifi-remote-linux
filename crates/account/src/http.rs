//! One HTTP/1.1 request on one TLS connection, blocking, with an end in time and a way to stop it.
//! Written here because the usual clients log addresses and headers, and ours hold secrets.

use crate::{
    error::{Error, Result},
    host::CloudHost,
    platform::Platform,
    secret::Secret,
    tls::{self, Pin},
};
use rustls::{ClientConfig, ClientConnection, StreamOwned, pki_types::ServerName};
use std::{
    collections::HashMap,
    fmt,
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Shutdown, TcpStream},
    os::fd::{AsFd, BorrowedFd},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const MAX_HEAD: usize = 64 * 1024;
const MAX_HEADERS: usize = 100;
pub(crate) const MAX_BODY: usize = 16 * 1024 * 1024;

/// Where a request goes and how the other end proves who it is.
#[derive(Clone, Debug, PartialEq)]
pub enum Peer {
    Cloud(CloudHost),
    /// A console on the network. Without a pin this is a first contact.
    Console {
        address: Ipv4Addr,
        port: u16,
        pin: Option<Pin>,
    },
}

impl fmt::Display for Peer {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Cloud(host) => host.fmt(f),
            Self::Console { address, .. } => address.fmt(f),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Delete,
}

impl Method {
    fn name(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Delete => "DELETE",
        }
    }
}

pub(crate) struct Request<'a> {
    pub method: Method,
    pub peer: &'a Peer,
    /// Path and query, already encoded.
    pub path: Secret,
    pub headers: Vec<(&'static str, Secret)>,
    pub body: Option<Zeroizing<Vec<u8>>>,
    pub limit: Duration,
}

pub(crate) struct Response {
    pub status: u16,
    pub body: Zeroizing<Vec<u8>>,
}

pub(crate) type Stream = StreamOwned<ClientConnection, Socket>;

/// Stops requests: those running end at once, later ones do not start.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<Mutex<Running>>);

#[derive(Debug, Default)]
struct Running {
    cancelled: bool,
    next: u64,
    sockets: HashMap<u64, TcpStream>,
}

impl Cancel {
    pub fn cancel(&self) {
        let mut running = self.lock();
        running.cancelled = true;
        for socket in running.sockets.values() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.lock().cancelled
    }

    fn lock(&self) -> MutexGuard<'_, Running> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn watch(&self, socket: &TcpStream) -> Result<Watched> {
        let copy = socket
            .try_clone()
            .map_err(|_| Error::Internal("no socket"))?;
        let mut running = self.lock();
        if running.cancelled {
            return Err(Error::Cancelled);
        }
        let id = running.next;
        running.next += 1;
        running.sockets.insert(id, copy);
        Ok(Watched {
            cancel: self.clone(),
            id,
        })
    }
}

#[derive(Debug)]
struct Watched {
    cancel: Cancel,
    id: u64,
}

impl Drop for Watched {
    fn drop(&mut self) {
        self.cancel.lock().sockets.remove(&self.id);
    }
}

/// How long a read or write may take.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Limit {
    /// Everything together, until then.
    Until(Instant),
    /// Each by itself; one that takes longer can be tried again.
    Each(Duration),
}

#[derive(Debug)]
pub(crate) struct Socket {
    tcp: TcpStream,
    pub limit: Limit,
    _watched: Watched,
}

impl Socket {
    fn wait(&self) -> io::Result<Option<Duration>> {
        match self.limit {
            Limit::Each(wait) => Ok(Some(wait)),
            Limit::Until(end) => match end.saturating_duration_since(Instant::now()) {
                Duration::ZERO => Err(io::ErrorKind::TimedOut.into()),
                left => Ok(Some(left)),
            },
        }
    }

    /// The system says "would block" for a time limit as well; only `Each` may go on after one.
    fn told(&self, error: io::Error) -> io::Error {
        match (error.kind(), self.limit) {
            (io::ErrorKind::WouldBlock, Limit::Until(_)) => io::ErrorKind::TimedOut.into(),
            _ => error,
        }
    }
}

impl AsFd for Socket {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.tcp.as_fd()
    }
}

impl Read for Socket {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        self.tcp.set_read_timeout(self.wait()?)?;
        self.tcp.read(into).map_err(|error| self.told(error))
    }
}

impl Write for Socket {
    fn write(&mut self, from: &[u8]) -> io::Result<usize> {
        self.tcp.set_write_timeout(self.wait()?)?;
        self.tcp.write(from).map_err(|error| self.told(error))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

/// Opens connections and sends requests under this app's own name.
#[derive(Clone)]
pub(crate) struct Http {
    platform: Arc<dyn Platform>,
    names: Arc<ClientConfig>,
}

impl Http {
    pub fn new(platform: Arc<dyn Platform>) -> Result<Self> {
        let names = tls::for_names(&platform.extra_roots())?;
        Ok(Self { platform, names })
    }

    /// A connection after its handshake, with the pin a console showed.
    pub fn connect(
        &self,
        peer: &Peer,
        end: Instant,
        cancel: &Cancel,
    ) -> Result<(Stream, Option<Pin>)> {
        let unreachable = || Error::Unreachable(peer.to_string());
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(unreachable());
        }
        let (host, port, name, config, seen) = match peer {
            Peer::Cloud(host) => {
                let name = ServerName::try_from(host.as_str().to_owned())
                    .map_err(|_| Error::HostNotAllowed)?;
                (host.to_string(), 443, name, self.names.clone(), None)
            }
            Peer::Console { address, port, pin } => {
                let name = ServerName::IpAddress(IpAddr::V4(*address).into());
                let (config, seen) = tls::for_console(pin.clone())?;
                (address.to_string(), *port, name, config, Some(seen))
            }
        };
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let tcp = self
            .platform
            .connect(&host, port, left)
            .map_err(|_| unreachable())?;
        let _ = tcp.set_nodelay(true);
        let mut socket = Socket {
            _watched: cancel.watch(&tcp)?,
            tcp,
            limit: Limit::Until(end),
        };
        let mut tls =
            ClientConnection::new(config, name).map_err(|_| Error::Internal("cannot start TLS"))?;
        while tls.is_handshaking() {
            if let Err(error) = tls.complete_io(&mut socket) {
                return Err(handshake_error(
                    peer,
                    &error,
                    seen.and_then(|seen| seen.get().cloned()),
                    cancel,
                ));
            }
        }
        let pin = seen.and_then(|seen| seen.get().cloned());
        Ok((StreamOwned::new(tls, socket), pin))
    }

    pub fn send(&self, request: Request, cancel: &Cancel) -> Result<(Response, Option<Pin>)> {
        let end = Instant::now() + request.limit;
        let host = request.peer.to_string();
        let (mut stream, pin) = self.connect(request.peer, end, cancel)?;
        let answer = write_request(&mut stream, &request, &self.identity())
            .and_then(|()| read_response(&mut stream));
        let method = request.method.name();
        match answer {
            Ok(response) => {
                // The path can hold an id that works like a password, so it is not named.
                log::debug!("{method} to {host}: HTTP {}", response.status);
                Ok((response, pin))
            }
            Err(Fault::Io) => {
                log::debug!("{method} to {host}: no answer");
                Err(if cancel.is_cancelled() {
                    Error::Cancelled
                } else {
                    Error::Unreachable(host)
                })
            }
            Err(Fault::Form(what)) => Err(Error::Answer(host, what)),
        }
    }

    /// The headers every request carries. They say truthfully what this app is.
    pub fn identity(&self) -> [(&'static str, Secret); 2] {
        [
            ("user-agent", Secret::new(self.platform.user_agent())),
            ("client-type", Secret::new(CLIENT_TYPE)),
        ]
    }
}

/// Never the vendor's `desktop-win`.
pub const CLIENT_TYPE: &str = "unifi-remote-linux";

fn handshake_error(peer: &Peer, error: &io::Error, seen: Option<Pin>, cancel: &Cancel) -> Error {
    if cancel.is_cancelled() {
        return Error::Cancelled;
    }
    let refused = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
        .is_some_and(|error| matches!(error, rustls::Error::InvalidCertificate(_)));
    match peer {
        Peer::Console {
            address,
            pin: Some(known),
            ..
        } if refused => match seen {
            Some(offered) if offered != *known => Error::CertificateChanged {
                address: *address,
                known: known.clone(),
                offered,
            },
            _ => Error::Unreachable(peer.to_string()),
        },
        Peer::Cloud(host) if refused => Error::Untrusted(host.to_string()),
        _ => Error::Unreachable(peer.to_string()),
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Fault {
    Io,
    Form(&'static str),
}

impl From<io::Error> for Fault {
    fn from(_: io::Error) -> Self {
        Self::Io
    }
}

pub(crate) fn head(
    method: Method,
    peer: &Peer,
    path: &Secret,
    headers: &[&(&'static str, Secret)],
) -> Result<Zeroizing<Vec<u8>>, Fault> {
    // One line break in a value would let it add headers of its own.
    let clean = |text: &str| text.bytes().all(|b| (b' '..=b'~').contains(&b));
    let path = path.expose();
    if !path.starts_with('/') || path.contains(' ') || !clean(path) {
        return Err(Fault::Form("a path cannot be sent"));
    }
    let mut out = Zeroizing::new(Vec::with_capacity(4096 + path.len()));
    write!(out, "{} {path} HTTP/1.1\r\nhost: {peer}", method.name())?;
    match peer {
        Peer::Console { port, .. } if *port != 443 => write!(out, ":{port}\r\n")?,
        _ => out.extend_from_slice(b"\r\n"),
    }
    for (name, value) in headers {
        if !clean(value.expose()) {
            return Err(Fault::Form("a header cannot be sent"));
        }
        write!(out, "{name}: {}\r\n", value.expose())?;
    }
    Ok(out)
}

fn write_request(
    to: &mut impl Write,
    request: &Request,
    identity: &[(&'static str, Secret)],
) -> Result<(), Fault> {
    let headers: Vec<_> = identity.iter().chain(&request.headers).collect();
    let mut out = head(request.method, request.peer, &request.path, &headers)?;
    out.extend_from_slice(b"accept: application/json\r\nconnection: close\r\n");
    if let Some(body) = &request.body {
        let length = body.len();
        write!(
            out,
            "content-type: application/json; charset=utf-8\r\ncontent-length: {length}\r\n"
        )?;
    }
    out.extend_from_slice(b"\r\n");
    to.write_all(&out)?;
    if let Some(body) = &request.body {
        to.write_all(body)?;
    }
    Ok(to.flush()?)
}

/// Reads one answer. Lengths are taken strictly: an answer that states two is refused.
pub(crate) fn read_response(from: &mut impl Read) -> Result<Response, Fault> {
    let mut buffer = Zeroizing::new(Vec::new());
    loop {
        let mut looked_at = 0;
        let (status, body, used) = loop {
            // A head ends with a line, so without a new one there is nothing to look at again.
            if buffer[looked_at..].contains(&b'\n')
                && let Some(head) = parse_head(&buffer)?
            {
                break head;
            }
            looked_at = buffer.len();
            if buffer.len() > MAX_HEAD {
                return Err(Fault::Form("its headers are too long"));
            }
            if fill(from, &mut buffer)? == 0 {
                return Err(Fault::Io);
            }
        };
        buffer.drain(..used);
        // 101 is asked for only by the notice socket, which reads its head by itself.
        if (100..200).contains(&status) && status != 101 {
            continue;
        }
        let body = match body {
            _ if matches!(status, 101 | 204 | 304) => Zeroizing::default(),
            Body::Length(length) => {
                while buffer.len() < length {
                    if fill(from, &mut buffer)? == 0 {
                        return Err(Fault::Io);
                    }
                }
                buffer.truncate(length);
                buffer
            }
            Body::Chunked => read_chunks(from, buffer)?,
            Body::UntilClosed => {
                // TLS reports a connection that was cut as an error, so this is the whole body.
                while fill(from, &mut buffer)? > 0 {
                    if buffer.len() > MAX_BODY {
                        return Err(Fault::Form("it is too long"));
                    }
                }
                buffer
            }
        };
        return Ok(Response { status, body });
    }
}

#[derive(Debug, PartialEq)]
enum Body {
    Length(usize),
    Chunked,
    UntilClosed,
}

fn fill(from: &mut impl Read, buffer: &mut Vec<u8>) -> Result<usize, Fault> {
    let mut piece = Zeroizing::new([0; 16 * 1024]);
    loop {
        match from.read(piece.as_mut_slice()) {
            Ok(length) => {
                buffer.extend_from_slice(&piece[..length]);
                return Ok(length);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Err(Fault::Io),
        }
    }
}

/// Status, form of the body and length of the head, once the head is complete.
fn parse_head(bytes: &[u8]) -> Result<Option<(u16, Body, usize)>, Fault> {
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut head = httparse::Response::new(&mut headers);
    let used = match head.parse(bytes) {
        Ok(httparse::Status::Complete(used)) => used,
        Ok(httparse::Status::Partial) => return Ok(None),
        Err(_) => return Err(Fault::Form("it is not HTTP")),
    };
    let status = head.code.ok_or(Fault::Form("it is not HTTP"))?;
    let mut length = None;
    let mut chunked = false;
    for header in head.headers.iter() {
        let value = std::str::from_utf8(header.value).map(str::trim);
        if header.name.eq_ignore_ascii_case("content-length") {
            let digits = value.ok().filter(|v| v.bytes().all(|b| b.is_ascii_digit()));
            let stated: usize = digits
                .and_then(|digits| digits.parse().ok())
                .ok_or(Fault::Form("its length is wrong"))?;
            if stated > MAX_BODY {
                return Err(Fault::Form("it is too long"));
            }
            if length
                .replace(stated)
                .is_some_and(|before| before != stated)
            {
                return Err(Fault::Form("it states two lengths"));
            }
        } else if header.name.eq_ignore_ascii_case("transfer-encoding") {
            if chunked || !value.is_ok_and(|v| v.eq_ignore_ascii_case("chunked")) {
                return Err(Fault::Form("its encoding is unknown"));
            }
            chunked = true;
        } else if header.name.eq_ignore_ascii_case("content-encoding")
            && !value.is_ok_and(|v| v.eq_ignore_ascii_case("identity"))
        {
            return Err(Fault::Form("it is compressed without being asked"));
        }
    }
    let body = match (chunked, length) {
        (true, Some(_)) => return Err(Fault::Form("it states two lengths")),
        (true, None) => Body::Chunked,
        (false, Some(length)) => Body::Length(length),
        (false, None) => Body::UntilClosed,
    };
    Ok(Some((status, body, used)))
}

fn read_chunks(
    from: &mut impl Read,
    mut buffer: Zeroizing<Vec<u8>>,
) -> Result<Zeroizing<Vec<u8>>, Fault> {
    const WRONG: Fault = Fault::Form("its pieces are wrong");
    let mut body = Zeroizing::new(Vec::new());
    loop {
        let (used, size) = loop {
            match httparse::parse_chunk_size(&buffer) {
                Ok(httparse::Status::Complete(found)) => break found,
                Ok(httparse::Status::Partial) if buffer.len() < 1024 => {}
                _ => return Err(WRONG),
            }
            if fill(from, &mut buffer)? == 0 {
                return Err(Fault::Io);
            }
        };
        let size = usize::try_from(size)
            .ok()
            .filter(|size| *size <= MAX_BODY - body.len())
            .ok_or(Fault::Form("it is too long"))?;
        buffer.drain(..used);
        if size == 0 {
            // Trailers, if any, say nothing this app needs, and the connection ends here.
            return Ok(body);
        }
        while buffer.len() < size + 2 {
            if fill(from, &mut buffer)? == 0 {
                return Err(Fault::Io);
            }
        }
        if &buffer[size..size + 2] != b"\r\n" {
            return Err(WRONG);
        }
        body.extend_from_slice(&buffer[..size]);
        buffer.drain(..size + 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(bytes: &str) -> Result<(u16, String), Fault> {
        // One byte at a time, as a slow network may deliver it.
        struct Slow<'a>(&'a [u8]);
        impl Read for Slow<'_> {
            fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
                let length = into.len().min(1);
                self.0.read(&mut into[..length])
            }
        }
        let response = read_response(&mut Slow(bytes.as_bytes()))?;
        let body = String::from_utf8(response.body.to_vec()).unwrap();
        Ok((response.status, body))
    }

    #[test]
    fn bodies_end_where_the_answer_says() {
        for (answer, status, body) in [
            (
                "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nabcd",
                200,
                "ab",
            ),
            (
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\ncontent-length: 2\r\n\r\nab",
                200,
                "ab",
            ),
            ("HTTP/1.1 200 OK\r\n\r\nto the end", 200, "to the end"),
            ("HTTP/1.1 204 No\r\ncontent-length: 9\r\n\r\n", 204, ""),
            (
                "HTTP/1.1 100 Go\r\n\r\nHTTP/1.1 200 OK\r\ncontent-length: 1\r\n\r\nx",
                200,
                "x",
            ),
            (
                "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n3\r\nabc\r\nA;x=y\r\n0123456789\r\n0\r\n\r\n",
                200,
                "abc0123456789",
            ),
        ] {
            assert_eq!(read(answer), Ok((status, body.into())), "{answer}");
        }
    }

    #[test]
    fn unclear_answers_are_refused() {
        let ok =
            |headers: &str, body: &str| read(&format!("HTTP/1.1 200 OK\r\n{headers}\r\n{body}"));
        let form = |answer| assert!(matches!(answer, Err(Fault::Form(_))), "{answer:?}");
        form(ok("content-length: 2\r\ncontent-length: 3\r\n", "abc"));
        form(ok(
            "content-length: 3\r\ntransfer-encoding: chunked\r\n",
            "0\r\n\r\n",
        ));
        form(ok("content-length: +2\r\n", "ab"));
        form(ok("content-length: 99999999999\r\n", ""));
        form(ok("transfer-encoding: gzip, chunked\r\n", "0\r\n\r\n"));
        form(ok("content-encoding: gzip\r\ncontent-length: 1\r\n", "x"));
        form(ok(
            "transfer-encoding: chunked\r\n",
            "2\r\nabc\r\n0\r\n\r\n",
        ));
        form(ok("transfer-encoding: chunked\r\n", "FFFFFFFFF\r\n"));
        form(read("nonsense\r\n\r\n"));
        form(ok(&format!("x: {}\r\n", "y".repeat(MAX_HEAD)), ""));
        assert_eq!(ok("content-length: 3\r\n", "ab"), Err(Fault::Io));
        assert_eq!(
            ok("transfer-encoding: chunked\r\n", "2\r\nab\r\n"),
            Err(Fault::Io)
        );
    }

    #[test]
    fn a_value_cannot_add_a_header() {
        let peer = Peer::Console {
            address: Ipv4Addr::new(10, 0, 0, 1),
            port: 9443,
            pin: None,
        };
        let head = |path: &str, value: &str| {
            let header = ("cookie", Secret::new(value));
            let head = head(Method::Get, &peer, &Secret::new(path), &[&header]);
            head.map(|bytes| String::from_utf8(bytes.to_vec()).unwrap())
        };
        assert_eq!(
            head("/a?b", "c=d").unwrap(),
            "GET /a?b HTTP/1.1\r\nhost: 10.0.0.1:9443\r\ncookie: c=d\r\n"
        );
        assert!(head("/a", "c\r\nx: y").is_err());
        for path in ["a", "/a b", "/a\r\nx: y"] {
            assert!(head(path, "c").is_err(), "{path:?}");
        }
    }
}
