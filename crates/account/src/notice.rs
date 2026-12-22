//! The console on the network says when a credential changed, so that nobody waits five minutes.

use crate::{
    account::Account,
    error::{Error, Result},
    http::Limit,
    link::encode,
    record::SiteId,
    secret::Secret,
};
use std::time::{Duration, Instant};
use tungstenite::{Error as SocketError, Message};

const PATH: &str = "/proxy/users/api/v2/ws/notification?client=";
const CONNECT: Duration = Duration::from_secs(15);
const CHECK: Duration = Duration::from_secs(30);
const MAX_NOTICE: usize = 64 * 1024;

impl Account {
    /// Listens to the site's console and refreshes when it says so. Returns when the connection is
    /// lost or the site is signed out. The service starts it again: three tries in a row, then
    /// after a network change and when the session is unlocked.
    pub fn listen_to_console(&self, id: &SiteId) -> Result<()> {
        let console = self.console(id)?;
        let lost = || Error::Unreachable(console.peer.to_string());
        let end = Instant::now() + CONNECT;
        // Our own name, as in the User-Agent: this is not the vendor's app.
        let path = Secret::new(format!("{PATH}{}", encode("unifi-remote-linux")));
        let mut socket = self.http().websocket(
            &console.peer,
            &path,
            console.headers,
            MAX_NOTICE,
            end,
            &console.cancel,
        )?;
        socket.get_mut().sock.limit = Limit::Each(CHECK);
        let mut asked = false;
        loop {
            match socket.read() {
                Ok(Message::Text(text)) => {
                    asked = false;
                    if is_update(&text) {
                        // How it went is in the status and the events.
                        let _ = self.refresh(id);
                    }
                }
                Ok(Message::Close(_)) => return Err(lost()),
                Ok(_) => asked = false,
                Err(SocketError::Io(error))
                    if error.kind() == std::io::ErrorKind::WouldBlock && !asked =>
                {
                    asked = true;
                    socket
                        .send(Message::Ping(Default::default()))
                        .map_err(|_| lost())?;
                }
                Err(_) if console.cancel.is_cancelled() => return Ok(()),
                Err(_) => return Err(lost()),
            }
        }
    }
}

fn is_update(text: &str) -> bool {
    let Ok(notice) = serde_json::from_str::<serde_json::Value>(text) else {
        return false;
    };
    let event = notice.get("event").and_then(serde_json::Value::as_str);
    matches!(
        event,
        Some("ids_user_creds_update" | "ids_global_creds_update")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_credential_notices_count() {
        assert!(is_update(r#"{"event":"ids_user_creds_update","x":1}"#));
        assert!(is_update(r#"{"event":"ids_global_creds_update"}"#));
        for text in ["", "[]", r#"{"event":1}"#, r#"{"event":"other"}"#] {
            assert!(!is_update(text), "{text}");
        }
    }
}
