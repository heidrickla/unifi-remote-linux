//! One VPN for the machine: connecting, watching, coming back, ending.
//!
//! Until the first answer from the server no traffic is sent into the tunnel, so a VPN that does not
//! work costs nobody the connection. From then on the traffic is held: when the tunnel stops
//! working it waits, and nothing goes around it, until the tunnel is back or somebody ends it.

use crate::{
    dns::Dns,
    kernel::Peer,
    plan::{Traffic, Tunnel},
    reason::Reason,
    session::{self, Proof, SIGN_IN, Session},
    system::System,
};
use account::{Account, Caller, Credential, Kind, Link as AccountLink, Owner, SiteId, VpnAccess};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    net::SocketAddr,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

/// How often a running tunnel is looked at.
const TICK: Duration = Duration::from_secs(5);
/// How often a handshake is looked for while one is due.
const SOON: Duration = Duration::from_millis(250);
/// The server has this long to answer.
const ANSWER: Duration = Duration::from_secs(15);
/// WireGuard makes a new handshake every two minutes while anything is sent, and our keepalive
/// always is. An older one means that the server is gone.
const STALE: Duration = Duration::from_secs(180);
const FIRST_DELAY: Duration = Duration::from_secs(5);
const LAST_DELAY: Duration = Duration::from_secs(300);
/// After this long a connection counts as good, and the next outage starts with a short delay.
const PROVEN: Duration = Duration::from_secs(60);
const ASK_GATEWAY: Duration = Duration::from_secs(10);
/// More than this between the two clocks means that the machine slept.
const SLEPT: Duration = Duration::from_secs(3);

/// What to connect. The service can keep it to connect again at the next start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub site: SiteId,
    /// The `id` of the VPN in the credential.
    pub vpn: String,
    /// `None` for what the administrator set.
    #[serde(default)]
    pub traffic: Option<Traffic>,
    /// 1280 to 1420; `None` for 1280.
    #[serde(default)]
    pub mtu: Option<u32>,
    /// Nobody is there: never ask for a sign-in, wait for the network, and keep trying.
    #[serde(default)]
    pub unattended: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Off,
    /// A browser has to come back with a link.
    SignIn,
    Connecting,
    Connected,
    /// It was connected. Traffic for the VPN is held back and does not go around it.
    Reconnecting,
}

/// What may be shown to the owner. No secrets.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Status {
    pub phase: Phase,
    /// Why it is not connected, as a fixed name.
    pub reason: Option<&'static str>,
    /// The same and everything else worth knowing, in sentences.
    pub message: String,
    pub owner: Option<String>,
    pub site: Option<SiteId>,
    pub vpn: Option<String>,
    pub name: String,
    pub server: Option<SocketAddr>,
    pub addresses: Vec<std::net::IpAddr>,
    pub all_traffic: bool,
    pub dns: Dns,
    /// Bytes since the last reconnection.
    pub received: u64,
    pub sent: u64,
    /// Seconds since the server was last heard from for certain.
    pub handshake_age: Option<u64>,
    /// Seconds since 1970, with MFA.
    pub session_ends_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// The phase or the reason is another one.
    Changed { status: Box<Status> },
    /// Open this address in the owner's browser, or print it. The link it comes back with goes to
    /// [`Vpn::answer`].
    SignIn { owner: String, url: String },
    /// Offer [`Vpn::renew`]. Seconds since 1970.
    SessionEndsSoon { owner: String, ends_at: i64 },
}

pub struct Vpn {
    system: Arc<dyn System>,
    /// One step at a time. Requests run while only this is locked.
    working: Mutex<()>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    link: Option<Link>,
    /// Tells one connection from the next, for answers that come late.
    turn: u64,
    /// Why there is no connection.
    ended: Option<Reason>,
    events: VecDeque<Event>,
    told: (Phase, Option<Reason>, Dns),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// The hub has to say whether the session still counts.
    Session,
    /// Somebody has to sign in.
    Browser,
    Start,
    /// A handshake is due until then.
    Trying(Duration),
    /// The next try is at that time.
    Pause(Duration),
    Up,
}

