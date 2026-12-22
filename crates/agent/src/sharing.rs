//! The person's half of screen sharing. The service for sign-ins has the messages, the rules and the
//! settings. This part runs as the person in their desktop session, and has the windows, the picture
//! and the connection to the viewer. It decides nothing: it does what it is told and says what came of
//! it. See "Who holds a shared screen" in docs/design.md.

mod input;
mod quality;
mod session;
mod windows;

use crate::{
    logind::{Desktop, Logind},
    screen::{self, Kind, Sources},
    session::said_codecs,
    tls,
};
use connect::{
    Lines,
    sharing::{Order, Said},
};
use console::Program;
use nix::unistd::Uid;
use rustls::ClientConfig;
use serde_json::json;
use session::Session;
use share::{FromWindow, Media, Notice, Reply, ToWindow};
use source::{Command, Event, View};
use std::{io, os::unix::net::UnixStream, path::Path, sync::Arc, time::Duration};
use tokio::{
    process,
    signal::unix::{SignalKind, signal},
    sync::mpsc,
    task::spawn_blocking,
    time::interval,
};
use windows::{Heard, Windows};

const QUESTION: &str = "unifi-remote-agent-question";
/// How often to look whether the person is still at the screen while a question is on it.
const LOOK: Duration = Duration::from_secs(2);

/// Attaches to the service and serves it until it lets go.
pub fn run(control: &Path) -> io::Result<()> {
    let mut lines = Lines::from_the_service(UnixStream::connect(control)?);
    let answer = lines.ask(&json!({"command": "attach", "role": "screen"}))?;
    if answer.get("ok") != Some(&true.into()) {
        return Err(io::Error::other("the service did not take this helper"));
    }
    let service = Service(Arc::new(lines.stream().try_clone()?));
    let (to, orders) = mpsc::channel(64);
    std::thread::spawn(move || {
        while let Ok(Some(line)) = lines.read() {
            let Ok(order) = serde_json::from_str(&line) else {
                log::warn!("an order this version does not know");
                continue;
            };
            if to.blocking_send(order).is_err() {
                break;
            }
        }
    });
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("sharing")
        .enable_all()
        .build()?;
    runtime.block_on(async move { Here::new(service)?.serve(orders).await })
}

/// The way back to the service for sign-ins.
#[derive(Clone)]
struct Service(Arc<UnixStream>);

impl Service {
    fn say(&self, said: Said) {
        // The end shows where the orders are read.
        let _ = connect::write_line(&self.0, &said);
    }

    fn media(&self, media: Media) {
        self.say(Said::Media(media));
    }

    fn window(&self, what: FromWindow) {
        self.say(Said::Window(what));
    }
}

struct Here {
    service: Service,
    sources: Sources,
    tls: Arc<ClientConfig>,
    windows: Windows,
    heard: mpsc::Receiver<Heard>,
    session: Option<Session>,
}

impl Here {
    fn new(service: Service) -> io::Result<Self> {
        let own = std::env::current_exe()?;
        let (to, heard) = mpsc::channel(16);
        Ok(Self {
            service,
            sources: Sources {
                console: Program::Login,
                helper: own.with_file_name(screen::HELPER),
                logind: Logind::default(),
                guard: Arc::default(),
            },
            tls: tls::client(None)?,
            windows: Windows::new(own.with_file_name(QUESTION), to),
            heard,
            session: None,
        })
    }

    async fn serve(mut self, mut orders: mpsc::Receiver<Order>) -> io::Result<()> {
        // A screen that was locked before the session is locked again, also when this is stopped.
        let mut stopped = signal(SignalKind::terminate())?;
        let mut look = interval(LOOK);
        loop {
            tokio::select! {
                order = orders.recv() => match order {
                    Some(order) => self.carry_out(order).await,
                    None => break,
                },
                Some(heard) = self.heard.recv() => self.hear_window(heard).await,
                happened = session::next(&mut self.session) => {
                    if let Some(session) = &mut self.session
                        && session.hear(happened).await.is_err()
                    {
                        self.end().await;
                        self.service.media(Media::Unavailable);
                    }
                }
                _ = look.tick(), if self.windows.is_asking() => {
                    if self.desktop().await.is_none() {
                        self.withdrawn("the person is not at the screen any more");
                    }
                }
                _ = stopped.recv() => break,
            }
        }
        self.windows.close();
        self.end().await;
        Ok(())
    }

    async fn carry_out(&mut self, order: Order) {
        match order {
            Order::Check => {
                let problem = self.problem().await;
                self.service.say(Said::Able(problem));
            }
            Order::Window(to) => self.show(to).await,
            Order::Start => {
                self.end().await;
                match self.start().await {
                    Ok(session) => self.session = Some(session),
                    Err(why) => {
                        log::warn!("the screen cannot be shown: {why}");
                        self.service.media(Media::Unavailable);
                    }
                }
            }
            Order::Stop => {
                self.windows.end_shared();
                self.end().await;
            }
            order => {
                if let Some(session) = &mut self.session {
                    session.carry_out(order).await;
                }
            }
        }
    }

