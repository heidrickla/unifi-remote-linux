//! What one viewer sees: the source of the picture, and the connection it goes over.

use super::{
    Service,
    input::Hands,
    quality::{Quality, Report},
    reason, start,
};
use crate::{
    logind::Desktop,
    peer::{Channel, Peer, PeerEvent, Purpose},
    screen::{Kind, Screen, Sources, lock_again, unlock},
    session::SCREEN_LOCKED,
    video::{self, Stream},
};
use connect::sharing::{Order, Said};
use proto::IceServer;
use rustls::ClientConfig;
use share::{Candidate, FromWindow, Media};
use source::{Codec, Command, Event, View};
use std::{io, sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
    time::{Instant, sleep_until},
};
use webrtc::error::Result as RtcResult;

/// The helper's self-test, which it does when it starts.
const TO_SAY_CODECS: Duration = Duration::from_secs(8);
/// The largest picture. The vendor's viewer expects no more.
const LARGEST: (u32, u32) = (1920, 1080);
const MAX_INPUT: usize = 4096;
/// What the helper says when the person stops it in the desktop's own menu.
const STOPPED_ON_DESKTOP: &str = "stoppedOnDesktop";

type Made = (Peer, String, mpsc::Receiver<PeerEvent>);

pub enum Happened {
    Screen(Option<Event>),
    Peer(PeerEvent),
    Made(RtcResult<Made>),
    Kept,
    Late,
}

/// The session cannot go on.
pub struct Over;
type Step = Result<(), Over>;

pub struct Session {
    service: Service,
    sources: Sources,
    tls: Arc<ClientConfig>,
    kind: Kind,
    view: View,
    screen: Option<(Screen, mpsc::Receiver<Option<Event>>)>,
    /// How many sources this session has had.
    shown: u32,
    frames: video::Feed,
    /// The other end, until the viewer is connected.
    to_send: Option<video::Frames>,
    /// When the helper must have said that it can encode.
    deadline: Option<Instant>,
    making: Option<JoinHandle<RtcResult<Made>>>,
    peer: Option<(Peer, mpsc::Receiver<PeerEvent>)>,
    /// The viewer's candidates that came before its answer.
    early: Option<Vec<Candidate>>,
    payloads: Vec<(Codec, u8)>,
    video: Option<JoinHandle<RtcResult<()>>>,
    controlled: bool,
    hands: Hands,
    quality: Quality,
    pace: watch::Sender<Option<u32>>,
    /// When the last report came, and how many frames had been sent by then.
    reported: (Instant, u64),
    /// The desktop to lock again, because it was locked when the viewer came.
    relock: Option<Desktop>,
}

/// What happens next in a session, if there is one.
pub async fn next(session: &mut Option<Session>) -> Happened {
    let Some(session) = session else {
        return std::future::pending().await;
    };
    let due = session.hands.due();
    tokio::select! {
        event = next_event(&mut session.screen) => Happened::Screen(event),
        event = next_word(&mut session.peer) => Happened::Peer(event),
        made = finished(&mut session.making) => {
            session.making = None;
            Happened::Made(made)
        }
        () = until(due) => Happened::Kept,
        () = until(session.deadline) => Happened::Late,
    }
}

async fn next_event(screen: &mut Option<(Screen, mpsc::Receiver<Option<Event>>)>) -> Option<Event> {
    match screen {
        Some((_, events)) => events.recv().await.flatten(),
        None => std::future::pending().await,
    }
}

async fn next_word(peer: &mut Option<(Peer, mpsc::Receiver<PeerEvent>)>) -> PeerEvent {
    if let Some((_, events)) = peer
        && let Some(event) = events.recv().await
    {
        return event;
    }
    std::future::pending().await
}

async fn finished(making: &mut Option<JoinHandle<RtcResult<Made>>>) -> RtcResult<Made> {
    match making {
        Some(task) => match task.await {
            Ok(made) => made,
            Err(error) => Err(webrtc::error::Error::Other(error.to_string())),
        },
        None => std::future::pending().await,
    }
}

async fn until(deadline: Option<Instant>) {
    match deadline {
        Some(at) => sleep_until(at).await,
        None => std::future::pending().await,
    }
}

async fn make(servers: Vec<IceServer>, tls: Arc<ClientConfig>) -> RtcResult<Made> {
    let (to, events) = mpsc::channel(256);
    let peer = Peer::new(&servers, &[Codec::H264], Purpose::ScreenSharing, &tls, to).await?;
    let offer = peer.offer().await?;
    Ok((peer, offer, events))
}

