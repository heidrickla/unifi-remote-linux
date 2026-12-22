//! For the `cloud` crate: requests to UniFi's cloud and message connections to its broker, through
//! the same client, limits and host checks as everything else here.

use crate::{
    client,
    error::{Error, Result},
    host::CloudHost,
    http::{Cancel, Http, Limit, Method, Peer, Request, Stream},
    platform::Platform,
    secret::Secret,
};
use serde_json::Value;
use std::{
    os::fd::{AsFd, BorrowedFd},
    sync::Arc,
    time::{Duration, Instant},
};
use tungstenite::{Error as SocketError, Message, protocol::WebSocket};
use zeroize::Zeroizing;

const USUAL: Duration = Duration::from_secs(15);
/// Long enough for the system to hand over what has arrived already.
const NOW: Duration = Duration::from_millis(1);

/// A way to the cloud that can be closed from outside.
#[derive(Clone)]
pub struct Line {
    http: Http,
    cancel: Cancel,
}

impl Line {
    /// For an import, which has no site yet.
    pub fn new(platform: Arc<dyn Platform>, cancel: Cancel) -> Result<Self> {
        Ok(Self::with(Http::new(platform)?, cancel))
    }

    pub(crate) fn with(http: Http, cancel: Cancel) -> Self {
        Self { http, cancel }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// The public file with the cloud's addresses.
    pub fn settings(&self, path: &str) -> Result<Value> {
        let peer = Peer::Cloud(CloudHost::settings());
        self.send(Method::Get, &peer, path.into(), Vec::new(), None)
            .and_then(|(status, body)| plain_json(&peer, status, &body))
    }

    /// A request whose answer has a form of its own: its status and its JSON.
    pub fn post(
        &self,
        host: &CloudHost,
        path: String,
        headers: Vec<(&'static str, Secret)>,
        body: Option<&Value>,
    ) -> Result<(u16, Value)> {
        let peer = Peer::Cloud(host.clone());
        let (status, body) = self.send(Method::Post, &peer, path, headers, body)?;
        let answer = serde_json::from_slice(&body).unwrap_or_default();
        Ok((status, answer))
    }

    fn send(
        &self,
        method: Method,
        peer: &Peer,
        path: String,
        headers: Vec<(&'static str, Secret)>,
        body: Option<&Value>,
    ) -> Result<(u16, Zeroizing<Vec<u8>>)> {
        let request = Request {
            method,
            peer,
            path: Secret::new(path),
            headers,
            body: body.map(|body| Zeroizing::new(body.to_string().into_bytes())),
            limit: USUAL,
        };
        let (response, _) = self.http.send(request, &self.cancel)?;
        Ok((response.status, response.body))
    }

    /// Opens a WebSocket that carries binary messages.
    pub fn messages(
        &self,
        host: &CloudHost,
        path: &Secret,
        protocol: &'static str,
        max_message: usize,
    ) -> Result<Messages> {
        let peer = Peer::Cloud(host.clone());
        let headers = vec![("sec-websocket-protocol", Secret::new(protocol))];
        let end = Instant::now() + USUAL;
        let http = &self.http;
        let socket = http.websocket(&peer, path, headers, max_message, end, &self.cancel)?;
        Ok(Messages { socket })
    }
}

fn plain_json(peer: &Peer, status: u16, body: &[u8]) -> Result<Value> {
    let host = peer.to_string();
    if status != 200 {
        let code = None;
        return Err(Error::Server { host, status, code });
    }
    serde_json::from_slice(body).map_err(|_| Error::Answer(host, "it is not JSON"))
}

/// Reads an answer in the usual envelope that came another way than over HTTP.
pub fn read_answer(from: &str, status: u16, body: &[u8]) -> Result<Value> {
    client::judge_any(from, status, body)
}

/// The connection is gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lost;

/// Binary messages over a WebSocket. Reading never waits: wait on the descriptor.
pub struct Messages {
    socket: WebSocket<Stream>,
}

impl Messages {
    pub fn send(&mut self, bytes: Vec<u8>) -> Result<(), Lost> {
        self.socket.get_mut().sock.limit = Limit::Until(Instant::now() + USUAL);
        self.socket.send(Message::binary(bytes)).map_err(|_| Lost)
    }

    /// The next message that has arrived. Only after `None` does the descriptor say when to look
    /// again.
    pub fn receive(&mut self) -> Result<Option<Vec<u8>>, Lost> {
        self.socket.get_mut().sock.limit = Limit::Each(NOW);
        loop {
            match self.socket.read() {
                Ok(Message::Binary(bytes)) => return Ok(Some(bytes.into())),
                Ok(Message::Ping(_) | Message::Pong(_)) => {}
                Err(SocketError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    return Ok(None);
                }
                Ok(_) | Err(_) => return Err(Lost),
            }
        }
    }
}

impl AsFd for Messages {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.socket.get_ref().sock.as_fd()
    }
}
