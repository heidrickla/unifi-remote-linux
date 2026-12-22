//! A WebRTC connection with one data channel, for a request to a console that is not on this
//! network. The cloud library decides what goes over it.

use crate::{peer, tls};
use cloud::{Candidate, IceServer, Peer, PeerEvent, Waker};
use rtc::peer_connection::{
    configuration::{RTCConfigurationBuilder, setting_engine::SettingEngineBuilder},
    sdp::RTCSessionDescription,
    transport::RTCIceCandidateInit,
};
use std::{
    io,
    sync::{
        Arc,
        mpsc::{Receiver, Sender, channel},
    },
    time::Duration,
};
use tokio::{runtime::Runtime, task::JoinSet, time::timeout};
use webrtc::{
    data_channel::{DataChannel, DataChannelEvent},
    error::{Error, Result},
    peer_connection::{
        PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler,
        RTCPeerConnectionIceEvent, RTCPeerConnectionState, crypto::providers::AwsLcRsProvider,
    },
    runtime::TokioRuntime,
};

/// A call of the library that hangs must not hold the request for longer than this.
const LIMIT: Duration = Duration::from_secs(10);

pub fn make() -> io::Result<Box<dyn Peer>> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("channel")
        .enable_all()
        .build()?;
    Ok(Box::new(OneChannel {
        runtime,
        open: None,
    }))
}

struct OneChannel {
    /// Everything of the connection ends with it.
    runtime: Runtime,
    open: Option<Open>,
}

struct Open {
    connection: Arc<dyn PeerConnection>,
    channel: Arc<dyn DataChannel>,
    events: Receiver<PeerEvent>,
    _tasks: JoinSet<()>,
}

/// Where the connection's own tasks put what happened.
#[derive(Clone)]
struct Told {
    events: Sender<PeerEvent>,
    wake: Waker,
}

impl Told {
    fn say(&self, event: PeerEvent) {
        // Nobody listens any more once the request is over.
        if self.events.send(event).is_ok() {
            self.wake.wake();
        }
    }
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Told {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        match event.candidate.to_json() {
            Ok(own) if !own.candidate.is_empty() => {
                self.say(PeerEvent::Candidate(Candidate {
                    candidate: own.candidate,
                    mid: own.sdp_mid,
                    line: own.sdp_mline_index,
                }));
            }
            Ok(_) => {}
            Err(error) => log::warn!("a local ICE candidate: {error}"),
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        if matches!(
            state,
            RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed
        ) {
            self.say(PeerEvent::Closed);
        }
    }

    async fn on_data_channel(&self, channel: Arc<dyn DataChannel>) {
        if let Err(error) = channel.close().await {
            log::debug!("closing a channel the console opened: {error}");
        }
    }
}

async fn read(channel: Arc<dyn DataChannel>, told: Told) {
    while let Some(event) = channel.poll().await {
        match event {
            DataChannelEvent::OnOpen => told.say(PeerEvent::Open),
            DataChannelEvent::OnMessage(message) => {
                told.say(PeerEvent::Message(message.data.to_vec()));
            }
            DataChannelEvent::OnClose => break,
            _ => {}
        }
    }
    told.say(PeerEvent::Closed);
}

async fn connect(name: &str, servers: &[IceServer], told: Told) -> Result<(String, OpenParts)> {
    let mut tasks = JoinSet::new();
    let tls = tls::client(None).map_err(|error| Error::Other(error.to_string()))?;
    let servers: Vec<_> = servers
        .iter()
        .map(|server| proto::IceServer {
            urls: server.urls.clone(),
            username: Some(server.username.clone()),
            credential: Some(proto::Secret(server.credential.expose().into())),
        })
        .collect();
    let configuration = RTCConfigurationBuilder::new()
        .with_ice_servers(peer::ice_servers(&mut tasks, &servers, &tls).await)
        .build();
    let settings = SettingEngineBuilder::new()
        .with_crypto_provider(Arc::new(AwsLcRsProvider::new()))
        .build();
    let connection: Arc<dyn PeerConnection> = Arc::new(
        PeerConnectionBuilder::new()
            .with_configuration(configuration)
            .with_setting_engine(settings)
            .with_runtime(Arc::new(TokioRuntime))
            .with_handler(Arc::new(told.clone()))
            .with_udp_addrs(peer::any_addresses())
            .build()
            .await?,
    );
    let channel = connection.create_data_channel(name, None).await?;
    tasks.spawn(read(Arc::clone(&channel), told));
    let offer = connection.create_offer(None).await?;
    let sdp = offer.sdp.clone();
    connection.set_local_description(offer).await?;
    Ok((sdp, (connection, channel, tasks)))
}

type OpenParts = (Arc<dyn PeerConnection>, Arc<dyn DataChannel>, JoinSet<()>);

impl OneChannel {
    fn open(&self) -> io::Result<&Open> {
        self.open
            .as_ref()
            .ok_or_else(|| io::ErrorKind::NotConnected.into())
    }

