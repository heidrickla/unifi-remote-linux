//! Showing a person's screen to someone who asks through a site. This service has the messages, the
//! rules and the settings. The picture, the question and the connection to the viewer are in the
//! person's own desktop session, which attaches here: see "Who holds a shared screen" in
//! docs/design.md.

use crate::{
    caller::Refusal,
    core::{Core, LONG, ourselves, spawn},
    signal::lock,
    wire::{Lines, answer, with},
};
use account::{Account, Kind, Owner, Platform, SiteId};
use cloud::Address;
use proto::IceServer;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use share::{
    Able, Action, By, Candidate, Clock, FromWindow, Host, Input, Media, Notice, Person, Question,
    QuestionId, Share, Silence, ToWindow,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    net::{IpAddr, Shutdown},
    os::unix::net::UnixStream,
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use trust::{Flag, Managed, Unusable};

/// Where the service of Remote Desktop listens. While somebody uses that, nobody else is shown the
/// screen.
const REMOTE_DESKTOP: &str = "/run/unifi-remote-agent/control";
/// A desktop session that does not take what it is told, or a viewer that is told of the end.
const PATIENCE: Duration = Duration::from_secs(3);

/// How soon the desk is asked again whether it can, when it could not and somebody wants to see it.
const CHECK_AGAIN: Duration = Duration::from_secs(60);

const NOBODY: &str = "Nobody is signed in to the desktop of this computer, so nobody can be asked.";
const NO_ORGANIZATION: &str =
    "Only a UniFi organization can ask for a screen, and you are signed in to none.";
const NOT_KNOWN_YET: &str = "This desktop is being tried out. Look again in a few seconds.";

/// From this service to the person's session. Each is one line of JSON.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Order {
    /// Find out whether the screen can be shown here, and say so with [`Said::Able`].
    Check,
    Window(ToWindow),
    Start,
    Offer(Vec<IceServer>),
    Answer(String),
    Candidate(Candidate),
    Input(Input),
    PageInput(Input),
    ReleaseAll,
    Stop,
}

/// And back.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Said {
    /// Why the screen cannot be shown, for the person. `None` when it can.
    Able(Option<String>),
    Window(FromWindow),
    Media(Media),
    /// Where the viewer connects from, for the journal.
    Address(String),
}

/// What an owner's thread hears about.
enum Happened {
    Message {
        from: (SiteId, Address),
        bytes: Vec<u8>,
    },
    Signal(SiteId, bool),
    /// Told back once the viewer's last message is on its way.
    SiteGone(SiteId, Sender<()>),
    Attached(Arc<Desk>),
    Gone(Arc<Desk>),
    Said(Said),
    /// Told back once they count.
    Settings(Sender<()>),
    Stop,
    RevokeControl,
}

/// The person's session, as far as this service writes to it.
struct Desk(UnixStream);

impl Desk {
    fn order(&self, order: &Order) -> bool {
        let written = crate::wire::write(&self.0, order);
        if written.is_err() {
            // Half a line may be out. The reading side sees the end too.
            let _ = self.0.shutdown(Shutdown::Both);
        }
        written.is_ok()
    }
}

/// What the status tells.
#[derive(Default)]
struct Told {
    problem: Option<String>,
    asking: bool,
    session: Option<Shared>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Shared {
    asker: String,
    site: String,
    control: bool,
    allowed_by: By,
    /// Seconds since 1970.
    since: u64,
}

struct Room {
    to: Sender<Happened>,
    told: Arc<Mutex<Told>>,
}

#[derive(Default)]
pub struct Sharing {
    rooms: Mutex<BTreeMap<Owner, Room>>,
}

impl Sharing {
    /// Tells an owner's thread, and starts it the first time. The computer's own account has none:
    /// a question needs a person.
    fn tell(&self, core: &Arc<Core>, owner: Owner, happened: Happened) {
        if owner == Owner::Machine {
            return;
        }
        let mut rooms = lock(&self.rooms);
        let room = rooms.entry(owner).or_insert_with(|| {
            let (to, from) = channel();
            let told = Arc::<Mutex<Told>>::default();
            let (core, seen) = (core.clone(), told.clone());
            if let Err(error) = spawn("sharing", move || Work::new(core, owner, seen).run(&from)) {
                log::error!("a thread could not be started: {error}");
            }
            Room { to, told }
        });
        let _ = room.to.send(happened);
    }