/// A sign-in that waits for its link.
#[derive(Clone)]
struct Waiting {
    renew: Option<String>,
    until: Duration,
}

struct Link {
    account: Arc<Account>,
    owner: Owner,
    request: Request,
    person: String,
    credential: Arc<Credential>,
    access: VpnAccess,
    tunnel: Tunnel,
    session: Option<Session>,
    waiting: Option<Waiting>,
    warned: bool,
    stage: Stage,
    next: Duration,
    /// Traffic goes into the tunnel, whether it works or not.
    held: bool,
    trouble: Option<Reason>,
    servers: Vec<SocketAddr>,
    /// How many of them were tried in this round.
    tried: usize,
    server: Option<SocketAddr>,
    /// The last one that answered, which is tried first.
    good: Option<SocketAddr>,
    delay: Duration,
    up_since: Duration,
    network: Vec<String>,
    slept: Duration,
    peer: Peer,
    handshake_seen: Duration,
    /// The last handshake before a pause, which is no answer to what comes after.
    old: Option<(i64, i64)>,
    gateway: Gateway,
    dns: Dns,
}

/// The second sign of life. It counts only after it was good once, since not every gateway answers,
/// and one that is silent on a working tunnel must not cause reconnections without end.
#[derive(Default)]
struct Gateway {
    next: Duration,
    good: bool,
    failed: u8,
}

/// Something that takes time and is done without the lock.
enum Job {
    Check(Session),
    SignIn,
    Resolve(Box<Tunnel>, bool),
    AskGateway(std::net::IpAddr),
}

enum Done {
    Checked(Result<Option<Session>, Reason>),
    SignIn(Result<String, Reason>),
    Resolved(Vec<SocketAddr>),
    Gateway(bool),
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn find(credential: &Credential, vpn: &str) -> Result<VpnAccess, Reason> {
    let mut all = credential.services().vpn.into_iter();
    let access = all.find(|access| access.server.id == vpn);
    let access = access.ok_or(Reason::NotOffered)?;
    let says = |code: &str| access.server.exceptions.iter().any(|known| known == code);
    if access.server.deleted || says("CODE_IDENTITY_VPN_DELETED") {
        Err(Reason::Deleted)
    } else if !access.server.enable || says("CODE_IDENTITY_VPN_PAUSED") {
        Err(Reason::Paused)
    } else if says("CODE_VPN_IP_RUN_OUT") {
        Err(Reason::AddressesUsedUp)
    } else {
        Ok(access)
    }
}

impl Vpn {
    /// Removes what an earlier run left behind first.
    pub fn new(system: Arc<dyn System>) -> Result<Self, Reason> {
        system.remove()?;
        Ok(Self {
            system,
            working: Mutex::default(),
            state: Mutex::default(),
        })
    }

