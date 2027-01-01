//! One viewer's session, from the relay's request to its end.

use crate::{
    logind::Desktop,
    machine,
    peer::{Channel, Extras, Peer, PeerEvent, Purpose},
    rate::{Rate, Target},
    screen::{Kind, Screen, Sources},
    service::Status,
    shortcut::Shortcut,
    store::Settings,
    video::{self, Stream},
};
use proto::{
    IceServer, Operation,
    access::{AccessKey, Offered, Terms},
    relay::{ByeReason, EndedReason, MAX_CANDIDATES, Request, ToRelay},
    session::{
        Assembled, Assembly, Clipboard, ClipboardOutcome, Control, CtrlAltDel, CtrlAltDelOutcome,
        EndReason, Input, Switch, ToViewer,
    },
};
use rustls::ClientConfig;
use source::{Codec, Command, Event, View};
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
    time::{Instant, sleep_until, timeout},
};

const TO_OFFER: Duration = Duration::from_secs(30);
/// The helper's self-test, which it does when it starts.
const TO_SAY_CODECS: Duration = Duration::from_secs(8);
const TO_CONNECT: Duration = Duration::from_secs(30);
/// From connected to the first source being ready.
const TO_SHOW: Duration = Duration::from_secs(30);
/// What the desktop helper says when the screen locks.
pub const SCREEN_LOCKED: &str = "screenLocked";
/// How long the last words to the viewer may take to leave.
const FAREWELL: Duration = Duration::from_millis(500);

/// From the relay connection to the session it runs.
#[derive(Debug)]
pub enum ToSession {
    Answer(String),
    Candidate { candidate: String, mid: String },
    End(Cause),
}

/// Why a session is over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cause {
    Bye(ByeReason),
    ViewerEnded,
    ConnectionLost,
    NotConnected,
    PasswordRefused,
    Stopped { blocked_seconds: u64 },
    Closed,
    Removed,
    Unpaired,
    RelayLost,
    ServiceStopping,
    SourceEnded(String),
    Failed(String),
}

impl Cause {
    /// What the viewer is told, if it is still there to hear it.
    fn to_viewer(&self) -> Option<ToViewer> {
        let (reason, blocked_seconds) = match self {
            Self::ViewerEnded
            | Self::ConnectionLost
            | Self::NotConnected
            | Self::PasswordRefused
            | Self::Bye(ByeReason::ViewerLeft) => return None,
            Self::Bye(ByeReason::Revoked) | Self::Removed | Self::Unpaired => {
                (EndReason::Revoked, None)
            }
            Self::Bye(ByeReason::Expired) | Self::Failed(_) => (EndReason::Error, None),
            Self::Stopped { blocked_seconds } => (EndReason::LocalStop, Some(*blocked_seconds)),
            Self::SourceEnded(_) => (EndReason::LocalStop, None),
            Self::Closed => (EndReason::LocalClose, None),
            Self::RelayLost => (EndReason::RelayLost, None),
            Self::ServiceStopping => (EndReason::ServiceStopping, None),
        };
        Some(ToViewer::SessionEnded {
            reason,
            blocked_seconds,
        })
    }

    /// What the relay is told. It needs nothing when the viewer or the relay itself ended it.
    fn to_relay(&self) -> Option<EndedReason> {
        match self {
            Self::Bye(_) | Self::ViewerEnded | Self::RelayLost | Self::Removed => None,
            Self::PasswordRefused => Some(EndedReason::AccessKeyRefused),
            Self::Unpaired => Some(EndedReason::AccountChanged),
            Self::Stopped { .. } | Self::Closed | Self::SourceEnded(_) | Self::ServiceStopping => {
                Some(EndedReason::LocalStop)
            }
            Self::ConnectionLost | Self::NotConnected | Self::Failed(_) => {
                Some(EndedReason::AgentError)
            }
        }
    }

    fn words(&self) -> String {
        match self {
            Self::Bye(ByeReason::ViewerLeft) | Self::ViewerEnded => "the viewer left".into(),
            Self::Bye(ByeReason::Revoked) => "UniFi withdrew the viewer's access".into(),
            Self::Bye(ByeReason::Expired) => "the session expired".into(),
            Self::ConnectionLost => "the connection to the viewer was lost".into(),
            Self::NotConnected => "no picture for the viewer within the time allowed".into(),
            Self::PasswordRefused => "the connection password was not right".into(),
            Self::Stopped { .. } => "stopped on this computer".into(),
            Self::Closed => "this computer was closed to viewers".into(),
            Self::Removed => "this computer was removed in Site Manager".into(),
            Self::Unpaired => "this computer was unpaired".into(),
            Self::RelayLost => "the connection to UniFi was lost".into(),
            Self::ServiceStopping => "the service is stopping".into(),
            Self::SourceEnded(why) => why.clone(),
            Self::Failed(why) => format!("failed: {why}"),
        }
    }
}