    pub fn message(&self, core: &Arc<Core>, owner: Owner, from: (SiteId, Address), bytes: Vec<u8>) {
        self.tell(core, owner, Happened::Message { from, bytes });
    }

    /// A site's connection to the cloud came or went.
    pub fn signal(&self, core: &Arc<Core>, owner: Owner, site: &SiteId, up: bool) {
        self.tell(core, owner, Happened::Signal(site.clone(), up));
    }

    /// Ends what a site sees and tells the viewer, while its connection still stands.
    pub fn take_down(&self, core: &Core, owner: Owner, site: &SiteId) {
        let (done, told) = channel();
        if let Some(room) = lock(&self.rooms).get(&owner) {
            let _ = room.to.send(Happened::SiteGone(site.clone(), done));
        }
        if told.recv_timeout(PATIENCE).is_ok() {
            core.links.flush(owner, site);
        }
    }

    /// For an account that is locked or gone. The person's session comes back by itself.
    pub fn close(&self, owner: Owner) {
        lock(&self.rooms).remove(&owner);
    }

    /// Serves the person's session until it ends.
    pub fn attach(&self, core: &Arc<Core>, owner: Owner, mut lines: Lines) -> io::Result<()> {
        lines.write(&answer(Ok(Map::new())))?;
        let stream = lines.stream().try_clone()?;
        stream.set_write_timeout(Some(PATIENCE))?;
        let desk = Arc::new(Desk(stream));
        self.tell(core, owner, Happened::Attached(desk.clone()));
        let heard = loop {
            match lines.read() {
                Ok(Some(line)) => match serde_json::from_str(&line) {
                    Ok(said) => self.tell(core, owner, Happened::Said(said)),
                    Err(error) => break Err(error.into()),
                },
                Ok(None) => break Ok(()),
                Err(error) => break Err(error),
            }
        };
        self.tell(core, owner, Happened::Gone(desk));
        heard
    }

    // ---- What the control socket asks for ----

    pub fn set(
        &self,
        core: &Arc<Core>,
        owner: Owner,
        on: Option<bool>,
        silence: Option<Silence>,
    ) -> Result<Map<String, Value>, Refusal> {
        if owner == Owner::Machine {
            return Err(Refusal::new(
                "notOffered",
                "A question needs a person, so only a person's own sign-in shares a screen. Run this without sudo.",
            ));
        }
        let now = silence_of(core, owner);
        if silence.is_some_and(|wanted| now.1 && wanted != now.0) {
            return Err(Refusal::new(
                "managed",
                "This computer's administrator decided what it means when nobody answers.",
            ));
        }
        core.kept.change(|choices| {
            let own = choices.owner(owner);
            own.shares_screen = on.unwrap_or(own.shares_screen);
            own.silence = silence.or(own.silence);
        })?;
        let (done, taken) = channel();
        self.tell(core, owner, Happened::Settings(done));
        // The answer tells how things are with the new settings.
        let _ = taken.recv_timeout(PATIENCE);
        core.changed.raise();
        Ok(with("screenSharing", self.status(core, owner)))
    }

    pub fn stop(&self, core: &Arc<Core>, owner: Owner) -> Result<(), Refusal> {
        self.tell_running(core, owner, Happened::Stop, |told| {
            told.asking || told.session.is_some()
        })
    }