impl Session {
    pub fn new(
        service: Service,
        sources: Sources,
        tls: Arc<ClientConfig>,
        kind: Kind,
    ) -> io::Result<Self> {
        let (frames, to_send) = video::channel(crate::Priority::Balanced);
        let mut session = Self {
            service,
            sources,
            tls,
            kind,
            view: View::Primary,
            screen: None,
            shown: 0,
            frames,
            to_send: Some(to_send),
            deadline: None,
            making: None,
            peer: None,
            early: None,
            payloads: Vec::new(),
            video: None,
            controlled: false,
            hands: Hands::default(),
            quality: Quality::default(),
            pace: watch::channel(None).0,
            reported: (Instant::now(), 0),
            relock: None,
        };
        if matches!(session.kind, Kind::Desktop(_)) {
            // It shows nothing before the viewer is connected, but says whether it could.
            session.launch()?;
            session.deadline = Some(Instant::now() + TO_SAY_CODECS);
        } else {
            session.began();
            session.service.media(Media::Page(true));
        }
        Ok(session)
    }

    fn began(&self) {
        self.service.media(Media::Started {
            what: "the desktop".into(),
            control: true,
        });
    }

    fn launch(&mut self) -> io::Result<()> {
        self.shown += 1;
        let (to, events) = mpsc::channel(64);
        let (view, frames) = (&self.view, self.frames.clone());
        let screen = Screen::start(&self.sources, &self.kind, view, self.shown, to, frames)?;
        self.screen = Some((screen, events));
        Ok(())
    }

    // ---- From the service ----

    pub async fn carry_out(&mut self, order: Order) {
        match order {
            Order::Offer(servers) => {
                self.early = Some(Vec::new());
                if let Some((peer, _)) = self.peer.take() {
                    close(&peer).await;
                }
                if let Some(making) = self.making.take() {
                    making.abort();
                }
                self.making = Some(tokio::spawn(make(servers, Arc::clone(&self.tls))));
            }
            Order::Answer(sdp) => {
                let (Some((peer, _)), Some(early)) = (&self.peer, self.early.take()) else {
                    return;
                };
                match peer.answer(&sdp).await {
                    Ok(payloads) => self.payloads = payloads,
                    Err(error) => {
                        log::warn!("the viewer's answer: {error}");
                        self.service.media(Media::Failed);
                        return;
                    }
                }
                for candidate in early {
                    self.candidate(candidate).await;
                }
            }
            Order::Candidate(candidate) => match &mut self.early {
                Some(early) => early.push(candidate),
                None => self.candidate(candidate).await,
            },
            Order::Input(input) if matches!(self.kind, Kind::Desktop(_)) && self.controlled => {
                let commands = self.hands.take(input);
                self.command_all(commands);
            }
            // It reaches the page and never the desktop, whichever of the two came in between.
            Order::PageInput(input) if matches!(self.kind, Kind::LockPage(_)) => {
                let commands = self.hands.take(input);
                self.command_all(commands);
            }
            Order::ReleaseAll => {
                let commands = self.hands.release();
                self.command_all(commands);
            }
            _ => {}
        }
    }

    async fn candidate(&self, candidate: Candidate) {
        let Some((peer, _)) = &self.peer else {
            return;
        };
        let line = candidate.line.unwrap_or(0).to_string();
        let mid = candidate.mid.unwrap_or(line);
        // One that cannot be used, such as a name only the viewer's network knows, is no loss.
        if let Err(error) = peer.candidate(candidate.candidate, mid).await {
            log::debug!("a viewer candidate: {error}");
        }
    }

    /// The person gave the viewer the mouse and the keyboard, or took them back.
    pub async fn control(&mut self, on: bool) {
        self.controlled = on;
        // A new helper: one that watches has no way to type, and the old one lets go of every key.
        if matches!(self.kind, Kind::Desktop(_)) && self.video.is_some() {
            self.stop_screen().await;
            if self.show().is_err() {
                self.service.media(Media::Unavailable);
            }
        }
    }

    // ---- What happens ----