/// What a session needs from the service.
pub struct Setting {
    pub device: String,
    pub password: Option<AccessKey>,
    pub servers: Vec<IceServer>,
    pub sources: Sources,
    pub settings: Settings,
    /// Whether the viewer may only watch, and how much video may be sent, count from the moment
    /// they change.
    pub live: watch::Receiver<Status>,
    pub tls: Arc<ClientConfig>,
    pub to_relay: mpsc::Sender<ToRelay>,
    /// Told once, when the viewer is connected.
    pub connected: mpsc::Sender<Connected>,
}

#[derive(Debug)]
pub struct Connected {
    pub source: &'static str,
    /// Whether keys and pointer work.
    pub input: bool,
}

/// Runs a session to its end and gives the reason.
pub async fn run(
    request: Request,
    setting: Setting,
    mut inbox: mpsc::Receiver<ToSession>,
) -> Cause {
    let session = request.session.clone();
    let to_relay = setting.to_relay.clone();
    let cause = match prepare(&request, &setting, &mut inbox).await {
        Ok(mut running) => {
            let cause = running.serve(&mut inbox).await;
            running.finish(&cause).await;
            cause
        }
        Err(cause) => cause,
    };
    if let Some(reason) = cause.to_relay() {
        let _ = to_relay
            .send(ToRelay::Ended {
                session: session.clone(),
                reason,
            })
            .await;
    }
    log::info!("session {session} ended: {}", cause.words());
    cause
}

/// Text from the viewer's side as a log line can hold it.
pub fn plain(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(100).collect()
}

async fn prepare<'a>(
    request: &'a Request,
    setting: &'a Setting,
    inbox: &mut mpsc::Receiver<ToSession>,
) -> Result<Running<'a>, Cause> {
    let viewer = &request.viewer;
    let part = |text: &Option<String>| text.as_deref().map_or("unknown".into(), plain);
    log::info!(
        "session {}: {} ({}) from {} asks for {}",
        request.session,
        part(&viewer.name),
        plain(&viewer.id),
        part(&viewer.address),
        names(&request.ops)
    );
    let kind = setting
        .sources
        .choose(setting.settings.source)
        .map_err(|why| Cause::Failed(why.into()))?;
    let relay = |message| async move {
        let sent = setting.to_relay.send(message).await;
        sent.map_err(|_| Cause::RelayLost)
    };
    relay(ToRelay::Ready {
        session: request.session.clone(),
    })
    .await?;

    let deadline = Instant::now() + TO_OFFER;
    let (frames, video) = video::channel(setting.settings.performance.priority);
    // A desktop's codecs are its helper's to say, so for the offer it has to run already. It shows
    // nothing before it is told to start, which is after the viewer has proved who it is.
    let mut screen = None;
    let mut codecs = vec![Codec::H264];
    if matches!(kind, Kind::Desktop(_)) && setting.settings.performance.codec.wanted().is_some() {
        let (helper, mut events) =
            launch(setting, &kind, &setting.settings.monitor, 1, frames.clone())?;
        // One that does not say so in time has plain H.264.
        codecs = said_codecs(&mut events).await.unwrap_or_default();
        screen = Some((helper, events));
    }
    let (events, peer_events) = mpsc::channel(256);
    let make = async {
        let codecs = setting.settings.performance.codec.offered(&codecs);
        let extras = Extras {
            format_line: setting.settings.performance.format_line,
            playout_delay: setting.settings.performance.immediate(),
            arrival_estimate: setting.settings.performance.arrival_estimate,
        };
        let purpose = Purpose::RemoteDesktop(extras);
        let peer = Peer::new(&setting.servers, &codecs, purpose, &setting.tls, events).await?;
        let offer = peer.offer().await?;
        Ok::<_, webrtc::error::Error>((peer, offer))
    };
    let (peer, mut offer) = tokio::select! {
        made = make => made.map_err(failed)?,
        () = sleep_until(deadline) => return Err(Cause::Failed("the offer took too long".into())),
        cause = ended(inbox) => return Err(cause),
    };
    let mut offered = None;
    if let Some(key) = &setting.password {
        let (signed, kept) = terms(request, setting, key)
            .sign_offer(&offer)
            .map_err(failed)?;
        offer = signed;
        offered = Some(kept);
    }
    relay(ToRelay::Offer {
        session: request.session.clone(),
        sdp: offer,
    })
    .await?;
    let mut live = setting.live.clone();
    let now = live.borrow_and_update().settings.clone();
    let mut rate = Rate::new(setting.settings.performance.priority);
    rate.limit(now.max_bitrate);
    Ok(Running {
        view_only: now.view_only,
        live,
        request,
        setting,
        kind,
        peer,
        peer_events,
        offered,
        deadline: Some(Instant::now() + TO_CONNECT),
        early: Some(Vec::new()),
        candidates: 0,
        payloads: Vec::new(),
        connected: false,
        control_open: false,
        shown: u32::from(screen.is_some()),
        frames,
        to_send: Some(video),
        switching: false,
        relock: None,
        view: setting.settings.monitor.clone(),
        shortcut: Shortcut::default(),
        screen,
        screen_ready: false,
        input_works: true,
        greeted: false,
        video: None,
        rate,
        pace: watch::channel(None).0,
        viewport: None,
        native_wide: false,
        assembly: Assembly::default(),
        copied: 0,
        asked_ctrl_alt_del: false,
    })
}

