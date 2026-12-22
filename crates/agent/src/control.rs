//! The local control socket: one JSON request and one JSON answer a line. docs/control.md
//! describes it for other programs.

use crate::{
    codec::CodecChoice,
    service::{Order, Service, Status},
    store::SourceChoice,
};
use connect::caller::{Caller, MANAGE, Refusal};
use proto::{Secret, access::AccessKey, strict};
use serde::{Deserialize, Serialize};
use source::View;
use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{
        UnixListener, UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::Semaphore,
};

/// Keeping everyone out. It needs no password from an administrator who sits at the computer.
const STOP: &str = "org.unifi-remote-linux.stop";
const CONNECTIONS: usize = 32;
/// The longest a session may go on without the relay, in seconds.
const MOST_GRACE: u32 = 300;
/// The lowest limit that still gives a picture, in bits per second.
const LEAST_BITRATE: u32 = 100_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "camelCase")]
pub enum Request {
    Status,
    /// Answers with the status now and again after every change, until the caller hangs up.
    Watch,
    Pair {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<Secret>,
    },
    Unpair,
    PasswordSet {
        password: Secret,
    },
    PasswordGenerate,
    PasswordRemove,
    Source {
        source: SourceChoice,
    },
    /// The monitor a session with the desktop starts with, or all of them.
    Monitor {
        monitor: View,
    },
    /// Whether a viewer may only watch. Counts at once.
    ViewOnly {
        on: bool,
    },
    /// The most video to send, in bits per second. Without one there is no limit. Counts at once.
    #[serde(rename_all = "camelCase")]
    MaxBitrate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bits: Option<u32>,
    },
    /// Changes what is given and leaves the rest.
    #[serde(rename_all = "camelCase")]
    Tune {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        codec: Option<CodecChoice>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        format_line: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pacing: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        playout_delay: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        arrival_estimate: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relay_grace: Option<u32>,
    },
    Stop,
    Close,
    Open,
}

impl Request {
    /// Looking changes nothing, so an administrator need not confirm it.
    fn only_looks(&self) -> bool {
        matches!(self, Self::Status | Self::Watch)
    }

    fn action(&self) -> &'static str {
        match self {
            Self::Stop | Self::Close => STOP,
            _ => MANAGE,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Answer {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
    /// The written form of a new connection password, for the person to keep.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_key: Option<Secret>,
}

impl Answer {
    fn done() -> Self {
        Self {
            ok: true,
            ..Self::default()
        }
    }

    fn key(key: Option<&AccessKey>) -> Self {
        Self {
            access_key: key.map(|key| Secret(key.text())),
            ..Self::done()
        }
    }

    fn status(status: Status) -> Self {
        Self {
            status: Some(status),
            ..Self::done()
        }
    }
}

impl From<Refusal> for Answer {
    fn from(refusal: Refusal) -> Self {
        Self {
            error: Some(refusal.code.into()),
            message: Some(refusal.words),
            ..Self::default()
        }
    }
}

/// Makes the socket. Anyone may connect; each request is checked against who asks.
pub fn listen(path: &Path) -> io::Result<UnixListener> {
    if let Some(dir) = path.parent() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(dir)?;
    }
    if std::os::unix::net::UnixStream::connect(path).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            "the service is running already",
        ));
    }
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o666))?;
    Ok(listener)
}