    pub async fn hear(&mut self, happened: Happened) -> Step {
        match happened {
            Happened::Screen(event) => self.hear_screen(event).await,
            Happened::Peer(event) => self.hear_peer(event).await,
            Happened::Made(Ok((peer, offer, events))) => {
                self.peer = Some((peer, events));
                self.service.media(Media::Offer(offer));
                Ok(())
            }
            Happened::Made(Err(error)) => {
                log::warn!("no offer could be made: {error}");
                self.service.media(Media::Failed);
                Ok(())
            }
            Happened::Kept => {
                let commands = self.hands.give_up();
                self.command_all(commands);
                Ok(())
            }
            Happened::Late => {
                log::warn!("the program that shows the desktop does not answer");
                Err(Over)
            }
        }
    }

    async fn hear_peer(&mut self, event: PeerEvent) -> Step {
        match event {
            PeerEvent::Candidate { candidate, mid } => {
                self.service.media(Media::Candidate(Candidate {
                    candidate,
                    mid: Some(mid),
                    // Everything goes over the connection of the first section.
                    line: Some(0),
                }));
            }
            PeerEvent::Connected => self.connected().await?,
            PeerEvent::Interrupted | PeerEvent::Closed(Channel::Control) => {
                self.service.media(Media::Disconnected);
            }
            PeerEvent::Lost => self.service.media(Media::Failed),
            PeerEvent::Opened(Channel::Control) => self.tell_quality().await,
            PeerEvent::Opened(_) => self.service.media(Media::InputOpen(true)),
            PeerEvent::Closed(_) => self.service.media(Media::InputOpen(false)),
            PeerEvent::KeyframeWanted => self.frames.refresh(),
            PeerEvent::RepairOverload => {
                self.pace.send_replace(Some(self.quality.tier().bitrate));
                self.frames.refresh();
            }
            PeerEvent::Text(Channel::Control, text) => {
                if let Some(report) = Report::read(&text) {
                    self.report(&report).await;
                }
            }
            PeerEvent::Text(_, text) => self.input(text),
            // The steps go by what the viewer says of itself.
            PeerEvent::Report { .. } | PeerEvent::Estimate(_) | PeerEvent::Measured(_) => {}
        }
        Ok(())
    }

    fn input(&mut self, text: String) {
        if text.len() > MAX_INPUT {
            return;
        }
        // Looking at another monitor is part of watching, so this does not wait for control.
        if !self.controlled
            && matches!(self.kind, Kind::Desktop(_))
            && let Some(input) = share::Input::read(text.as_bytes())
            && self.hands.take(input).contains(&Command::NextView)
        {
            self.command(Command::NextView);
        }
        // Whether it counts is for the service to say.
        self.service.media(Media::Input(text.into_bytes()));
    }

    async fn report(&mut self, report: &Report) {
        let Some((peer, _)) = &self.peer else {
            return;
        };
        let (now, frames) = (Instant::now(), peer.delivery.frames());
        let (before, had) = std::mem::replace(&mut self.reported, (now, frames));
        let seconds = (now - before).as_secs_f64().max(0.1);
        let sent = frames.saturating_sub(had) as f64 / seconds;
        if self.quality.report(now, report, sent) {
            log::debug!("quality: {}", self.quality.tier().name);
            self.aim();
            self.tell_quality().await;
        }
    }

    async fn tell_quality(&self) {
        let message = self.quality.tier().message().to_string();
        if let Some((peer, _)) = &self.peer
            && let Err(error) = peer.send(Channel::Control, &message).await
        {
            log::debug!("the quality could not be told: {error}");
        }
    }

    async fn connected(&mut self) -> Step {
        self.service.media(Media::Connected);
        let Some((peer, _)) = &self.peer else {
            return Ok(());
        };
        if let Some(address) = peer.viewer_address().await {
            self.service.say(Said::Address(address));
        }
        // It may have come back after a break.
        let Some(frames) = self.to_send.take() else {
            return Ok(());
        };
        let stream = Stream {
            track: Arc::clone(&peer.track),
            delivery: Arc::clone(&peer.delivery),
            ssrc: peer.ssrc,
            payloads: self.payloads.clone(),
            no_delay: false,
        };
        if peer.initially_pace().await {
            self.pace.send_replace(Some(self.quality.tier().bitrate));
        }
        self.show()?;
        self.video = Some(tokio::spawn(video::send(
            stream,
            frames,
            self.pace.subscribe(),
        )));
        Ok(())
    }