    /// Starts connecting; [`Vpn::run_due`] does the work. Whoever has a VPN running keeps it: the
    /// same owner replaces it, others are refused.
    pub fn connect(
        &self,
        account: &Arc<Account>,
        owner: Owner,
        request: Request,
    ) -> Result<(), Reason> {
        if lock(&self.state)
            .link
            .as_ref()
            .is_some_and(|l| l.owner != owner)
        {
            return Err(Reason::InUse);
        }
        let credential = account.credential_to_connect(&request.site)?;
        let access = find(&credential, &request.vpn)?;
        if !access.usable() {
            return Err(Reason::NotRunning);
        }
        let session = if access.mfa {
            session::stored(account, &request.site)?
        } else {
            None
        };
        if access.mfa && session.is_none() && request.unattended {
            return Err(unattended(owner));
        }
        let tunnel = tunnel(&credential, &access, &request, session.as_ref())?;
        let now = self.system.uptime();
        let mut state = lock(&self.state);
        if state.link.as_ref().is_some_and(|link| link.owner != owner) {
            return Err(Reason::InUse);
        }
        self.end(&mut state, Reason::Disconnected);
        state.ended = None;
        state.link = Some(Link {
            account: account.clone(),
            owner,
            person: credential.user.user_id.clone(),
            stage: first_stage(&access, session.as_ref()),
            credential,
            access,
            tunnel,
            session,
            waiting: None,
            warned: false,
            request,
            next: now,
            held: false,
            trouble: None,
            servers: Vec::new(),
            tried: 0,
            server: None,
            good: None,
            delay: FIRST_DELAY,
            up_since: now,
            network: self.system.network(),
            slept: self.slept(),
            peer: Peer::default(),
            handshake_seen: now,
            old: None,
            gateway: Gateway::default(),
            dns: Dns::Off,
        });
        self.tell(&mut state);
        Ok(())
    }

    /// Ends the connection and removes everything of it. For its owner or an administrator.
    pub fn disconnect(&self, caller: Caller) -> Result<(), Reason> {
        let mut state = lock(&self.state);
        let Some(link) = &state.link else {
            return Err(Reason::NotConnected);
        };
        allowed(caller, link.owner)?;
        self.end(&mut state, Reason::Disconnected);
        self.tell(&mut state);
        Ok(())
    }

    /// Begins another sign-in, to go on with a session that ends soon. The tunnel stays up.
    pub fn renew(&self, caller: Caller) -> Result<(), Reason> {
        let (job, turn) = {
            let state = lock(&self.state);
            let link = state.link.as_ref().ok_or(Reason::NotConnected)?;
            allowed(caller, link.owner)?;
            link.session.as_ref().ok_or(Reason::NoSession)?;
            (
                (link.account.clone(), link.request.site.clone()),
                state.turn,
            )
        };
        let url = job.0.vpn_sign_in_address(&job.1)?;
        let mut state = lock(&self.state);
        if state.turn != turn {
            return Err(Reason::NotConnected);
        }
        self.wait_for_link(&mut state, url);
        Ok(())
    }

    /// Takes the link a browser came back with. After an error the sign-in still waits.
    pub fn answer(&self, caller: Caller, text: &str) -> Result<(), Reason> {
        let Ok(AccountLink::VpnSession { hub, id, code }) = AccountLink::parse(text) else {
            return Err(Reason::NotAVpnLink);
        };
        let now = self.system.uptime();
        let (account, site, renew, turn) = {
            let state = lock(&self.state);
            let link = state.link.as_ref().ok_or(Reason::NoSignInWaiting)?;
            allowed(caller, link.owner)?;
            let waiting = link.waiting.as_ref().filter(|waiting| waiting.until > now);
            let waiting = waiting.ok_or(Reason::NoSignInWaiting)?;
            let site = link.request.site.clone();
            (
                link.account.clone(),
                site,
                waiting.renew.clone(),
                state.turn,
            )
        };
        if !account.is_hub_of(&site, &hub)? {
            return Err(Reason::OtherHub);
        }
        let session = session::open(&account, &site, renew.as_deref(), &Proof { id, code })?;
        session::store(&account, &site, Some(&session))?;
        let mut state = lock(&self.state);
        let same = state.turn == turn;
        let link = state.link.as_mut().filter(|_| same);
        let link = link.ok_or(Reason::NoSignInWaiting)?;
        link.waiting = None;
        link.warned = false;
        let new = tunnel(
            &link.credential,
            &link.access,
            &link.request,
            Some(&session),
        )?;
        link.session = Some(session);
        if link.stage == Stage::Browser || new != link.tunnel {
            link.tunnel = new;
            link.start_over(Stage::Start, self.system.uptime());
        }
        self.tell(&mut state);
        Ok(())
    }