type Source = (Screen, mpsc::Receiver<Option<Event>>);

fn launch(
    setting: &Setting,
    kind: &Kind,
    view: &View,
    number: u32,
    frames: video::Feed,
) -> Result<Source, Cause> {
    let (events, inbox) = mpsc::channel(64);
    let screen = Screen::start(&setting.sources, kind, view, number, events, frames)
        .map_err(|error| Cause::Failed(format!("the screen source: {error}")))?;
    Ok((screen, inbox))
}

/// What a desktop helper can encode, or why it does not say.
pub async fn said_codecs(events: &mut mpsc::Receiver<Option<Event>>) -> Result<Vec<Codec>, String> {
    let said = async {
        loop {
            match events.recv().await.flatten() {
                Some(Event::Codecs { codecs }) => return Ok(codecs),
                Some(Event::Failed { message, .. }) => return Err(plain(&message)),
                Some(_) => {}
                None => return Err("its helper stopped".into()),
            }
        }
    };
    let late = |_| Err("its helper does not answer".into());
    timeout(TO_SAY_CODECS, said).await.unwrap_or_else(late)
}

/// Waits for the relay to end a session that has not got to its offer. Nothing else is due yet.
async fn ended(inbox: &mut mpsc::Receiver<ToSession>) -> Cause {
    loop {
        match inbox.recv().await {
            Some(ToSession::End(cause)) => return cause,
            None => return Cause::RelayLost,
            Some(_) => {}
        }
    }
}

fn terms<'a>(request: &'a Request, setting: &'a Setting, key: &'a AccessKey) -> Terms<'a> {
    Terms {
        key,
        session: &request.session,
        device: &setting.device,
        operations: &request.ops,
    }
}

fn names(operations: &[Operation]) -> String {
    let names: Vec<&str> = operations.iter().map(|o| o.name()).collect();
    names.join(", ")
}

fn failed(error: impl std::fmt::Display) -> Cause {
    Cause::Failed(error.to_string())
}

struct Running<'a> {
    /// The viewer may watch and nothing else, except type on the page that opens a locked screen.
    view_only: bool,
    live: watch::Receiver<Status>,
    request: &'a Request,
    setting: &'a Setting,
    kind: Kind,
    peer: Peer,
    peer_events: mpsc::Receiver<PeerEvent>,
    /// Our half of the password's proof, until the answer has been checked against it.
    offered: Option<Offered>,
    /// When the viewer must be connected.
    deadline: Option<Instant>,
    /// Viewer candidates that came before the answer. `None` once it is here.
    early: Option<Vec<(String, String)>>,
    candidates: usize,
    /// The codecs the answer kept, best first.
    payloads: Vec<(Codec, u8)>,
    connected: bool,
    control_open: bool,
    /// Where the sources put their frames, one source after the other.
    frames: video::Feed,
    /// The other end, until the viewer is connected.
    to_send: Option<video::Frames>,
    /// How many sources this session has had.
    shown: u32,
    /// The viewer was told that another picture is coming.
    switching: bool,
    /// The desktop to lock again, because it was locked when the viewer came.
    relock: Option<Desktop>,
    /// The monitor the viewer chose, or all of them. The next desktop source starts with it.
    view: View,
    shortcut: Shortcut,
    screen: Option<Source>,
    screen_ready: bool,
    input_works: bool,
    greeted: bool,
    video: Option<JoinHandle<webrtc::error::Result<()>>>,
    rate: Rate,
    pace: watch::Sender<Option<u32>>,
    viewport: Option<(u32, u32)>,
    native_wide: bool,
    assembly: Assembly,
    /// The number of the last text sent to the viewer's clipboard.
    copied: u64,
    asked_ctrl_alt_del: bool,
}