pub async fn run(service: Arc<Service>, listener: UnixListener) {
    let room = Arc::new(Semaphore::new(CONNECTIONS));
    loop {
        let Ok(place) = Arc::clone(&room).acquire_owned().await else {
            return;
        };
        match listener.accept().await {
            Ok((stream, _)) => {
                let service = Arc::clone(&service);
                tokio::spawn(async move {
                    if let Err(error) = converse(&service, stream).await {
                        log::debug!("control socket: {error}");
                    }
                    drop(place);
                });
            }
            Err(error) => {
                log::warn!("control socket: {error}");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

async fn converse(service: &Arc<Service>, stream: UnixStream) -> io::Result<()> {
    let peer = stream.peer_cred()?;
    let caller = Caller::new(peer.uid(), peer.gid(), peer.pid());
    let (from, mut to) = stream.into_split();
    let mut from = BufReader::new(from);
    while let Some(line) = read_line(&mut from).await? {
        let request = match strict::parse::<Request>(&line) {
            Ok(request) => request,
            Err(_) => {
                let refusal = Refusal::new("badRequest", "The service did not understand this.");
                say(&mut to, &refusal.into()).await?;
                continue;
            }
        };
        if let Err(refusal) = may(&caller, &request).await {
            say(&mut to, &refusal.into()).await?;
            continue;
        }
        if matches!(request, Request::Watch) {
            return watch(service, from, to).await;
        }
        let answer = carry_out(service, request).await;
        say(&mut to, &answer.unwrap_or_else(Answer::from)).await?;
    }
    Ok(())
}

async fn read_line(from: &mut BufReader<OwnedReadHalf>) -> io::Result<Option<String>> {
    let mut line = String::new();
    let most = strict::MAX_MESSAGE as u64 + 1;
    let read = from.take(most).read_line(&mut line).await?;
    if read > 0 && !line.ends_with('\n') {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "a cut line"));
    }
    Ok((read > 0).then_some(line))
}

async fn say(to: &mut OwnedWriteHalf, answer: &Answer) -> io::Result<()> {
    let mut line = serde_json::to_string(answer)?;
    line.push('\n');
    to.write_all(line.as_bytes()).await
}

async fn watch(
    service: &Arc<Service>,
    mut from: BufReader<OwnedReadHalf>,
    mut to: OwnedWriteHalf,
) -> io::Result<()> {
    let mut changes = service.watch();
    loop {
        let status = changes.borrow_and_update().clone();
        say(&mut to, &Answer::status(status)).await?;
        tokio::select! {
            changed = changes.changed() => if changed.is_err() {
                return Ok(());
            },
            // The caller has nothing more to ask here: any word from it, or none, is the end.
            _ = from.read_u8() => return Ok(()),
        }
    }
}

async fn carry_out(service: &Arc<Service>, request: Request) -> Result<Answer, Refusal> {
    match request {
        Request::Status | Request::Watch => return Ok(Answer::status(service.status())),
        Request::Pair { code } => service.pair(code.as_ref().map(|c| c.0.as_str())).await?,
        Request::Unpair => service.unpair().await?,
        Request::PasswordSet { password } => {
            let key = service.type_password(&password.0).await?;
            return Ok(Answer::key(key.as_ref()));
        }
        Request::PasswordGenerate => {
            let key = AccessKey::generate().map_err(|error| Refusal::new("internal", error.0))?;
            service.set_password(Some(&key), false).await?;
            return Ok(Answer::key(Some(&key)));
        }
        Request::PasswordRemove => service.set_password(None, false).await?,
        Request::Source { source } => service.change(|settings| settings.source = source)?,
        Request::Monitor { monitor } => service.change(|settings| settings.monitor = monitor)?,
        Request::ViewOnly { on } => {
            service.change(|settings| settings.view_only = on)?;
            log::info!("viewers may {}", if on { "only watch" } else { "control" });
        }
        Request::MaxBitrate { bits } => {
            let bits = bits.map(|bits| bits.max(LEAST_BITRATE));
            service.change(|settings| settings.max_bitrate = bits)?;
        }
        Request::Tune {
            codec,
            format_line,
            pacing,
            playout_delay,
            arrival_estimate,
            relay_grace,
        } => service.change(|settings| {
            let set = &mut settings.performance;
            set.codec = codec.unwrap_or(set.codec);
            set.format_line = format_line.unwrap_or(set.format_line);
            set.pacing = pacing.unwrap_or(set.pacing);
            set.playout_delay = playout_delay.unwrap_or(set.playout_delay);
            set.arrival_estimate = arrival_estimate.unwrap_or(set.arrival_estimate);
            set.relay_grace = relay_grace.unwrap_or(set.relay_grace).min(MOST_GRACE);
        })?,
        Request::Stop => service.order(Order::Stop).await,
        Request::Close => service.close(true).await?,
        Request::Open => service.close(false).await?,
    }
    Ok(Answer::done())
}

/// Asks polkit on a thread of its own, since a person may be typing a password meanwhile.
async fn may(caller: &Caller, request: &Request) -> Result<(), Refusal> {
    let action = (!request.only_looks()).then(|| request.action());
    let caller = caller.clone();
    let asked = tokio::task::spawn_blocking(move || caller.administers(action));
    asked
        .await
        .unwrap_or_else(|_| Err(Refusal::new("internal", "The question failed.")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn requests_read_as_documented() {
        let read = |value: serde_json::Value| strict::parse::<Request>(&value.to_string());
        assert!(matches!(
            read(json!({"command": "pair", "code": "x"})),
            Ok(Request::Pair { code: Some(_) })
        ));
        assert!(matches!(
            read(json!({"command": "pair"})),
            Ok(Request::Pair { code: None })
        ));
        assert!(matches!(
            read(json!({"command": "source", "source": "console"})),
            Ok(Request::Source {
                source: SourceChoice::Console
            })
        ));
        assert!(matches!(
            read(json!({"command": "monitor", "monitor": "DP-1"})),
            Ok(Request::Monitor { monitor: View::Monitor(name) }) if name == "DP-1"
        ));
        assert!(read(json!({"command": "monitor", "monitor": "the left one"})).is_err());
        for name in [
            "status",
            "watch",
            "unpair",
            "passwordGenerate",
            "passwordRemove",
            "stop",
            "close",
            "open",
        ] {
            assert!(read(json!({"command": name})).is_ok(), "{name}");
        }
        assert!(matches!(
            read(json!({"command": "viewOnly", "on": true})),
            Ok(Request::ViewOnly { on: true })
        ));
        assert!(matches!(
            read(json!({"command": "maxBitrate", "bits": 2_000_000})),
            Ok(Request::MaxBitrate {
                bits: Some(2_000_000)
            })
        ));
        assert!(read(json!({"command": "viewOnly"})).is_err());
        assert!(read(json!({"command": "format"})).is_err());
        assert!(read(json!({"command": "source", "source": "tv"})).is_err());
    }
}