    fn wait<T>(&self, work: impl Future<Output = Result<T>>) -> io::Result<T> {
        let done = self.runtime.block_on(async { timeout(LIMIT, work).await });
        done.map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
            .map_err(io::Error::other)
    }
}

impl Peer for OneChannel {
    fn offer(&mut self, channel: &str, ice: &[IceServer], wake: Waker) -> io::Result<String> {
        let (sender, events) = self::channel();
        let told = Told {
            events: sender,
            wake,
        };
        let (sdp, (connection, channel, tasks)) = self.wait(connect(channel, ice, told))?;
        self.open = Some(Open {
            connection,
            channel,
            events,
            _tasks: tasks,
        });
        Ok(sdp)
    }

    fn answer(&mut self, sdp: &str) -> io::Result<()> {
        let answer = RTCSessionDescription::answer(sdp.into()).map_err(io::Error::other)?;
        let connection = &self.open()?.connection;
        self.wait(connection.set_remote_description(answer))
    }

    fn add_candidate(&mut self, candidate: &Candidate) -> io::Result<()> {
        let connection = &self.open()?.connection;
        self.wait(connection.add_ice_candidate(RTCIceCandidateInit {
            candidate: candidate.candidate.clone(),
            sdp_mid: candidate.mid.clone(),
            sdp_mline_index: candidate.line,
            ..Default::default()
        }))
    }

    fn send(&mut self, message: &[u8]) -> io::Result<()> {
        let channel = &self.open()?.channel;
        self.wait(channel.send(message.into()))
    }

    fn next(&mut self) -> Option<PeerEvent> {
        self.open.as_ref()?.events.try_recv().ok()
    }