type Step = Result<(), Cause>;

impl Running<'_> {
    async fn serve(&mut self, inbox: &mut mpsc::Receiver<ToSession>) -> Cause {
        loop {
            let deadline = self.deadline;
            let step = tokio::select! {
                message = inbox.recv() => match message {
                    Some(message) => self.hear_relay(message).await,
                    None => Err(Cause::RelayLost),
                },
                event = self.peer_events.recv() => match event {
                    Some(event) => self.hear_peer(event).await,
                    None => Err(Cause::ConnectionLost),
                },
                event = next_event(&mut self.screen) => self.hear_screen(event).await,
                Ok(()) = self.live.changed() => self.follow().await,
                () = until(self.shortcut.due()) => {
                    let kept = self.shortcut.give_up();
                    self.pass_on(kept);
                    Ok(())
                }
                () = until(deadline) => Err(Cause::NotConnected),
            };
            if let Err(cause) = step {
                return cause;
            }
        }
    }

    /// Takes over what a person at this computer changed.
    async fn follow(&mut self) -> Step {
        let now = self.live.borrow_and_update().settings.clone();
        self.rate.limit(now.max_bitrate);
        self.retarget().await?;
        if now.view_only == self.view_only {
            return Ok(());
        }
        self.view_only = now.view_only;
        log::info!(
            "session {}: the viewer may {}",
            self.request.session,
            if self.view_only {
                "only watch"
            } else {
                "control"
            }
        );
        match &self.kind {
            // A new helper: one that watches has no way to type, and the old one lets go of every
            // key that is still down.
            Kind::Desktop(_) if self.connected => self.switch(self.kind.clone()).await,
            // The console must keep its login. What a viewer sends no longer gets there.
            _ => Ok(()),
        }
    }

    async fn finish(mut self, cause: &Cause) {
        if self.control_open
            && let Some(message) = cause.to_viewer()
        {
            let told = async {
                let _ = self.tell(&message).await;
                // The library has no flush: closing at once would overtake the message.
                tokio::time::sleep(FAREWELL / 5).await;
            };
            let _ = timeout(FAREWELL, told).await;
        }
        if let Some(video) = self.video.take() {
            video.abort();
        }
        if let Err(error) = self.peer.close().await {
            log::debug!("closing the connection: {error}");
        }
        if let Some((screen, _)) = self.screen.take() {
            screen.stop().await;
        }
        #[cfg(not(target_os = "macos"))]
        if let Some(desktop) = self.relock.take() {
            crate::screen::lock_again(&self.setting.sources, desktop).await;
        }
    }

    // From the relay

    async fn hear_relay(&mut self, message: ToSession) -> Step {
        match message {
            ToSession::Answer(sdp) => self.answer(&sdp).await,
            ToSession::Candidate { candidate, mid } => {
                self.candidates += 1;
                if self.candidates > MAX_CANDIDATES {
                    return Ok(());
                }
                match &mut self.early {
                    Some(early) => early.push((candidate, mid)),
                    None => self.candidate(candidate, mid).await,
                }
                Ok(())
            }
            ToSession::End(cause) => Err(cause),
        }
    }

    async fn answer(&mut self, sdp: &str) -> Step {
        let Some(early) = self.early.take() else {
            log::warn!("a second answer for {}", self.request.session);
            return Ok(());
        };
        if let Some(key) = &self.setting.password {
            let offered = self.offered.take().ok_or(Cause::PasswordRefused)?;
            if let Err(error) = terms(self.request, self.setting, key).check_answer(&offered, sdp) {
                log::warn!("session {}: {error}", self.request.session);
                return Err(Cause::PasswordRefused);
            }
        }
        self.payloads = self.peer.answer(sdp).await.map_err(failed)?;
        self.native_wide = self
            .payloads
            .first()
            .is_some_and(|&(codec, pt)| crate::codec::native_wide(sdp, codec, pt));
        for (candidate, mid) in early {
            self.candidate(candidate, mid).await;
        }
        Ok(())
    }

    async fn candidate(&self, candidate: String, mid: String) {
        // One that cannot be used, such as a name only the viewer's network knows, is no loss.
        if let Err(error) = self.peer.candidate(candidate, mid).await {
            log::debug!("a viewer candidate: {error}");
        }
    }

    // From the viewer

    async fn hear_peer(&mut self, event: PeerEvent) -> Step {
        match event {
            PeerEvent::Candidate { candidate, mid } => {
                let message = ToRelay::Candidate {
                    session: self.request.session.clone(),
                    candidate,
                    mid,
                };
                let sent = self.setting.to_relay.send(message).await;
                sent.map_err(|_| Cause::RelayLost)?;
            }
            PeerEvent::Connected => self.connected().await?,
            // It may come back. When it does not, it is lost.
            PeerEvent::Interrupted => {}
            PeerEvent::Lost => return Err(Cause::ConnectionLost),
            PeerEvent::Opened(Channel::Control) => {
                self.control_open = true;
                self.greet().await?;
            }
            PeerEvent::Opened(_) => {}
            // The viewer closing its page closes its channels first.
            PeerEvent::Closed(channel) => {
                log::debug!("{channel:?} closed");
                return Err(Cause::ViewerEnded);
            }
            PeerEvent::KeyframeWanted => self.frames.refresh(),
            PeerEvent::RepairOverload => {
                // The first burst can overflow a shallow buffer on an otherwise
                // healthy link. Spread it out before cutting picture quality.
                if self.pace.borrow().is_some() {
                    self.rate.overloaded(Instant::now());
                }
                self.pace.send_replace(Some(self.rate.target().bitrate));
                self.retarget().await?;
                self.frames.refresh();
            }
            PeerEvent::Report { lost, round_trip } => {
                self.rate.report(Instant::now(), lost, round_trip);
                self.retarget().await?;
            }
            PeerEvent::Estimate(bitrate) => {
                self.rate.estimate(Instant::now(), bitrate);
                self.retarget().await?;
            }
            PeerEvent::Measured(bitrate) => {
                self.rate.measured(bitrate);
                self.retarget().await?;
            }
            PeerEvent::Text(channel, text) => {
                let read = match channel {
                    Channel::Control => match Control::parse(&text) {
                        Ok(message) => return self.control(message).await,
                        Err(error) => error,
                    },
                    Channel::Input => match Input::parse(&text) {
                        Ok(message) => {
                            self.input(message);
                            return Ok(());
                        }
                        Err(error) => error,
                    },
                    Channel::Clipboard => match Clipboard::parse(&text) {
                        Ok(message) => return self.clipboard(message).await,
                        Err(error) => error,
                    },
                };
                log::debug!("a message on {channel:?}: {read}");
            }
        }
        Ok(())
    }

    /// The viewer is there, and has proved the password if there is one: show it the screen.
    async fn connected(&mut self) -> Step {
        if self.connected {
            return Ok(());
        }
        self.connected = true;
        self.deadline = Some(Instant::now() + TO_SHOW);
        let video = self
            .to_send
            .take()
            .ok_or_else(|| Cause::Failed("connected twice".into()))?;
        let stream = Stream {
            track: Arc::clone(&self.peer.track),
            delivery: Arc::clone(&self.peer.delivery),
            ssrc: self.peer.ssrc,
            payloads: self.payloads.clone(),
            no_delay: self.setting.settings.performance.immediate(),
        };
        if self.peer.initially_pace().await {
            self.pace.send_replace(Some(self.rate.target().bitrate));
        }
        self.show()?;
        self.video = Some(tokio::spawn(video::send(
            stream,
            video,
            self.pace.subscribe(),
        )));
        log::info!(
            "session {}: connected, showing the {}",
            self.request.session,
            self.kind.name()
        );
        Ok(())
    }

    /// Starts the source of this kind, unless it runs already, and tells it what the last one knew.
    fn show(&mut self) -> Step {
        if self.screen.is_none() {
            self.shown += 1;
            let frames = self.frames.clone();
            self.screen = Some(launch(
                self.setting,
                &self.kind,
                &self.view,
                self.shown,
                frames,
            )?);
        }
        self.screen_ready = false;
        self.input_works = true;
        // Only a desktop knows more than plain H.264.
        let codec = match self.kind {
            Kind::Desktop(_) => self.payloads.first().map(|(codec, _)| *codec),
            Kind::Console | Kind::LockPage(_) => None,
        }
        .unwrap_or_default();
        let control = self.may(Operation::Control);
        self.kind.remember_lock(control, &mut self.relock);
        let start = match self.kind {
            Kind::Desktop(_) => Command::Start {
                control,
                clipboard: control && self.may(Operation::Clipboard),
                codec,
            },
            // These stay when the viewer may control again, and get no input until then.
            Kind::Console | Kind::LockPage(_) => Command::Start {
                control: self.request.ops.contains(&Operation::Control),
                clipboard: self.request.ops.contains(&Operation::Clipboard),
                codec,
            },
        };
        self.command(start);
        self.send_viewport();
        self.aim(self.rate.target());
        Ok(())
    }

    /// Goes on with another source while the viewer stays connected.
    async fn switch(&mut self, kind: Kind) -> Step {
        let to = match kind {
            Kind::Desktop(_) => Switch::Account,
            Kind::Console | Kind::LockPage(_) => Switch::LoginWindow,
        };
        self.switching = true;
        self.tell(&ToViewer::DesktopSwitching { to, seconds: 10 })
            .await?;
        if let Some((screen, _)) = self.screen.take() {
            // Two helpers must not hold the same desktop.
            screen.stop().await;
        }
        self.kind = kind;
        self.show()
    }

    /// Says hello once the channel is open and the source has said whether input works.
    async fn greet(&mut self) -> Step {
        if self.greeted || !self.control_open || !self.screen_ready {
            return Ok(());
        }
        self.greeted = true;
        let told = Connected {
            source: self.kind.name(),
            input: self.input_works,
        };
        let _ = self.setting.connected.send(told).await;
        let available = self.may(Operation::CtrlAltDel) && !matches!(self.kind, Kind::Console);
        self.tell(&ToViewer::Hello {
            protocol: 1,
            agent_version: machine::VERSION.into(),
            operations: self.granted(),
            ctrl_alt_del: if available {
                CtrlAltDel::Available
            } else {
                CtrlAltDel::BlockedByPolicy
            },
        })
        .await?;
        self.tell_target(self.rate.target()).await
    }

    async fn control(&mut self, message: Control) -> Step {
        match message {
            Control::Quality {
                max_bitrate,
                max_frame_rate,
            } => {
                let ceiling = if self.native_wide {
                    max_bitrate.min(source::WIDE_BITRATE)
                } else {
                    max_bitrate
                };
                self.rate.quality(ceiling, max_frame_rate);
                self.retarget().await
            }
            Control::Viewport { width, height } => {
                self.viewport = (width > 0 && height > 0).then_some((width, height));
                self.send_viewport();
                Ok(())
            }
            Control::CtrlAltDel => {
                let refused = if !self.may(Operation::CtrlAltDel) {
                    CtrlAltDelOutcome::NotAllowed
                } else if !matches!(self.kind, Kind::Desktop(_)) {
                    CtrlAltDelOutcome::Unavailable
                } else if !self.screen_ready {
                    CtrlAltDelOutcome::NotNow
                } else {
                    self.asked_ctrl_alt_del = true;
                    self.command(Command::CtrlAltDel);
                    return Ok(());
                };
                self.tell(&ToViewer::CtrlAltDelResult { outcome: refused })
                    .await
            }
            Control::End => Err(Cause::ViewerEnded),
            Control::Unknown => Ok(()),
        }
    }

    fn input(&mut self, message: Input) {
        let commands = match message {
            Input::PointerMove { x, y } => vec![Command::PointerMove { x, y }],
            Input::PointerButton { x, y, button, down } => vec![
                Command::PointerMove { x, y },
                Command::PointerButton { button, down },
            ],
            Input::Wheel { x, y, dx, dy } => vec![
                Command::PointerMove { x, y },
                Command::Wheel {
                    dx: dx.round() as i32,
                    dy: dy.round() as i32,
                },
            ],
            Input::Key {
                code,
                down,
                caps_lock,
            } => vec![Command::Key {
                code,
                down,
                caps_lock,
            }],
            Input::Text { text } => vec![Command::Text { text }],
            Input::Unknown => return,
        };
        for command in commands {
            let passed = self.shortcut.take(command, Instant::now());
            self.pass_on(passed);
        }
    }

    /// Gives the source what the viewer may do. Looking at another monitor is part of watching.
    fn pass_on(&self, commands: Vec<Command>) {
        for command in commands {
            let needed = match command {
                Command::NextView => self.request.ops.contains(&Operation::Control),
                _ => self.may(Operation::Control),
            };
            if needed {
                self.command(command);
            }
        }
    }

    async fn clipboard(&mut self, message: Clipboard) -> Step {
        let Clipboard::ClipboardText {
            id,
            part,
            last,
            text,
        } = message
        else {
            return Ok(());
        };
        let whole = match self.assembly.add(id, part, last, &text) {
            Ok(Assembled::Partly) => return Ok(()),
            Ok(whole) => whole,
            Err(error) => {
                log::debug!("clipboard: {error}");
                return Ok(());
            }
        };
        let allowed = self.may(Operation::Control) && self.may(Operation::Clipboard);
        let outcome = match whole {
            _ if !allowed => ClipboardOutcome::NotAllowed,
            Assembled::Text(text) if self.screen_ready => {
                self.command(Command::SetClipboard { text });
                ClipboardOutcome::Sent
            }
            Assembled::Text(_) => ClipboardOutcome::NotNow,
            Assembled::Partly | Assembled::TooLarge => ClipboardOutcome::TooLarge,
        };
        self.say(
            Channel::Clipboard,
            &Clipboard::ClipboardResult { id, outcome },
        )
        .await
    }

    // From the screen

    async fn hear_screen(&mut self, event: Option<Event>) -> Step {
        match event {
            None => Err(Cause::Failed("the screen source stopped".into())),
            Some(Event::Ready {
                width,
                height,
                input,
                encoder,
                ..
            }) => {
                self.screen_ready = true;
                self.input_works = input;
                self.deadline = None;
                self.greet().await?;
                log::info!(
                    "session {}: {width}x{height} from {}",
                    self.request.session,
                    plain(&encoder)
                );
                if std::mem::take(&mut self.switching) {
                    self.tell(&ToViewer::DesktopSwitched).await?;
                }
                Ok(())
            }
            Some(Event::Codecs { .. }) => Ok(()),
            Some(Event::View { view }) => {
                log::info!("session {}: showing monitor {view}", self.request.session);
                self.view = view;
                Ok(())
            }
            Some(Event::Resized { width, height }) => {
                log::debug!("the picture is {width}x{height}");
                Ok(())
            }
            Some(Event::Clipboard { text }) => {
                if !self.may(Operation::Control) || !self.may(Operation::Clipboard) {
                    return Ok(());
                }
                self.copied += 1;
                for part in Clipboard::parts(self.copied, &text) {
                    self.say(Channel::Clipboard, &part).await?;
                }
                Ok(())
            }
            Some(Event::CtrlAltDel { shown }) => {
                if !std::mem::take(&mut self.asked_ctrl_alt_del) {
                    return Ok(());
                }
                let outcome = if shown {
                    CtrlAltDelOutcome::Shown
                } else {
                    CtrlAltDelOutcome::NoEffect
                };
                self.tell(&ToViewer::CtrlAltDelResult { outcome }).await
            }
            Some(Event::Ended { reason }) => self.source_ended(&reason).await,
            Some(Event::Failed { message, .. }) => Err(Cause::Failed(plain(&message))),
        }
    }

    async fn source_ended(&mut self, reason: &str) -> Step {
        let sources = &self.setting.sources;
        match self.kind.clone() {
            Kind::Console => Err(Cause::SourceEnded("the login ended".into())),
            Kind::Desktop(desktop) if reason == SCREEN_LOCKED => {
                let page = sources.lock_page(desktop);
                let page = page.map_err(|why| Cause::SourceEnded(why.into()))?;
                log::info!("session {}: the screen locked", self.request.session);
                self.switch(page).await
            }
            Kind::Desktop(_) => Err(Cause::SourceEnded(plain(reason))),
            #[cfg(not(target_os = "macos"))]
            Kind::LockPage(desktop) if reason == console::FINISHED => {
                // Kept first: whatever happens from here on, a screen that was locked is locked again.
                self.relock = desktop.locked.then(|| desktop.clone());
                let opened = crate::screen::unlock(sources, &desktop).await;
                opened.map_err(|error| Cause::Failed(format!("unlocking the screen: {error}")))?;
                log::info!("session {}: the screen was unlocked", self.request.session);
                self.switch(Kind::Desktop(desktop)).await
            }
            Kind::LockPage(_) => {
                #[cfg(not(target_os = "macos"))]
                sources.guard.shut();
                Err(Cause::SourceEnded(
                    "too many wrong passwords for the locked screen".into(),
                ))
            }
        }
    }

    // Small things

    fn granted(&self) -> Vec<Operation> {
        let mut granted = self.request.ops.clone();
        granted.retain(|operation| self.may(*operation));
        granted
    }

    fn may(&self, operation: Operation) -> bool {
        let page = matches!(self.kind, Kind::LockPage(_));
        self.request.ops.contains(&operation)
            && supported(operation)
            && allowed(operation, self.view_only, page, self.input_works)
    }

    fn command(&self, command: Command) {
        if let Some((screen, _)) = &self.screen {
            screen.send(command);
        }
    }

    async fn retarget(&mut self) -> Step {
        let Some(target) = self.rate.news() else {
            return Ok(());
        };
        self.aim(target);
        self.tell_target(target).await
    }

    fn send_viewport(&self) {
        self.command(Command::Viewport {
            size: self.viewport,
            native_wide: self.native_wide && matches!(self.kind, Kind::Desktop(_)),
        });
    }

    fn aim(&self, target: Target) {
        self.command(Command::Target {
            bitrate: target.bitrate,
            frame_rate: target.frame_rate,
        });
        // At the target itself: 2.5 times as fast still overfilled a slow link's buffer.
        let performance = &self.setting.settings.performance;
        let paced = performance.pacing || self.pace.borrow().is_some();
        self.pace.send_replace(paced.then_some(target.bitrate));
    }

    async fn tell_target(&self, target: Target) -> Step {
        self.tell(&ToViewer::VideoTarget {
            bits_per_second: target.bitrate,
            frame_rate: target.frame_rate,
        })
        .await
    }

    async fn tell(&self, message: &ToViewer) -> Step {
        if !self.greeted {
            return Ok(());
        }
        self.say(Channel::Control, message).await
    }

    async fn say(&self, channel: Channel, message: &impl serde::Serialize) -> Step {
        let text = serde_json::to_string(message).map_err(failed)?;
        let sent = self.peer.send(channel, &text).await;
        sent.map_err(|error| {
            log::debug!("{channel:?}: {error}");
            Cause::ConnectionLost
        })
    }
}