    pub fn status(&self) -> Status {
        lock(&self.state).status(self.system.uptime())
    }

    /// Why there is no connection. `None` while there is one, or was none yet.
    pub fn ended(&self) -> Option<Reason> {
        lock(&self.state).ended.clone()
    }

    /// What happened since the last call.
    pub fn take_events(&self) -> Vec<Event> {
        lock(&self.state).events.drain(..).collect()
    }

    /// When [`Vpn::run_due`] has something to do again, `None` while nothing is connected.
    pub fn next_due(&self) -> Option<Duration> {
        let now = self.system.uptime();
        let state = lock(&self.state);
        Some(state.link.as_ref()?.next.saturating_sub(now))
    }

    /// Something about the network changed: look at once, not only when it is time.
    pub fn network_changed(&self) {
        if let Some(link) = &mut lock(&self.state).link {
            link.next = link.next.min(self.system.uptime());
        }
    }

    /// Does what is due. It can take as long as the servers take; other calls work meanwhile.
    pub fn run_due(&self) {
        let _one = lock(&self.working);
        // Bounded, so that no mistake here can keep a processor busy.
        for _ in 0..8 {
            let due = self.next_due().is_some_and(|left| left.is_zero());
            if !due {
                break;
            }
            self.step();
        }
    }

    fn slept(&self) -> Duration {
        self.system.uptime().saturating_sub(self.system.awake())
    }

    fn step(&self) {
        let now = self.system.uptime();
        let (job, account, site, turn) = {
            let mut state = lock(&self.state);
            let job = match state.link.as_mut().map(|link| self.advance(link, now)) {
                Some(Ok(job)) => job,
                Some(Err(reason)) => {
                    self.end(&mut state, reason);
                    None
                }
                None => return,
            };
            self.warn(&mut state);
            self.tell(&mut state);
            let (Some(job), Some(link)) = (job, &state.link) else {
                return;
            };
            let site = link.request.site.clone();
            (job, link.account.clone(), site, state.turn)
        };
        let done = match job {
            Job::Check(session) => Done::Checked(session::check(&account, &site, &session)),
            Job::SignIn => Done::SignIn(account.vpn_sign_in_address(&site).map_err(Reason::from)),
            Job::Resolve(tunnel, held) => Done::Resolved(self.system.resolve(&tunnel, held)),
            Job::AskGateway(gateway) => Done::Gateway(self.system.ask_gateway(gateway)),
        };
        let mut state = lock(&self.state);
        if state.turn != turn {
            return;
        }
        if let Done::SignIn(Ok(url)) = done {
            self.wait_for_link(&mut state, url);
        } else if let Some(link) = &mut state.link
            && let Err(reason) = self.settle(link, done, self.system.uptime())
        {
            self.end(&mut state, reason);
        }
        self.tell(&mut state);
    }

