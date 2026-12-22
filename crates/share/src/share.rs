//! Everything a computer does about screen sharing: at most one session at a time, whichever site
//! it comes through.

use crate::{
    ask::{Asker, Desk, Notice, Person, QuestionId, Reply, Silence},
    clock::{Clock, Now},
    message::{self, FromViewer, Request},
    record::{End, Record, Viewer},
    session::{Action, Around, Media, Over, QUIET, Session, refused},
};
use serde_json::json;
use std::{
    collections::{BTreeMap, VecDeque},
    time::Duration,
};

const OLD_MS: i64 = 120_000;
/// Within this time a viewer can still say that it was the one who stopped.
const CORRECTION: Duration = Duration::from_secs(3);
const REMEMBERED: usize = 256;

/// Whether a screen can be shared here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Able {
    Yes,
    /// Remote Desktop is running. Only one of the two does at a time.
    Busy,
    /// Something is missing; say what the person can do about it.
    No(String),
}

/// What a viewer is told about this computer when a session starts.
#[derive(Clone, Debug)]
pub struct Host {
    pub user: String,
    pub name: String,
}

struct Site {
    name: String,
    device: String,
}

pub struct Share {
    clock: Box<dyn Clock>,
    desk: Desk,
    host: Host,
    able: Able,
    told: Option<String>,
    dialog: bool,
    sites: BTreeMap<String, Site>,
    session: Option<Session>,
    /// Requests that were heard already.
    heard: VecDeque<Viewer>,
    /// Until when a viewer the person refused has to wait, by site and peer.
    quiet: BTreeMap<(String, String), Duration>,
    last: Option<(Viewer, End, Duration)>,
    out: Vec<Action>,
}

impl Share {
    pub fn new(clock: Box<dyn Clock>, person: Box<dyn Person>, host: Host) -> Self {
        Self {
            clock,
            desk: Desk::new(person),
            host,
            able: Able::Yes,
            told: None,
            dialog: false,
            sites: BTreeMap::new(),
            session: None,
            heard: VecDeque::new(),
            quiet: BTreeMap::new(),
            last: None,
            out: Vec::new(),
        }
    }

    /// What it means when nobody answers. An open question keeps the stricter of both settings.
    pub fn set_silence(&mut self, silence: Silence) {
        self.run_due();
        self.desk.silence = silence;
    }

    pub fn set_able(&mut self, able: Able) {
        self.run_due();
        let refusal = match able {
            Able::Yes => None,
            Able::Busy => Some("busy"),
            Able::No(_) => Some("error"),
        };
        self.able = able;
        if let Some(refusal) = refusal
            && self.session.as_ref().is_some_and(Session::is_asking)
        {
            self.refuse_open(refusal);
        }
    }

    /// Whether another window of ours asks the person something. A viewer must not answer it.
    pub fn set_dialog(&mut self, open: bool) {
        self.dialog = open;
        self.run_due();
    }

    /// A site whose sign-in is good, and the id the workspace knows this device by.
    pub fn set_site(&mut self, site: &str, name: &str, device: &str) {
        let (name, device) = (name.to_owned(), device.to_owned());
        self.sites.insert(site.into(), Site { name, device });
    }

    /// The sign-in ended or was removed.
    pub fn remove_site(&mut self, site: &str) {
        let now = self.settle_due();
        self.sites.remove(site);
        let of_site = |session: &&Session| session.viewer.site == site;
        if self
            .session
            .as_ref()
            .filter(of_site)
            .is_some_and(Session::is_asking)
        {
            self.refuse_open("error");
        } else if let Some(session) = self.session.take_if(|session| of_site(&&*session)) {
            self.finish(now, session, Some(End::CredentialRemoved));
        }
    }

    /// The site's connection came or went.
    pub fn signal(&mut self, site: &str, up: bool) {
        let now = self.settle_due();
        self.with(|session, around| {
            if session.viewer.site == site {
                session.signal(now, up, around);
            }
            Ok(())
        });
    }