    pub fn revoke_control(&self, core: &Arc<Core>, owner: Owner) -> Result<(), Refusal> {
        self.tell_running(core, owner, Happened::RevokeControl, |told| {
            told.session.as_ref().is_some_and(|shared| shared.control)
        })
    }

    fn tell_running(
        &self,
        core: &Arc<Core>,
        owner: Owner,
        happened: Happened,
        runs: fn(&Told) -> bool,
    ) -> Result<(), Refusal> {
        let there = lock(&self.rooms)
            .get(&owner)
            .is_some_and(|room| runs(&lock(&room.told)));
        if !there {
            return Err(Refusal::new(
                "notShared",
                "Nobody sees or controls your screen now.",
            ));
        }
        self.tell(core, owner, happened);
        Ok(())
    }

    pub fn status(&self, core: &Core, owner: Owner) -> Value {
        let on = core.kept.get().of(owner).shares_screen;
        let (silence, fixed) = silence_of(core, owner);
        let mut status = json!({"on": on, "silence": silence, "silenceFixed": fixed});
        if let Some(room) = lock(&self.rooms).get(&owner) {
            let told = lock(&room.told);
            if let Some(problem) = told.problem.as_ref().filter(|_| on) {
                status["problem"] = problem.clone().into();
            }
            if let Some(shared) = &told.session {
                status["session"] = json!(shared);
            }
        }
        status
    }
}

/// What silence means for this person, and whether an administrator fixed it. Settings that cannot
/// be read could say either, so then nobody is let in by silence.
fn silence_of(core: &Core, owner: Owner) -> (Silence, bool) {
    silence(Managed::read(), core.kept.get().of(owner).silence)
}

fn silence(managed: Result<Managed, Unusable>, own: Option<Silence>) -> (Silence, bool) {
    let Ok(managed) = managed else {
        return (Silence::Refuses, true);
    };
    let refuses = own.map(|silence| silence == Silence::Refuses);
    let setting = managed.flag(Flag::RefuseUnansweredScreenSharing, refuses, false);
    let silence = match setting.value {
        true => Silence::Refuses,
        false => Silence::Allows,
    };
    (silence, setting.enforced)
}

/// Whether someone is connected with Remote Desktop now.
fn remote_desktop_runs() -> bool {
    let asked = || -> io::Result<bool> {
        let mut lines = Lines::from_the_service(UnixStream::connect(REMOTE_DESKTOP)?);
        lines.limit(Some(PATIENCE))?;
        let answer = lines.ask(&json!({"command": "status"}))?;
        let session = answer
            .get("status")
            .and_then(|status| status.get("session"));
        Ok(session.is_some_and(|session| !session.is_null()))
    };
    asked().unwrap_or(false)
}

/// The desk that is attached now, if any.
type Slot = Arc<Mutex<Option<Arc<Desk>>>>;

/// The person, behind their session.
struct AtDesk {
    core: Arc<Core>,
    owner: Owner,
    desk: Slot,
    told: Arc<Mutex<Told>>,
}

impl AtDesk {
    fn window(&self, message: ToWindow) -> bool {
        let desk = lock(&self.desk).clone();
        desk.is_some_and(|desk| desk.order(&Order::Window(message)))
    }
}

impl Person for AtDesk {
    fn ask(&mut self, id: QuestionId, question: &Question, silence: Silence) -> bool {
        let asker = match question {
            Question::View { asker, .. }
            | Question::Extend { asker, .. }
            | Question::Control { asker } => asker,
        };
        let what = match question {
            Question::View { minutes, .. } => format!("to see the screen for {minutes} minutes"),
            Question::Extend { minutes, .. } => format!("to see it for {minutes} minutes more"),
            Question::Control { .. } => "to use the mouse and the keyboard".into(),
        };
        // What a viewer calls itself is quoted, so that it cannot pass for another line.
        log::info!(
            "{}: {:?} at {:?} asks {what}",
            self.owner,
            asker.name,
            asker.site
        );
        let question = question.clone();
        let asked = self.window(ToWindow::Ask {
            id,
            question,
            silence,
        });
        lock(&self.told).asking = asked;
        asked
    }