    /// The next move of a connection. An error ends it.
    fn advance(&self, link: &mut Link, now: Duration) -> Result<Option<Job>, Reason> {
        self.look_at_credential(link, now)?;
        self.look_at_session(link, now)?;
        if let Some(session) = &link.session
            && link.stage != Stage::Browser
            && session.left(self.system.wall()) <= 0
        {
            session::store(&link.account, &link.request.site, None)?;
            return Err(Reason::SessionEnded);
        }
        if link.waiting.as_ref().is_some_and(|w| w.until <= now) {
            link.waiting = None;
            if link.stage == Stage::Browser {
                return Err(Reason::SignInTimedOut);
            }
        }
        let network = self.system.network();
        let slept = self.slept();
        let moved = network != link.network || slept > link.slept + SLEPT;
        link.network = network;
        link.slept = slept;
        if moved && !matches!(link.stage, Stage::Browser | Stage::Session) {
            // Another network, or hours later: whatever was waited for, now is the time to try.
            link.delay = FIRST_DELAY;
            link.start_over(link.again(), now);
        }
        if link.held && link.stage != Stage::Start {
            self.hold(link);
        }
        match link.stage {
            Stage::Session => match &link.session {
                Some(session) => Ok(Some(Job::Check(session.clone()))),
                None => Err(unattended(link.owner)),
            },
            Stage::Browser if link.waiting.is_some() => {
                link.next = now + TICK;
                Ok(None)
            }
            Stage::Browser if link.request.unattended => Err(unattended(link.owner)),
            Stage::Browser => Ok(Some(Job::SignIn)),
            Stage::Start if link.network.is_empty() => {
                // Nothing is counted while the machine itself has no network.
                link.trouble = Some(Reason::NoNetwork);
                link.next = now + TICK / 2;
                Ok(None)
            }
            Stage::Start if link.tried == 0 => {
                Ok(Some(Job::Resolve(Box::new(link.tunnel.clone()), link.held)))
            }
            Stage::Start => self.start(link, now).map(|()| None),
            Stage::Trying(until) => {
                link.next = now + SOON;
                if self.answered(link, now)? {
                    self.up(link, now)
                        .or_else(|error| self.failed(link, error, now))?;
                } else if now >= until {
                    self.failed(link, Reason::NoAnswer, now)?;
                }
                Ok(None)
            }
            Stage::Pause(until) => {
                link.next = until.min(now + TICK);
                if self.answered(link, now)? {
                    self.up(link, now)
                        .or_else(|error| self.failed(link, error, now))?;
                } else if now >= until {
                    let trouble = link.trouble.take();
                    link.start_over(link.again(), now);
                    link.trouble = trouble;
                }
                Ok(None)
            }
            Stage::Up => self.watch(link, now),
        }
    }

    fn settle(&self, link: &mut Link, done: Done, now: Duration) -> Result<(), Reason> {
        match done {
            Done::Checked(Ok(Some(session))) => {
                let site = &link.request.site;
                session::store(&link.account, site, Some(&session))?;
                let over = session.needs_renewal(self.system.wall());
                link.tunnel = tunnel(
                    &link.credential,
                    &link.access,
                    &link.request,
                    Some(&session),
                )?;
                link.session = Some(session);
                // A running tunnel comes back without a question; the warning asks for it.
                link.stage = if over && !link.held && !link.request.unattended {
                    Stage::Browser
                } else {
                    Stage::Start
                };
                link.next = now;
            }
            Done::Checked(Ok(None)) => {
                session::store(&link.account, &link.request.site, None)?;
                if link.held {
                    return Err(Reason::SessionEnded);
                }
                link.session = None;
                link.stage = Stage::Browser;
                link.next = now;
            }
            Done::Checked(Err(reason)) => self.failed(link, reason, now)?,
            Done::SignIn(Err(reason)) => return Err(reason),
            Done::SignIn(Ok(_)) => {}
            Done::Resolved(mut found) => {
                found.sort_by_key(|server| Some(*server) != link.good);
                // An old address is better than none.
                if !found.is_empty() {
                    link.servers = found;
                }
                if link.servers.is_empty() {
                    let host = link.tunnel.host.clone();
                    self.failed(link, Reason::ServerUnknown(host), now)?;
                } else {
                    self.start(link, now)?;
                }
            }
            Done::Gateway(true) => {
                link.gateway.good = true;
                link.gateway.failed = 0;
            }
            Done::Gateway(false) if link.gateway.good => {
                link.gateway.failed += 1;
                if link.gateway.failed >= 2 {
                    self.outage(link, now);
                }
            }
            Done::Gateway(false) => {}
        }
        Ok(())
    }