    fn close(&mut self) {
        if let Some(open) = self.open.take()
            && let Err(error) = self.wait(open.connection.close())
        {
            log::debug!("closing the connection to a console: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use account::{Accounts, Caller, MasterKey, Owner, Platform, SiteId, Start, Step};
    use cloud::{Who, ask_console};
    use mock_console::{Clock, Mock};
    use rustls::pki_types::CertificateDer;
    use serde_json::{Value, json};
    use std::{
        net::TcpStream,
        time::{Duration, Instant},
    };
    use tokio::sync::mpsc;

    struct Invented(Arc<Mock>);

    impl Platform for Invented {
        fn connect(&self, host: &str, port: u16, _: Duration) -> io::Result<TcpStream> {
            self.0.connect(host, port)
        }

        fn extra_roots(&self) -> Vec<CertificateDer<'static>> {
            vec![self.0.root()]
        }
    }

    /// The far end: says on the broker what it finds, and answers one request on the channel.
    struct Console(mpsc::UnboundedSender<Value>);

    #[async_trait::async_trait]
    impl PeerConnectionEventHandler for Console {
        async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
            let own = event.candidate.to_json().unwrap();
            let _ = self.0.send(
                json!({"event": "icecandidate", "candidate": own.candidate, "mid": "0", "mline_index": 0}),
            );
        }

        async fn on_data_channel(&self, channel: Arc<dyn DataChannel>) {
            tokio::spawn(async move {
                let mut arrived = Vec::new();
                while let Some(event) = channel.poll().await {
                    let DataChannelEvent::OnMessage(message) = event else {
                        continue;
                    };
                    arrived.extend_from_slice(&message.data);
                    if let Some(answer) = answered(&arrived) {
                        channel.send(answer.as_slice().into()).await.unwrap();
                    }
                }
            });
        }
    }

    /// The answer once both blocks are here: how long the body was.
    fn answered(arrived: &[u8]) -> Option<Vec<u8>> {
        let block = |at: usize| {
            let length = arrived.get(at + 4..at + 8)?;
            let length = u32::from_be_bytes(length.try_into().ok()?) as usize;
            arrived.get(at + 8..at + 8 + length)
        };
        let header = block(0)?;
        let body = block(8 + header.len())?;
        let header: Value = serde_json::from_slice(header).unwrap();
        assert_eq!(header["path"], "/where");
        let head = json!({"id": header["id"], "statusCode": 201}).to_string();
        let said = body.len().to_string();
        let mut out = Vec::new();
        for (part, bytes) in [(1, head.as_bytes()), (2, said.as_bytes())] {
            out.extend([part, 1, 0, 0]);
            out.extend((bytes.len() as u32).to_be_bytes());
            out.extend(bytes);
        }
        Some(out)
    }

    /// Plays the console on the broker until `done` is dropped.
    fn play(mock: &Mock, done: &std::sync::mpsc::Receiver<()>) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let limit = Duration::from_secs(10);
        let read = |topic: &str, payload: &[u8]| {
            let message: Value = serde_json::from_slice(payload).ok()?;
            message["event"]
                .is_string()
                .then(|| (topic.replace("/device/", "/"), message))
        };
        let (mut at, (topic, offer)) = mock.broker().wait(0, limit, read).expect("an offer");
        let say = |value: Value| mock.broker().publish(&topic, value.to_string().as_bytes());
        let (sender, mut found) = mpsc::unbounded_channel();
        let connection = runtime.block_on(async {
            let settings = SettingEngineBuilder::new()
                .with_crypto_provider(Arc::new(AwsLcRsProvider::new()))
                .build();
            let connection = PeerConnectionBuilder::<_>::new()
                .with_setting_engine(settings)
                .with_runtime(Arc::new(TokioRuntime))
                .with_handler(Arc::new(Console(sender)))
                .with_udp_addrs(peer::any_addresses())
                .build()
                .await
                .unwrap();
            let offer = offer["offer"].as_str().unwrap().to_owned();
            let offer = RTCSessionDescription::offer(offer).unwrap();
            connection.set_remote_description(offer).await.unwrap();
            let answer = connection.create_answer(None).await.unwrap();
            say(json!({"event": "answer", "answer": answer.sdp}));
            connection.set_local_description(answer).await.unwrap();
            connection
        });
        while done.try_recv() != Err(std::sync::mpsc::TryRecvError::Disconnected) {
            while let Ok(own) = found.try_recv() {
                say(own);
            }
            let next = mock.broker().wait(at, Duration::from_millis(50), read);
            let Some((now, (_, message))) = next else {
                continue;
            };
            at = now;
            if message["event"] == "icecandidate" {
                let candidate = RTCIceCandidateInit {
                    candidate: message["candidate"].as_str().unwrap().into(),
                    sdp_mid: Some("0".into()),
                    ..Default::default()
                };
                runtime
                    .block_on(connection.add_ice_candidate(candidate))
                    .unwrap();
            }
        }
    }

    #[test]
    fn a_request_reaches_a_console_through_a_real_connection() {
        let mock = Arc::new(Mock::with_clock(Clock::real()));
        mock.world(mock_console::cloud::with_console);
        let platform: Arc<dyn Platform> = Arc::new(Invented(mock.clone()));
        let folder = std::env::temp_dir().join(format!("uur-channel-{}", std::process::id()));
        let accounts = Accounts::new(folder.clone(), platform.clone());
        let caller = Caller {
            uid: 4242,
            administrator: false,
        };
        let key = MasterKey::generate().unwrap();
        let account = accounts.unlock(caller, Owner::User(4242), &key).unwrap();
        let link = mock.world(|world| world.organization_link(true));
        let step = account.sign_in(Start::Link(&link)).unwrap();
        let site = SiteId("std-org-0001".into());
        assert_eq!(step, Step::Done { site: site.clone() });

        let (busy, done) = std::sync::mpsc::channel::<()>();
        let console = std::thread::spawn({
            let mock = mock.clone();
            move || play(&mock, &done)
        });
        let began = Instant::now();
        let credential = account.credential(&site).unwrap();
        // More than one message can hold.
        let body = vec![b'x'; 100_000];
        let mut peer = make().unwrap();
        let answer = ask_console(
            &account.line(&site).unwrap(),
            &*platform,
            Who::Person(&credential),
            &mut *peer,
            "/where",
            &body,
        );
        drop(busy);
        console.join().unwrap();
        std::fs::remove_dir_all(folder).unwrap();
        let answer = answer.unwrap();
        assert_eq!((answer.status, answer.body), (201, b"100000".to_vec()));
        assert!(began.elapsed() < Duration::from_secs(15));
    }
}