    fn withdraw(&mut self, id: QuestionId) {
        lock(&self.told).asking = false;
        self.window(ToWindow::Withdraw(id));
    }

    fn tell(&mut self, notice: Notice) {
        let mut told = lock(&self.told);
        match &notice {
            Notice::CannotShare(why) => {
                drop(told);
                let message = format!("Someone wanted to see your screen. {why}");
                self.core
                    .tell(self.owner, "cannotShare", &message, Map::new());
                return;
            }
            Notice::Shared { asker, by } => {
                let since = SystemTime::now().duration_since(UNIX_EPOCH);
                told.session = Some(Shared {
                    asker: asker.name.clone(),
                    site: asker.site.clone(),
                    control: false,
                    allowed_by: *by,
                    since: since.unwrap_or_default().as_secs(),
                });
            }
            Notice::Controlled { .. } | Notice::ControlEnded => {
                if let Some(shared) = &mut told.session {
                    shared.control = matches!(notice, Notice::Controlled { .. });
                }
            }
            Notice::Ended => told.session = None,
        }
        drop(told);
        if let Notice::Shared { asker, by } | Notice::Controlled { asker, by } = &notice {
            let what = match &notice {
                Notice::Shared { .. } => "sees the screen",
                _ => "may use the mouse and the keyboard",
            };
            let by = match by {
                By::Person => "the person allowed it",
                By::Countdown => "nobody answered the countdown",
            };
            log::info!(
                "{}: {:?} at {:?} {what}: {by}",
                self.owner,
                asker.name,
                asker.site
            );
        }
        self.window(ToWindow::Tell(notice));
        self.core.changed.raise();
    }
}

/// This computer's clocks.
struct Clocks {
    platform: Arc<dyn Platform>,
    /// On Linux this stands still in sleep, as the countdown wants it.
    began: Instant,
}

impl Clock for Clocks {
    fn awake(&self) -> Duration {
        self.began.elapsed()
    }

    fn uptime(&self) -> Duration {
        self.platform.uptime()
    }

    fn wall_ms(&self) -> i64 {
        self.platform.wall_ms()
    }
}

struct Work {
    core: Arc<Core>,
    owner: Owner,
    told: Arc<Mutex<Told>>,
    desk: Slot,
    /// What the desk said about itself: `None` before it did.
    checked: Option<Option<String>>,
    /// When it was asked.
    asked: Option<Instant>,
    on: bool,
    sites: BTreeSet<SiteId>,
    offered: Option<bool>,
    share: Share,
}

impl Work {
    fn new(core: Arc<Core>, owner: Owner, told: Arc<Mutex<Told>>) -> Self {
        let desk = Slot::default();
        let person = AtDesk {
            core: core.clone(),
            owner,
            desk: desk.clone(),
            told: told.clone(),
        };
        let platform = core.platform();
        let host = Host {
            user: user_name(owner),
            name: platform.device().0,
        };
        let clocks = Clocks {
            platform,
            began: Instant::now(),
        };
        Self {
            core,
            owner,
            told,
            desk,
            checked: None,
            asked: None,
            on: false,
            sites: BTreeSet::new(),
            offered: None,
            share: Share::new(Box::new(clocks), Box::new(person), host),
        }
    }