    /// Tries the next of the server's addresses.
    fn start(&self, link: &mut Link, now: Duration) -> Result<(), Reason> {
        let Some(server) = link.servers.get(link.tried).copied() else {
            return self.failed(link, Reason::NoAnswer, now);
        };
        link.tried += 1;
        link.server = Some(server);
        link.peer = Peer::default();
        link.old = None;
        if let Err(reason) = self.system.configure(&link.tunnel, server) {
            // These do not get better by waiting.
            return match reason {
                Reason::NoWireguard | Reason::NotRoot | Reason::NameTaken => Err(reason),
                other => self.failed(link, other, now),
            };
        }
        if link.held {
            self.hold(link);
        }
        link.stage = Stage::Trying(now + ANSWER);
        link.next = now + SOON;
        Ok(())
    }

    /// Whether the server has answered since the last start.
    fn answered(&self, link: &mut Link, now: Duration) -> Result<bool, Reason> {
        let peer = match self.system.peer() {
            Ok(Some(peer)) => peer,
            Err(reason) if !link.held => return Err(reason),
            // Letting go of the traffic because of an error would be a leak.
            Ok(None) | Err(_) => return Ok(false),
        };
        if peer.handshake.is_some() && peer.handshake != link.peer.handshake {
            link.handshake_seen = now;
        }
        link.peer = peer;
        Ok(peer.handshake.is_some() && peer.handshake != link.old)
    }

    fn up(&self, link: &mut Link, now: Duration) -> Result<(), Reason> {
        let server = link.server.ok_or(Reason::NoAnswer)?;
        link.dns = self.system.hold(&link.tunnel, server)?;
        link.held = true;
        link.good = link.server;
        link.trouble = None;
        link.old = None;
        link.stage = Stage::Up;
        link.up_since = now;
        link.next = now + TICK;
        link.gateway = Gateway {
            next: now + TICK,
            ..Gateway::default()
        };
        Ok(())
    }

    /// Puts back what others removed, and lets new servers on this machine answer.
    fn hold(&self, link: &mut Link) {
        let Some(server) = link.server else { return };
        match self.system.hold(&link.tunnel, server) {
            Ok(dns) => link.dns = dns,
            Err(reason) => log::warn!("the VPN's routes could not be checked: {reason}"),
        }
    }

    fn watch(&self, link: &mut Link, now: Duration) -> Result<Option<Job>, Reason> {
        link.next = now + TICK;
        let answered = self.answered(link, now)?;
        if !answered || now.saturating_sub(link.handshake_seen) > STALE {
            self.outage(link, now);
            return Ok(None);
        }
        if link.tunnel.ask_gateway
            && let Some(gateway) = link.tunnel.gateway
            && link.gateway.next <= now
        {
            link.gateway.next = now + ASK_GATEWAY;
            return Ok(Some(Job::AskGateway(gateway)));
        }
        Ok(None)
    }

    /// A tunnel that worked stopped. The first try is at once, unless this happens again and again.
    fn outage(&self, link: &mut Link, now: Duration) {
        if now.saturating_sub(link.up_since) >= PROVEN {
            link.delay = FIRST_DELAY;
            link.start_over(link.again(), now);
        } else {
            link.pause(now);
        }
        link.trouble = Some(Reason::Outage);
    }

    /// One try did not work. Another address comes next, then a pause, or the end when a person
    /// waits for an answer and nothing depends on the tunnel yet.
    fn failed(&self, link: &mut Link, reason: Reason, now: Duration) -> Result<(), Reason> {
        if reason == Reason::NoAnswer && link.tried < link.servers.len() {
            link.stage = Stage::Start;
            link.next = now;
            return Ok(());
        }
        if !link.held && !link.request.unattended {
            return Err(reason);
        }
        link.trouble = Some(if link.held { Reason::Outage } else { reason });
        link.pause(now);
        Ok(())
    }