    /// A question is in sight, so its countdown begins. Behind a lock screen counts too.
    pub fn shown(&mut self, id: QuestionId) {
        let now = self.settle_due();
        self.with(|session, _| {
            session.shown(now, id);
            Ok(())
        });
    }

    /// What the person answered. A refusal wins over a countdown that has just run out.
    pub fn answer(&mut self, id: QuestionId, reply: Reply) {
        let now = match reply {
            Reply::Refuse => self.now(),
            Reply::Allow | Reply::Gone => self.settle_due(),
        };
        self.with(|session, around| session.answer(now, id, reply, around));
        self.run_due();
    }

    /// The person's Stop: ends the session or refuses the request, without a question.
    pub fn stop(&mut self) {
        let now = self.now();
        let Some(viewer) = self.session.as_ref().map(|session| session.viewer.clone()) else {
            return;
        };
        self.quiet_viewer(now, &viewer);
        if self.session.as_ref().is_some_and(Session::is_asking) {
            self.refuse_open("declined");
        } else if let Some(session) = self.session.take() {
            self.finish(now, session, Some(End::UserStopped));
        }
    }

    /// The person takes the mouse and the keyboard back.
    pub fn revoke_control(&mut self) {
        let now = self.now();
        self.with(|session, around| {
            session.revoke_control(now, around);
            Ok(())
        });
        self.run_due();
    }

    pub fn media(&mut self, media: Media) {
        let now = self.settle_due();
        self.with(|session, around| session.media(now, media, around));
        // A pause takes effect before the next input.
        self.run_due();
    }

    /// A message from a viewer. `peer` and `request` are from its topic.
    pub fn receive(&mut self, site: &str, peer: &str, request: &str, bytes: &[u8]) {
        let now = self.settle_due();
        let Some(known) = self.sites.get(site) else {
            return;
        };
        let Some((message, device)) = message::read(bytes) else {
            log::debug!("a message for screen sharing has a wrong form");
            return;
        };
        // Everything this person is signed in on gets the same messages.
        if device.is_some_and(|device| device != known.device) {
            return;
        }
        let viewer = Viewer {
            site: site.into(),
            peer: peer.into(),
            request: request.into(),
        };
        match message {
            FromViewer::Ping => {
                let pong = json!({"type": "presencePong", "deviceId": known.device});
                self.send(viewer, &pong);
            }
            FromViewer::Request(asked) => self.request(now, viewer, asked),
            other => self.for_session(now, &viewer, other),
        }
        self.run_due();
    }

    fn request(&mut self, now: Now, viewer: Viewer, asked: Request) {
        if self.heard.contains(&viewer) {
            return;
        }
        if self.heard.len() == REMEMBERED {
            self.heard.pop_front();
        }
        self.heard.push_back(viewer.clone());
        self.quiet.retain(|_, until| now.up < *until);
        let peer = (viewer.site.clone(), viewer.peer.clone());
        let refusal = if self.session.is_some() || self.able == Able::Busy {
            "busy"
        } else if let Able::No(why) = &self.able {
            if self.told.as_ref() != Some(why) {
                self.told = Some(why.clone());
                self.desk.person.tell(Notice::CannotShare(why.clone()));
            }
            "error"
        } else if self.quiet.contains_key(&peer) {
            "busy"
        } else if now.wall_ms.saturating_sub(asked.requested_at) > OLD_MS {
            "expired"
        } else {
            let site = self.sites.get(&viewer.site);
            let asker = Asker {
                name: asked.name,
                role: asked.role,
                site: site.map_or(String::new(), |site| site.name.clone()),
            };
            let (reason, minutes) = (asked.reason, asked.minutes);
            let to = viewer.clone();
            let mut around = around(&mut self.desk, &mut self.out, &self.host, self.dialog);
            self.session = Session::ask(now, to, asker, reason, minutes, &mut around);
            if self.session.is_some() {
                return;
            }
            "error"
        };
        self.send(viewer, &refused(refusal));
    }

