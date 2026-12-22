//! Opening a WebSocket on a connection of ours, so that it goes to the same hosts, with the same
//! checks and under the same name as every request.

use crate::{
    crypto,
    error::{Error, Result},
    http::{self, Cancel, Http, Method, Peer, Stream},
    secret::Secret,
};
use aws_lc_rs::digest::{SHA1_FOR_LEGACY_USE_ONLY, digest};
use std::{
    io::{Read, Write},
    time::Instant,
};
use tungstenite::protocol::{Role, WebSocket, WebSocketConfig};

/// From the WebSocket standard, RFC 6455.
const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_HEAD: usize = 16 * 1024;

impl Http {
    pub fn websocket(
        &self,
        peer: &Peer,
        path: &Secret,
        headers: Vec<(&'static str, Secret)>,
        max_message: usize,
        end: Instant,
        cancel: &Cancel,
    ) -> Result<WebSocket<Stream>> {
        let host = peer.to_string();
        let lost = || match cancel.is_cancelled() {
            true => Error::Cancelled,
            false => Error::Unreachable(host.clone()),
        };
        let (mut stream, _) = self.connect(peer, end, cancel)?;
        let key = crypto::to_base64(&crypto::random::<16>()?);
        let own = [
            ("upgrade", Secret::new("websocket")),
            ("connection", Secret::new("Upgrade")),
            ("sec-websocket-version", Secret::new("13")),
            ("sec-websocket-key", Secret::new(key.as_str())),
        ];
        let identity = self.identity();
        let headers: Vec<_> = identity.iter().chain(&headers).chain(&own).collect();
        let mut head = http::head(Method::Get, peer, path, &headers)
            .map_err(|_| Error::Internal("a request cannot be sent"))?;
        head.extend_from_slice(b"\r\n");
        stream.write_all(&head).map_err(|_| lost())?;
        let answer = read_head(&mut stream).ok_or_else(lost)?;
        match upgraded(&answer, &key) {
            Some(101) => {}
            Some(status) => {
                let code = None;
                return Err(Error::Server { host, status, code });
            }
            None => return Err(Error::Answer(host, "it does not open a message connection")),
        }
        let config = WebSocketConfig::default()
            .max_message_size(Some(max_message))
            .max_frame_size(Some(max_message));
        Ok(WebSocket::from_raw_socket(
            stream,
            Role::Client,
            Some(config),
        ))
    }
}

/// Reads the answer byte by byte, so that nothing after it is swallowed.
fn read_head(stream: &mut Stream) -> Option<Vec<u8>> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte).ok()?;
        head.push(byte[0]);
        if head.len() > MAX_HEAD {
            return None;
        }
    }
    Some(head)
}

/// The status of the answer; 101 only when it also proves that it understood.
fn upgraded(head: &[u8], key: &str) -> Option<u16> {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut answer = httparse::Response::new(&mut headers);
    answer.parse(head).ok()?;
    let hash = digest(&SHA1_FOR_LEGACY_USE_ONLY, format!("{key}{GUID}").as_bytes());
    let expected = crypto::to_base64(hash.as_ref());
    let accepted = answer.headers.iter().any(|header| {
        header.name.eq_ignore_ascii_case("sec-websocket-accept")
            && header.value == expected.as_bytes()
    });
    answer.code.filter(|code| *code != 101 || accepted)
}