    /// Follows the credential, which the account library keeps current.
    fn look_at_credential(&self, link: &mut Link, now: Duration) -> Result<(), Reason> {
        let credential = link.account.credential(&link.request.site)?;
        if Arc::ptr_eq(&credential, &link.credential) {
            return Ok(());
        }
        if credential.user.user_id != link.person {
            return Err(Reason::OtherPerson);
        }
        let access = find(&credential, &link.request.vpn)?;
        if access.mfa && link.session.is_none() && link.stage != Stage::Browser {
            return Err(unattended(link.owner));
        }
        if !access.mfa && link.access.mfa {
            session::store(&link.account, &link.request.site, None)?;
            link.session = None;
            link.waiting = None;
        }
        let new = tunnel(&credential, &access, &link.request, link.session.as_ref())?;
        let other = new != link.tunnel;
        let signs_in = link.stage == Stage::Browser && access.mfa;
        link.credential = credential;
        link.access = access;
        if other {
            if (&new.host, new.port) != (&link.tunnel.host, link.tunnel.port) {
                link.servers.clear();
            }
            link.tunnel = new;
        }
        if !signs_in && (other || link.stage == Stage::Browser) {
            link.start_over(link.again(), now);
        }
        Ok(())
    }

    /// The sessions of a site are shared by its VPNs: with split VPN another tunnel can have renewed
    /// this one.
    fn look_at_session(&self, link: &mut Link, now: Duration) -> Result<(), Reason> {
        if !link.access.mfa || link.session.is_none() || link.stage == Stage::Browser {
            return Ok(());
        }
        let stored = session::stored(&link.account, &link.request.site)?;
        if stored.is_none() || stored == link.session {
            return Ok(());
        }
        link.session = stored;
        link.warned = false;
        let session = link.session.as_ref();
        let new = tunnel(&link.credential, &link.access, &link.request, session)?;
        if new != link.tunnel {
            link.tunnel = new;
            link.start_over(Stage::Start, now);
        }
        Ok(())
    }

    /// Says once that the session ends soon.
    fn warn(&self, state: &mut State) {
        let wall = self.system.wall();
        let Some(link) = &mut state.link else { return };
        let (Some(session), Stage::Up) = (&link.session, link.stage) else {
            return;
        };
        if !link.warned && session.needs_renewal(wall) {
            link.warned = true;
            let event = Event::SessionEndsSoon {
                owner: link.owner.to_string(),
                ends_at: session.ends_at,
            };
            state.events.push_back(event);
        }
    }

    fn wait_for_link(&self, state: &mut State, url: String) {
        let now = self.system.uptime();
        let Some(link) = &mut state.link else { return };
        link.waiting = Some(Waiting {
            renew: link.session.as_ref().map(|session| session.id.clone()),
            until: now + SIGN_IN,
        });
        let owner = link.owner.to_string();
        state.events.push_back(Event::SignIn { owner, url });
    }

    fn end(&self, state: &mut State, reason: Reason) {
        state.turn += 1;
        if state.link.take().is_some() {
            if let Err(error) = self.system.remove() {
                log::error!("not everything of the VPN could be removed: {error}");
            }
            state.ended = Some(reason);
        }
    }

    /// Queues an event when something changed that a person would notice.
    fn tell(&self, state: &mut State) {
        let now = (state.phase(), state.reason().cloned(), state.dns());
        if now != state.told {
            state.told = now;
            let status = Box::new(state.status(self.system.uptime()));
            state.events.push_back(Event::Changed { status });
        }
    }
}

impl Drop for Vpn {
    fn drop(&mut self) {
        self.end(&mut lock(&self.state), Reason::Disconnected);
    }
}

fn allowed(caller: Caller, owner: Owner) -> Result<(), Reason> {
    let own = owner == Owner::User(caller.uid);
    (own || caller.administrator)
        .then_some(())
        .ok_or(Reason::NotAllowed)
}

/// Without a person nobody can sign in, and on a server there never is one.
fn unattended(owner: Owner) -> Reason {
    match owner {
        Owner::Machine => Reason::MfaUnattended,
        Owner::User(_) => Reason::SignInToConnect,
    }
}

fn first_stage(access: &VpnAccess, session: Option<&Session>) -> Stage {
    match (access.mfa, session) {
        (false, _) => Stage::Start,
        (true, None) => Stage::Browser,
        (true, Some(_)) => Stage::Session,
    }
}

fn tunnel(
    credential: &Credential,
    access: &VpnAccess,
    request: &Request,
    session: Option<&Session>,
) -> Result<Tunnel, Reason> {
    Tunnel::new(
        access,
        credential.kind == Kind::Organization,
        request.traffic.as_ref(),
        request.mtu,
        session.map(|session| &session.preshared),
    )
}

impl Link {
    /// Where a new try begins.
    fn again(&self) -> Stage {
        first_stage(&self.access, self.session.as_ref())
    }