    fn for_session(&mut self, now: Now, viewer: &Viewer, message: FromViewer) {
        let of_session = self.session.as_ref().is_some_and(|s| s.viewer == *viewer);
        if !of_session {
            if message == (FromViewer::End { by_viewer: true }) {
                self.correct(now, viewer);
            }
            return;
        }
        self.with(|session, around| {
            match message {
                FromViewer::RequestCancel | FromViewer::End { .. } => {
                    return session.cancel_request();
                }
                FromViewer::ExtendCancel => session.cancel_extension(now, around),
                FromViewer::ControlCancel => session.cancel_control(now, around),
                FromViewer::Answer(sdp) => session.answered(now, sdp, around),
                FromViewer::Candidate(candidate) => session.candidate(candidate, around),
                FromViewer::Extend { minutes } => session.extend(now, minutes, around),
                FromViewer::ControlRequest => session.request_control(now, around),
                FromViewer::ControlRelease => session.release_control(now, around),
                FromViewer::Ping | FromViewer::Request(_) => {}
            }
            Ok(())
        });
    }

    fn correct(&mut self, now: Now, viewer: &Viewer) {
        let recent = |(last, why, at): &mut (Viewer, End, Duration)| {
            last == viewer && why.for_viewer() == "error" && now.up <= *at + CORRECTION
        };
        if let Some((viewer, ..)) = self.last.take_if(recent) {
            let why = End::ViewerStopped;
            self.out
                .push(Action::Record(Record::Correction { viewer, why }));
        }
    }

    /// Does what is due. Every other call does so too; the service calls this after
    /// [`Share::next_due`].
    pub fn run_due(&mut self) {
        self.settle_due();
    }

    fn settle_due(&mut self) -> Now {
        let now = self.now();
        self.with(|session, around| session.due(now, around));
        now
    }

    /// Whose session or request there is now.
    pub fn viewer(&self) -> Option<&Viewer> {
        self.session.as_ref().map(|session| &session.viewer)
    }

    /// How long nothing is due, or `None` while there is no session.
    pub fn next_due(&self) -> Option<Duration> {
        let now = Now::of(self.clock.as_ref());
        let session = self.session.as_ref();
        session.map(|session| session.next_due(now, self.dialog))
    }

    pub fn take_actions(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.out)
    }

    fn now(&self) -> Now {
        Now::of(self.clock.as_ref())
    }

    fn send(&mut self, to: Viewer, message: &serde_json::Value) {
        let message = message.to_string();
        self.out.push(Action::Send { to, message });
    }

    /// Lets the session do something, and ends it if that is what came of it.
    fn with(&mut self, act: impl FnOnce(&mut Session, &mut Around) -> Result<(), Over>) {
        let Some(mut session) = self.session.take() else {
            return;
        };
        let mut around = around(&mut self.desk, &mut self.out, &self.host, self.dialog);
        match act(&mut session, &mut around) {
            Ok(()) => self.session = Some(session),
            Err(over) => {
                let now = self.now();
                if over.refused {
                    self.quiet_viewer(now, &session.viewer);
                }
                self.finish(now, session, over.why);
            }
        }
    }

    fn finish(&mut self, now: Now, session: Session, why: Option<End>) {
        if let Some(why) = why {
            self.last = Some((session.viewer.clone(), why, now.up));
        }
        let mut around = around(&mut self.desk, &mut self.out, &self.host, self.dialog);
        session.end(now, why, &mut around);
    }

    fn refuse_open(&mut self, reason: &str) {
        let now = self.now();
        if let Some(session) = self.session.take() {
            self.send(session.viewer.clone(), &refused(reason));
            self.finish(now, session, None);
        }
    }

    fn quiet_viewer(&mut self, now: Now, viewer: &Viewer) {
        let peer = (viewer.site.clone(), viewer.peer.clone());
        self.quiet.insert(peer, now.up + QUIET);
    }
}

fn around<'a>(
    desk: &'a mut Desk,
    out: &'a mut Vec<Action>,
    host: &'a Host,
    dialog: bool,
) -> Around<'a> {
    Around {
        desk,
        out,
        user: &host.user,
        host: &host.name,
        dialog,
    }
}