    fn run(mut self, from: &Receiver<Happened>) {
        self.follow();
        loop {
            let due = self.share.next_due().unwrap_or(LONG).min(LONG);
            let mut done = None;
            match from.recv_timeout(due) {
                Ok(Happened::SiteGone(site, told)) => {
                    self.forget(&site);
                    done = Some(told);
                }
                Ok(happened) => self.hear(happened),
                Err(RecvTimeoutError::Timeout) => self.share.run_due(),
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.carry_out();
            if let Some(done) = done {
                let _ = done.send(());
            }
        }
        for site in std::mem::take(&mut self.sites) {
            self.share.remove_site(&site.0);
        }
        self.carry_out();
        if let Some(desk) = lock(&self.desk).take() {
            let _ = desk.0.shutdown(Shutdown::Both);
        }
    }

    fn hear(&mut self, happened: Happened) {
        match happened {
            Happened::Message { from, bytes } => {
                let (site, address) = from;
                if self.share.viewer().is_none() {
                    // An administrator may have changed the file since.
                    self.share.set_silence(silence_of(&self.core, self.owner).0);
                    self.share.set_able(self.able());
                    // What was missing may be there by the next request.
                    if self.asked.is_some_and(|at| at.elapsed() >= CHECK_AGAIN) {
                        self.check();
                    }
                }
                self.share
                    .receive(&site.0, &address.peer, &address.request, &bytes);
            }
            Happened::Signal(site, up) => {
                self.follow();
                self.share.signal(&site.0, up);
            }
            Happened::Attached(desk) => {
                let before = lock(&self.desk).replace(desk);
                if let Some(before) = before {
                    let _ = before.0.shutdown(Shutdown::Both);
                    self.desk_left();
                }
                self.checked = None;
                self.check();
                self.follow();
            }
            Happened::Gone(desk) => {
                let mut slot = lock(&self.desk);
                if !slot.as_ref().is_some_and(|now| Arc::ptr_eq(now, &desk)) {
                    return;
                }
                *slot = None;
                drop(slot);
                self.checked = None;
                self.desk_left();
                self.follow();
            }
            Happened::Said(Said::Able(problem)) => {
                self.checked = Some(problem);
                self.follow();
            }
            Happened::Said(Said::Window(window)) => match window {
                FromWindow::Shown(id) => self.share.shown(id),
                FromWindow::Answer(id, reply) => self.share.answer(id, reply),
                FromWindow::Stop => self.share.stop(),
                FromWindow::RevokeControl => self.share.revoke_control(),
            },
            Happened::Said(Said::Media(media)) => self.share.media(media),
            Happened::Said(Said::Address(address)) => {
                if let (Some(viewer), Ok(address)) =
                    (self.share.viewer(), address.parse::<IpAddr>())
                {
                    let (owner, peer) = (self.owner, &viewer.peer);
                    log::info!("{owner}: the viewer {peer:?} is connected from {address}");
                }
            }
            Happened::Settings(done) => {
                self.follow();
                self.check();
                let _ = done.send(());
            }
            Happened::Stop => self.share.stop(),
            Happened::RevokeControl => self.share.revoke_control(),
            Happened::SiteGone(..) => {}
        }
    }

    /// The window and the picture went with it, whatever they were doing.
    fn desk_left(&mut self) {
        self.share.set_able(Able::No(NOBODY.into()));
        self.share.media(Media::Unavailable);
    }

    /// Asks the desk whether it can, when that matters.
    fn check(&mut self) {
        if self.on
            && self.checked.as_ref().is_none_or(Option::is_some)
            && let Some(desk) = lock(&self.desk).clone()
        {
            desk.order(&Order::Check);
            self.asked = Some(Instant::now());
        }
    }

    /// Takes over the settings, the sites and what the desk can do.
    fn follow(&mut self) {
        let was = self.on;
        self.on = self.core.kept.get().of(self.owner).shares_screen;
        let account = self.core.accounts.get(ourselves(self.owner), self.owner);
        let mut sites = BTreeSet::new();
        if let (true, Ok(account)) = (self.on, &account) {
            for site in account.status() {
                if site.kind == Kind::Organization
                    && site.ended.is_none()
                    && let Ok(device) = account.device_id(&site.site)
                {
                    self.share.set_site(&site.site.0, &site.name, &device);
                    sites.insert(site.site);
                }
            }
        }
        if was && !self.on {
            self.share.stop();
        }
        for gone in self.sites.difference(&sites) {
            self.share.remove_site(&gone.0);
        }
        self.sites = sites;
        self.share.set_silence(silence_of(&self.core, self.owner).0);
        lock(&self.told).problem = self.problem();
        self.core.changed.raise();
        if let Ok(account) = &account {
            self.offer(account);
        }
    }

    /// Tells the sites whether this computer can share its screen. They hear of a change only every
    /// four hours, so that nobody is at the desktop for a while is none.
    fn offer(&mut self, account: &Account) {
        let can = self.checked.as_ref().map(Option::is_none);
        let offered = if self.on { can } else { Some(false) };
        let Some(offers) = offered.filter(|_| offered != self.offered) else {
            return;
        };
        let what = match offers {
            true => vec!["screenshare".to_owned()],
            false => Vec::new(),
        };
        let kept = account.set_capabilities(what);
        if kept.is_ok() {
            self.offered = offered;
        }
        self.core.report(kept, "keeping what this computer offers");
        self.core.nudge(self.owner);
    }

    fn problem(&self) -> Option<String> {
        if lock(&self.desk).is_none() {
            return Some(NOBODY.into());
        }
        if self.sites.is_empty() {
            return Some(NO_ORGANIZATION.into());
        }
        match &self.checked {
            None => Some(NOT_KNOWN_YET.into()),
            Some(problem) => problem.clone(),
        }
    }

    fn able(&self) -> Able {
        match self.problem() {
            Some(problem) => Able::No(problem),
            None if remote_desktop_runs() => Able::Busy,
            None => Able::Yes,
        }
    }

    fn forget(&mut self, site: &SiteId) {
        self.sites.remove(site);
        self.share.remove_site(&site.0);
    }

    fn carry_out(&mut self) {
        for action in self.share.take_actions() {
            let order = match action {
                Action::Send { to, message } => {
                    if message.contains("\"accepted\":false") {
                        log::info!("{}: refused {to:?}: {message}", self.owner);
                    }
                    let address = Address {
                        peer: to.peer,
                        request: to.request,
                    };
                    let links = &self.core.links;
                    links.publish(self.owner, &SiteId(to.site), address, message);
                    continue;
                }
                Action::Record(record) => {
                    log::info!("{}: screen sharing: {}", self.owner, json!(record));
                    continue;
                }
                Action::Start { .. } => Order::Start,
                Action::Offer => {
                    let site = self.share.viewer().map(|viewer| viewer.site.clone());
                    let site = SiteId(site.unwrap_or_default());
                    Order::Offer(self.core.links.ice_servers(self.owner, &site))
                }
                Action::Answer(sdp) => Order::Answer(sdp),
                Action::Candidate(candidate) => Order::Candidate(candidate),
                Action::Input(input) => Order::Input(input),
                Action::PageInput(input) => Order::PageInput(input),
                Action::ReleaseAll => Order::ReleaseAll,
                Action::Stop => Order::Stop,
            };
            let desk = lock(&self.desk).clone();
            if let Some(desk) = desk {
                desk.order(&order);
            }
        }
    }
}

fn user_name(owner: Owner) -> String {
    let Owner::User(uid) = owner else {
        return String::new();
    };
    let user = nix::unistd::User::from_uid(uid.into()).ok().flatten();
    user.map_or_else(|| uid.to_string(), |user| user.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_that_cannot_be_read_let_nobody_in_by_silence() {
        let own = Some(Silence::Allows);
        assert_eq!(
            silence(Err(Unusable::Unreadable), own),
            (Silence::Refuses, true)
        );
        assert_eq!(
            silence(Ok(Managed::default()), own),
            (Silence::Allows, false)
        );
        assert_eq!(
            silence(Ok(Managed::default()), None),
            (Silence::Allows, false)
        );
    }
}