    fn start_over(&mut self, stage: Stage, now: Duration) {
        self.stage = stage;
        self.next = now;
        self.tried = 0;
        self.trouble = None;
    }

    fn pause(&mut self, now: Duration) {
        self.old = self.peer.handshake;
        self.stage = Stage::Pause(now + self.delay);
        self.next = now + self.delay.min(TICK);
        self.delay = (self.delay * 2).min(LAST_DELAY);
    }
}

impl State {
    fn phase(&self) -> Phase {
        match &self.link {
            None => Phase::Off,
            Some(link) => match link.stage {
                Stage::Browser => Phase::SignIn,
                Stage::Up => Phase::Connected,
                _ if link.held => Phase::Reconnecting,
                _ => Phase::Connecting,
            },
        }
    }

    fn reason(&self) -> Option<&Reason> {
        match &self.link {
            None => self.ended.as_ref(),
            Some(link) => link.trouble.as_ref(),
        }
    }

    fn dns(&self) -> Dns {
        self.link.as_ref().map(|link| link.dns).unwrap_or_default()
    }

    fn status(&self, now: Duration) -> Status {
        let mut sentences: Vec<_> = self.reason().iter().map(|r| r.to_string()).collect();
        let mut status = Status {
            phase: self.phase(),
            reason: self.reason().map(Reason::code),
            dns: self.dns(),
            ..Status::default()
        };
        if let Some(link) = &self.link {
            let tunnel = &link.tunnel;
            if link.held {
                if link.stage != Stage::Up {
                    sentences.push(
                        "Until the VPN is back, traffic for it waits and does not go around it. Disconnect to go on without the VPN.".into(),
                    );
                }
                if tunnel.all && !tunnel.has_ipv6() {
                    sentences.push(
                        "The VPN has only IPv4. IPv6 is held back, so sites that have only IPv6 cannot be reached.".into(),
                    );
                }
                sentences.push(link.dns.to_string());
            }
            let splitting = &link.credential.global.services.vpn.splitting;
            if tunnel.all && splitting.as_ref().is_some_and(|split| split.enabled) {
                sentences.push(
                    "Your organization set up split VPN. This connection does not use it, and all traffic goes through the VPN.".into(),
                );
            }
            let server = &link.access.server;
            status = Status {
                owner: Some(link.owner.to_string()),
                site: Some(link.request.site.clone()),
                vpn: Some(link.request.vpn.clone()),
                name: [&server.name, &server.site_name]
                    .into_iter()
                    .find(|name| !name.is_empty())
                    .cloned()
                    .unwrap_or_default(),
                server: link.server,
                addresses: tunnel.addresses.clone(),
                all_traffic: tunnel.all,
                received: link.peer.received,
                sent: link.peer.sent,
                handshake_age: link
                    .peer
                    .handshake
                    .map(|_| now.saturating_sub(link.handshake_seen).as_secs()),
                session_ends_at: link.session.as_ref().map(|session| session.ends_at),
                ..status
            };
        }
        sentences.retain(|sentence| !sentence.is_empty());
        status.message = sentences.join(" ");
        status
    }
}