    async fn end(&mut self) {
        if let Some(session) = self.session.take() {
            session.end().await;
        }
    }

    /// The desktop of this person, when it is the one on the screen.
    async fn desktop(&self) -> Option<Desktop> {
        let logind = self.sources.logind.clone();
        let desktop = spawn_blocking(move || logind.desktop()).await;
        let own = |desktop: &Desktop| desktop.user.uid == Uid::effective();
        desktop.ok().flatten().filter(own)
    }

    async fn start(&self) -> Result<Session, String> {
        let desktop = self.desktop().await.ok_or("another person is at it")?;
        let kind = match desktop.locked {
            true => self.sources.lock_page(desktop)?,
            false => Kind::Desktop(desktop),
        };
        let (sources, tls) = (self.sources.clone(), Arc::clone(&self.tls));
        Session::new(self.service.clone(), sources, tls, kind).map_err(|error| error.to_string())
    }

    async fn show(&mut self, to: ToWindow) {
        match to {
            ToWindow::Ask { id, .. } => {
                let opened = match self.desktop().await {
                    Some(desktop) => self.windows.ask(&to, id, desktop.locked).await,
                    None => Err(io::Error::other("another person is at the screen")),
                };
                if let Err(error) = opened {
                    log::warn!("the question could not be shown: {error}");
                    self.service.window(FromWindow::Answer(id, Reply::Gone));
                }
            }
            ToWindow::Withdraw(_) => self.windows.end_question(),
            ToWindow::Tell(notice) => {
                if let Some(session) = &mut self.session {
                    match notice {
                        Notice::Controlled { .. } => session.control(true).await,
                        Notice::ControlEnded => session.control(false).await,
                        _ => {}
                    }
                }
                if let Err(error) = self.windows.tell(&notice).await {
                    self.not_told(&error.to_string());
                }
            }
        }
    }

    async fn hear_window(&mut self, heard: Heard) {
        match self.windows.hear(heard).await {
            Ok(Some(said)) => self.service.window(said),
            Ok(None) => {}
            Err(windows::Lost::Question) => self.withdrawn("its window ended"),
            Err(windows::Lost::Shared(why)) => self.not_told(&why),
        }
    }

    /// Nobody can answer the question any more, and that is no silence.
    fn withdrawn(&mut self, why: &str) {
        if let Some(id) = self.windows.end_question_early() {
            log::warn!("the question is not on the screen any more: {why}");
            self.service.window(FromWindow::Answer(id, Reply::Gone));
        }
    }

    /// Nobody watches a screen whose person is not told so.
    fn not_told(&self, why: &str) {
        log::warn!("the window that says who sees the screen is gone: {why}");
        self.service.media(Media::Unavailable);
    }

    /// Why the screen cannot be shown here, for the person.
    async fn problem(&self) -> Option<String> {
        const PACKAGE: &str = "The part that shows the desktop is missing. Install the package unifi-remote-desktop, then sign out and in again.";
        if !self.sources.helper.exists() || !self.windows.program().exists() {
            return Some(PACKAGE.into());
        }
        let checked = process::Command::new(self.windows.program())
            .arg("--check")
            .output()
            .await;
        match checked {
            Ok(output) if output.status.success() => {}
            Ok(output) => {
                let said = String::from_utf8_lossy(&output.stderr);
                log::warn!("the question's window: {}", said.trim());
                return Some("No question can be shown on this desktop. It needs X11 programs to work: install the package xwayland, then sign out and in again.".into());
            }
            Err(error) => {
                return Some(format!("The question's window cannot be started: {error}."));
            }
        }
        let user = nix::unistd::User::from_uid(Uid::effective());
        let user = user.ok().flatten()?;
        // It tries its encoders before it is told to show anything.
        let kind = Kind::Desktop(Desktop {
            session: String::new(),
            user,
            locked: false,
        });
        let ((events, mut said), (frames, _)) = (mpsc::channel(8), mpsc::channel(1));
        let screen = screen::Screen::start(&self.sources, &kind, &View::Primary, 0, events, frames);
        let screen = match screen {
            Ok(screen) => screen,
            Err(error) => return Some(format!("The desktop cannot be shown: {error}.")),
        };
        let codecs = said_codecs(&mut said).await;
        screen.stop().await;
        match codecs {
            Ok(_) => None,
            Err(why) => Some(format!("The desktop cannot be shown: {why}.")),
        }
    }
}

/// What a helper that ended says about it.
fn reason(event: Option<Event>) -> String {
    match event {
        Some(Event::Failed { message, .. }) => crate::session::plain(&message),
        Some(Event::Ended { reason }) => crate::session::plain(&reason),
        _ => "the program that shows the desktop stopped".into(),
    }
}

/// For a source that must show itself only when somebody watches.
fn start(control: bool) -> Command {
    Command::Start {
        control,
        clipboard: false,
        codec: source::Codec::H264,
    }
}