/// Enforce the same limits we advertise during registration, even for an
/// overbroad viewer request. Session permissions can restrict these further.
fn supported(operation: Operation) -> bool {
    match operation {
        Operation::View => machine::CAPABILITIES.desktop,
        Operation::Control => machine::CAPABILITIES.input,
        Operation::Clipboard => machine::CAPABILITIES.clipboard,
        Operation::CtrlAltDel => machine::CAPABILITIES.privileged_control,
    }
}

/// Whether something that was asked for can be had. On the page that opens a locked screen a viewer
/// types even when it may only watch: that input never reaches the desktop.
fn allowed(operation: Operation, view_only: bool, page: bool, input_works: bool) -> bool {
    match operation {
        Operation::View => true,
        Operation::Control => input_works && (page || !view_only),
        Operation::Clipboard | Operation::CtrlAltDel => input_works && !view_only,
    }
}

async fn until(deadline: Option<Instant>) {
    match deadline {
        Some(at) => sleep_until(at).await,
        None => std::future::pending().await,
    }
}

async fn next_event(screen: &mut Option<Source>) -> Option<Event> {
    match screen {
        Some((_, events)) => events.recv().await.flatten(),
        None => std::future::pending().await,
    }
}

/// A request's servers replace the registered ones for its session.
pub fn servers(request: &Request, registered: &[IceServer]) -> Vec<IceServer> {
    request
        .ice_servers
        .clone()
        .unwrap_or_else(|| registered.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_capabilities_match_session_permissions() {
        assert!(supported(Operation::View));
        assert!(supported(Operation::Control));
        assert!(!allowed(Operation::Control, true, false, true));
        assert!(!allowed(Operation::Control, false, false, false));
        assert!(allowed(Operation::Control, false, false, true));
        #[cfg(target_os = "linux")]
        {
            assert!(supported(Operation::Clipboard));
            assert!(supported(Operation::CtrlAltDel));
            assert_eq!(machine::RELAY_PING, None);
        }
        #[cfg(target_os = "macos")]
        {
            assert!(!supported(Operation::Clipboard));
            assert!(!supported(Operation::CtrlAltDel));
            assert_eq!(machine::RELAY_PING, Some(Duration::from_secs(10)));
        }
    }

    #[test]
    fn watching_leaves_only_the_password_page_open_to_input() {
        let all = [
            Operation::View,
            Operation::Control,
            Operation::Clipboard,
            Operation::CtrlAltDel,
        ];
        let granted = |view_only, page, input_works| {
            let mut granted = all.to_vec();
            granted.retain(|operation| allowed(*operation, view_only, page, input_works));
            granted
        };
        assert_eq!(granted(false, false, true), all);
        assert_eq!(granted(true, false, true), [Operation::View]);
        assert_eq!(
            granted(true, true, true),
            [Operation::View, Operation::Control]
        );
        assert_eq!(granted(false, false, false), [Operation::View]);
    }
}