    /// Shows this kind of screen, with a source of its own.
    fn show(&mut self) -> Step {
        if self.screen.is_none()
            && let Err(error) = self.launch()
        {
            log::warn!("the screen source: {error}");
            return Err(Over);
        }
        // The page takes a password, which is no control of the desktop.
        let page = matches!(self.kind, Kind::LockPage(_));
        self.kind.remember_lock(self.controlled, &mut self.relock);
        self.command(start(page || self.controlled));
        self.command(Command::Viewport {
            size: Some(LARGEST),
            native_wide: false,
        });
        self.aim();
        Ok(())
    }

    async fn switch(&mut self, kind: Kind) -> Step {
        self.stop_screen().await;
        let page = matches!(kind, Kind::LockPage(_));
        self.kind = kind;
        self.service.media(Media::Page(page));
        self.show()
    }

    /// Two helpers must not hold the same desktop.
    async fn stop_screen(&mut self) {
        self.hands = Hands::default();
        if let Some((screen, _)) = self.screen.take() {
            screen.stop().await;
        }
    }

    async fn hear_screen(&mut self, event: Option<Event>) -> Step {
        match event {
            Some(Event::Codecs { .. }) => {
                if self.deadline.take().is_some() {
                    self.began();
                }
                Ok(())
            }
            Some(Event::Ready {
                width,
                height,
                input,
                ..
            }) => {
                log::info!("the viewer sees {width}x{height}");
                if self.controlled && !input {
                    log::warn!("this desktop takes no input from a viewer");
                    self.service.media(Media::InputOpen(false));
                }
                Ok(())
            }
            Some(Event::View { view }) => {
                self.view = view;
                Ok(())
            }
            Some(Event::Ended { reason }) => self.source_ended(&reason).await,
            None | Some(Event::Failed { .. }) => {
                log::warn!("the screen: {}", reason(event));
                Err(Over)
            }
            Some(Event::Resized { .. } | Event::Clipboard { .. } | Event::CtrlAltDel { .. }) => {
                Ok(())
            }
        }
    }

    async fn source_ended(&mut self, reason: &str) -> Step {
        match self.kind.clone() {
            Kind::Desktop(desktop) if reason == SCREEN_LOCKED => {
                let page = self.sources.lock_page(desktop).map_err(|why| {
                    log::warn!("{why}");
                    Over
                })?;
                log::info!("the screen locked, so the viewer sees the password page");
                self.switch(page).await
            }
            Kind::Desktop(_) if reason == STOPPED_ON_DESKTOP => {
                self.screen = None;
                self.service.window(FromWindow::Stop);
                Ok(())
            }
            Kind::LockPage(desktop) if reason == console::FINISHED => {
                // Kept first: whatever happens from here on, a screen that was locked is locked again.
                self.relock = Some(desktop.clone());
                if let Err(error) = unlock(&self.sources, &desktop).await {
                    log::warn!("unlocking the screen: {error}");
                    return Err(Over);
                }
                log::info!("the viewer gave the password and the screen was unlocked");
                self.switch(Kind::Desktop(desktop)).await
            }
            Kind::LockPage(_) => {
                self.sources.guard.shut();
                log::warn!("too many wrong passwords for the locked screen");
                Err(Over)
            }
            Kind::Console | Kind::Desktop(_) => Err(Over),
        }
    }

    pub async fn end(mut self) {
        if let Some(video) = self.video.take() {
            video.abort();
        }
        if let Some(making) = self.making.take() {
            making.abort();
        }
        if let Some((peer, _)) = self.peer.take() {
            close(&peer).await;
        }
        self.stop_screen().await;
        if let Some(desktop) = self.relock.take() {
            lock_again(&self.sources, desktop).await;
        }
    }

    // ---- Small things ----

    fn command(&self, command: Command) {
        if let Some((screen, _)) = &self.screen {
            screen.send(command);
        }
    }

    fn command_all(&self, commands: Vec<Command>) {
        for command in commands {
            self.command(command);
        }
    }

    fn aim(&self) {
        let tier = self.quality.tier();
        if self.pace.borrow().is_some() {
            self.pace.send_replace(Some(tier.bitrate));
        }
        self.command(Command::Target {
            bitrate: tier.bitrate,
            frame_rate: tier.frame_rate,
        });
    }
}

async fn close(peer: &Peer) {
    if let Err(error) = peer.close().await {
        log::debug!("closing the connection: {error}");
    }
}
