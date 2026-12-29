//! One owner's sites: signing in, keeping current, ending. Requests run without holding the state,
//! so status and other sites stay reachable while a server is slow.

use crate::{
    client::{
        Client, CloudPass, ConsoleKeys, Found, HubPass, ImportedByConsole, Proof, Protocol, schema,
    },
    credential::{Credential, Kind},
    crypto::{self, DeviceKey, NotOpened},
    error::{ALREADY_GONE, EXPIRED_BUT_WORKS, Error, Result},
    host::CloudHost,
    http::{Cancel, Method, Peer, Request},
    line::Line,
    link::{self, ConsoleLink, Link, OrganizationLink, Via},
    owner::Owner,
    platform::Platform,
    record::{Device, Ended, Event, KnownPin, Route, SiteId, SiteRecord, SiteStatus},
    secret::Secret,
    store::{MasterKey, Store},
    tls::Pin,
};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    net::Ipv4Addr,
    path::Path,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread,
    time::Duration,
};

const REFRESH: Duration = Duration::from_secs(300);
const GAP: Duration = Duration::from_secs(10);
const LONGEST_GAP: Duration = Duration::from_secs(240);
const SIGN_IN_WAITS: Duration = Duration::from_secs(15 * 60);
const HUB_PAUSE: Duration = Duration::from_secs(15);
const SILENT: Duration = Duration::from_secs(30);
const CAPABILITIES: Duration = Duration::from_secs(4 * 60 * 60);
const CONNECT_WAITS: Duration = Duration::from_millis(1500);
/// Sign-outs the server did not answer: three quick tries, then hourly for as long as it takes.
const SIGN_OUT_SOON: Duration = Duration::from_secs(15);
const SIGN_OUT_LATER: Duration = Duration::from_secs(60 * 60);
const MINUTE_MS: i64 = 60_000;
/// Minutes before the end at which a person is warned.
const WARNINGS: [i64; 2] = [20, 60];
/// The oldest console answer that can be confirmed. An older one counts as it is, as in UniFi's own
/// apps. A Dream Machine Pro Max still sent such an answer in December 2026.
const CONFIRMED_SINCE: (u32, u32) = (2, 1);

const DEVICE: &str = "device";
const PINS: &str = "pins";
const SIGN_OUTS: &str = "sign-outs";

/// How a sign-in begins.
#[derive(Clone, Copy, Debug)]
pub enum Start<'a> {
    /// An invitation, or a browser sign-in coming back.
    Link(&'a str),
    /// An organization's name as typed.
    Organization(&'a str),
    /// A site whose sign-in ended.
    Again(&'a SiteId),
}

/// What the person gives when a [`Step`] asks.
#[derive(Clone, Copy, Debug)]
pub enum Answer<'a> {
    Code(&'a Secret),
    Password {
        username: &'a str,
        password: &'a Secret,
    },
    ReturnLink(&'a Secret),
}

/// What comes next in a sign-in.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Step {
    /// Ask for the four digits.
    Code,
    /// Ask for the directory's user name and password.
    Password {
        organization: String,
    },
    /// Open this address. The browser comes back with a link; without a browser here the person
    /// opens it elsewhere and pastes the link.
    Browser {
        organization: String,
        url: String,
    },
    Done {
        site: SiteId,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Refreshed {
    Updated,
    Unchanged,
    /// The last one was moments ago. The next is planned.
    TooSoon,
    /// One is running already.
    Running,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SignedOut {
    Done,
    /// Removed here. The hub did not answer and is told later.
    HubToldLater,
    /// Removed here. A single console has no way to be told: its administrator removes the device.
    HereOnly,
}

pub struct Account {
    client: Client,
    state: Mutex<State>,
    /// Signalled when a refresh ends.
    refreshed: Condvar,
}

struct State {
    /// `None` once the account was locked.
    store: Option<Store>,
    device: Device,
    sites: BTreeMap<SiteId, Site>,
    /// `None` when they could not be read, which is not the same as having none.
    pins: Option<Vec<KnownPin>>,
    sign_outs: Vec<SignOut>,
    waiting: Option<Waiting>,
    events: VecDeque<Event>,
    /// Addresses that did not answer, and until when they are left alone.
    silent: HashMap<Ipv4Addr, Duration>,
    /// Hubs in trouble, likewise.
    paused: HashMap<CloudHost, Duration>,
    /// Changed certificates the person was told about.
    told: HashSet<String>,
    unreadable: usize,
    counter: u64,
}

struct Site {
    record: SiteRecord,
    credential: Arc<Credential>,
    /// Tells one sign-in from the next for the same site.
    number: u64,
    cancel: Cancel,
    running: bool,
    last: Option<Duration>,
    gap: Duration,
    next: Duration,
    warned: Option<i64>,
    trouble: Option<Error>,
    capabilities_next: Duration,
}

struct SignOut {
    pass: HubPass,
    tries: u32,
    next: Duration,
}

struct Waiting {
    number: u64,
    stage: Option<Stage>,
    since: Duration,
    cancel: Cancel,
}

/// What a sign-in waits for. While a request runs there is none.
#[derive(Clone)]
enum Stage {
    ConsoleCode(Box<ConsoleLink>),
    HubCode { hub: Hub, id: Secret },
    Password(Hub),
    Browser(Hub),
}

#[derive(Clone)]
struct Hub {
    host: CloudHost,
    /// To show.
    name: String,
    /// To find it again.
    organization: Option<String>,
}

enum Next {
    Ask(Stage, Step),
    Done(SiteId),
}

impl State {
    fn store(&self) -> Result<&Store> {
        self.store.as_ref().ok_or(Error::Locked)
    }

    fn site(&mut self, id: &SiteId) -> Result<&mut Site> {
        self.sites.get_mut(id).ok_or(Error::UnknownSite)
    }

    fn number(&mut self) -> u64 {
        self.counter += 1;
        self.counter
    }

    fn save_device(&self) -> Result<()> {
        self.store()?.write(DEVICE, &self.device)
    }

    fn save_sign_outs(&self) -> Result<()> {
        let passes: Vec<_> = self.sign_outs.iter().map(|entry| &entry.pass).collect();
        self.store()?.write(SIGN_OUTS, &passes)
    }

    fn set_pins(&mut self, pins: Vec<KnownPin>) -> Result<()> {
        self.store()?.write(PINS, &pins)?;
        self.pins = Some(pins);
        Ok(())
    }

    fn remember_pin(&mut self, new: KnownPin) -> Result<()> {
        let mut pins = self.pins.clone().ok_or(PINS_UNREADABLE)?;
        let known = pins
            .iter()
            .any(|pin| (pin.address, &pin.console) == (new.address, &new.console));
        if known {
            return Ok(());
        }
        pins.push(new);
        self.set_pins(pins)
    }

    /// Ends a site's sign-in once. The site itself stays.
    fn end(&mut self, id: &SiteId, why: Ended) -> Result<()> {
        let site = self.site(id)?;
        if site.record.ended.is_some() {
            return Ok(());
        }
        site.record.ended = Some(why);
        site.cancel.cancel();
        let record = site.record.clone();
        self.events.push_back(Event::Ended {
            site: id.clone(),
            why,
        });
        self.store()?.write(&Store::site_file(&id.0), &record)
    }
}

const PINS_UNREADABLE: Error = Error::Storage("the known console certificates cannot be read");

impl Account {
    pub(crate) fn open(
        dir: &Path,
        owner: Owner,
        key: &MasterKey,
        platform: Arc<dyn Platform>,
    ) -> Result<Self> {
        let store = Store::open(dir, owner.to_string(), key)?;
        let files = store.sites()?;
        let device = match store.read::<Device>(DEVICE)? {
            Some(device) => device,
            None if files.is_empty() => {
                let device = Device {
                    fingerprint: crypto::hex(&crypto::random::<64>()?),
                    current: None,
                    capabilities: Vec::new(),
                };
                store.write(DEVICE, &device)?;
                device
            }
            None => return Err(Error::Storage("a file is missing")),
        };
        let now = platform.uptime();
        let pins = store.read::<Vec<KnownPin>>(PINS);
        let sign_outs = store.read::<Vec<HubPass>>(SIGN_OUTS)?.unwrap_or_default();
        let mut state = State {
            store: Some(store),
            device,
            sites: BTreeMap::new(),
            pins: None,
            sign_outs: sign_outs
                .into_iter()
                .map(|pass| SignOut {
                    pass,
                    tries: 0,
                    next: now,
                })
                .collect(),
            waiting: None,
            events: VecDeque::new(),
            silent: HashMap::new(),
            paused: HashMap::new(),
            told: HashSet::new(),
            unreadable: 0,
            counter: 0,
        };
        let mut start = now;
        for file in files {
            // One damaged file must not lock the person out of the other sites.
            let record = state.store()?.read::<SiteRecord>(&file).ok().flatten();
            let site = record.and_then(|record| {
                let credential = record.credential().ok()?;
                Some((record, credential))
            });
            let Some((record, credential)) = site else {
                log::warn!("a stored sign-in cannot be read; sign in to that site again");
                state.unreadable += 1;
                continue;
            };
            let number = state.number();
            let mut site = Site::new(record, credential, number, start);
            site.next = start;
            // The first refreshes go out one after the other and stay apart from then on.
            start += GAP;
            state.sites.insert(site.record.id.clone(), site);
        }
        state.pins = match pins {
            Ok(pins) => {
                let mut pins = pins.unwrap_or_default();
                // Left by a sign-in that was cut off between two files.
                pins.retain(|pin| state.sites.contains_key(&pin.site) || state.unreadable > 0);
                Some(pins)
            }
            Err(_) => None,
        };
        Ok(Self {
            client: Client::new(platform)?,
            state: Mutex::new(state),
            refreshed: Condvar::new(),
        })
    }

    /// Stops every request and forgets keys and credentials. The files stay.
    pub(crate) fn stop(&self) {
        let mut state = self.state();
        for site in state.sites.values() {
            site.cancel.cancel();
        }
        if let Some(waiting) = state.waiting.take() {
            waiting.cancel.cancel();
        }
        state.sites.clear();
        state.sign_outs.clear();
        state.store = None;
    }

    /// Nothing is signed in, waits, or could not be read.
    pub(crate) fn is_spent(&self) -> bool {
        let now = self.now();
        let state = self.state();
        let waits = |waiting: &Waiting| now.saturating_sub(waiting.since) <= SIGN_IN_WAITS;
        state.sites.is_empty()
            && state.sign_outs.is_empty()
            && !state.waiting.as_ref().is_some_and(waits)
            && state.unreadable == 0
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> Duration {
        self.client.platform.uptime()
    }

    // ---- What there is ----

    pub fn status(&self) -> Vec<SiteStatus> {
        let state = self.state();
        let current = state.device.current.as_ref();
        let status = |site: &Site| {
            let user = &site.credential.user;
            let record = &site.record;
            SiteStatus {
                site: record.id.clone(),
                name: site.credential.name().to_owned(),
                kind: record.kind(),
                current: current == Some(&record.id),
                person: [&user.name, &user.username]
                    .into_iter()
                    .find(|name| !name.is_empty())
                    .cloned()
                    .unwrap_or_default(),
                email: user.user_email.clone(),
                ended: record.ended,
                expires_at: record.expires_at,
                refreshed_at: record.refreshed_at,
                trouble: site.trouble.as_ref().map(Error::to_string),
                services: site.credential.services().offered(),
            }
        };
        state.sites.values().map(status).collect()
    }

    /// How many stored sign-ins could not be read.
    pub fn unreadable(&self) -> usize {
        self.state().unreadable
    }

    /// What happened since the last call.
    pub fn take_events(&self) -> Vec<Event> {
        self.state().events.drain(..).collect()
    }

    /// A site's credential, as long as its sign-in is good.
    pub fn credential(&self, id: &SiteId) -> Result<Arc<Credential>> {
        let wall = self.client.platform.wall_ms();
        let mut state = self.state();
        let site = state.site(id)?;
        site.usable(wall)?;
        Ok(site.credential.clone())
    }

    /// The same just before connecting: a refresh that is running gets a moment to finish.
    pub fn credential_to_connect(&self, id: &SiteId) -> Result<Arc<Credential>> {
        let running = |state: &mut State| state.sites.get(id).is_some_and(|site| site.running);
        drop(
            self.refreshed
                .wait_timeout_while(self.state(), CONNECT_WAITS, running)
                .unwrap_or_else(PoisonError::into_inner),
        );
        self.credential(id)
    }

    /// Chooses the site that is shown. Nothing is connected or disconnected by it.
    pub fn set_current(&self, id: &SiteId) -> Result<()> {
        let mut state = self.state();
        state.site(id)?;
        state.device.current = Some(id.clone());
        state.save_device()
    }

    // ---- Signing in ----

    pub fn sign_in(&self, start: Start) -> Result<Step> {
        match start {
            Start::Link(text) => match Link::parse(text)? {
                Link::Console(link) => self.begin(|cancel| self.open_console(link, cancel)),
                Link::Organization(link) => {
                    self.begin(|cancel| self.open_organization(link, cancel))
                }
                Link::Return { hub, id, code } => self.come_back(hub, id, code),
                Link::VpnSession { .. } => Err(Error::Link("it is for a VPN session")),
            },
            Start::Organization(name) => {
                let name = link::organization_name(name)?;
                self.begin(|cancel| self.open_by_name(name, cancel))
            }
            Start::Again(id) => {
                let route = self.state().site(id)?.record.route.clone();
                match route {
                    Route::Hub { hub, organization } => self.begin(|cancel| match organization {
                        Some(name) => self.open_by_name(name, cancel),
                        None => {
                            let found = self.client.ask_hub(&hub, cancel)?;
                            self.ask_as_told(found, None, cancel)
                        }
                    }),
                    Route::Cloud { .. } => Err(Error::NeedsNewInvitation),
                }
            }
        }
    }

    /// Gives what the last step asked for. After an error the same step still waits.
    pub fn answer(&self, answer: Answer) -> Result<Step> {
        match answer {
            Answer::Code(code) => {
                let code = link::verification_code(code.expose().trim())?;
                self.go_on(|stage, cancel| match stage {
                    Stage::ConsoleCode(link) => self.import_from_console(link, &code, cancel),
                    Stage::HubCode { hub, id } => {
                        self.import_from_hub(hub, Proof::Code { id, code: &code }, cancel)
                    }
                    _ => Err(Error::NoSignInWaiting),
                })
            }
            Answer::Password { username, password } => self.go_on(|stage, cancel| match stage {
                Stage::Password(hub) => {
                    self.import_from_hub(hub, Proof::Password { username, password }, cancel)
                }
                _ => Err(Error::NoSignInWaiting),
            }),
            Answer::ReturnLink(text) => match Link::parse(text.expose())? {
                Link::Return { hub, id, code } => self.come_back(hub, id, code),
                _ => Err(Error::Link("it does not finish a sign-in")),
            },
        }
    }

    pub fn cancel_sign_in(&self) {
        if let Some(waiting) = self.state().waiting.take() {
            waiting.cancel.cancel();
        }
    }

    fn come_back(&self, from: CloudHost, id: Secret, code: Secret) -> Result<Step> {
        self.go_on(|stage, cancel| match stage {
            Stage::Browser(hub) if hub.host == from => self.import_from_hub(
                hub,
                Proof::Code {
                    id: &id,
                    code: &code,
                },
                cancel,
            ),
            Stage::Browser(_) => Err(Error::OtherHub),
            _ => Err(Error::NoSignInWaiting),
        })
    }

    /// Starts a sign-in in place of one that only waits.
    fn begin(&self, work: impl FnOnce(&Cancel) -> Result<Next>) -> Result<Step> {
        let mut state = self.state();
        state.store()?;
        if state.waiting.as_ref().is_some_and(|w| w.stage.is_none()) {
            return Err(Error::SignInRunning);
        }
        let number = state.number();
        let cancel = Cancel::default();
        state.waiting = Some(Waiting {
            number,
            stage: None,
            since: self.now(),
            cancel: cancel.clone(),
        });
        drop(state);
        self.finish(number, None, work(&cancel))
    }

    fn go_on(&self, work: impl FnOnce(&Stage, &Cancel) -> Result<Next>) -> Result<Step> {
        let mut state = self.state();
        let now = self.now();
        let expired = |waiting: &Waiting| now.saturating_sub(waiting.since) > SIGN_IN_WAITS;
        if state.waiting.as_ref().is_some_and(expired) {
            state.waiting = None;
        }
        let waiting = state.waiting.as_mut().ok_or(Error::NoSignInWaiting)?;
        let stage = waiting.stage.take().ok_or(Error::SignInRunning)?;
        let (number, cancel) = (waiting.number, waiting.cancel.clone());
        drop(state);
        let next = work(&stage, &cancel);
        self.finish(number, Some(stage), next)
    }

    fn finish(&self, number: u64, before: Option<Stage>, next: Result<Next>) -> Result<Step> {
        let mut state = self.state();
        let waiting = state.waiting.take_if(|waiting| waiting.number == number);
        let (stage, step) = match next {
            Ok(Next::Done(site)) => return Ok(Step::Done { site }),
            Ok(Next::Ask(stage, step)) => (Some(stage), Ok(step)),
            Err(error) => (before, Err(error)),
        };
        let mut waiting = waiting.ok_or(Error::Cancelled)?;
        if stage.is_some() {
            waiting.stage = stage;
            state.waiting = Some(waiting);
        }
        step
    }

    fn open_console(&self, link: ConsoleLink, cancel: &Cancel) -> Result<Next> {
        match link.code.clone() {
            Some(code) => self.import_from_console(&link, &code, cancel),
            None => Ok(Next::Ask(Stage::ConsoleCode(link.into()), Step::Code)),
        }
    }

    fn open_organization(&self, link: OrganizationLink, cancel: &Cancel) -> Result<Next> {
        let (found, organization) = match link.via {
            Via::Hub(hub) => (self.client.ask_hub(&hub, cancel)?, None),
            Via::Lookup { host, name } => {
                let found = self.client.find_organization(Some(&host), &name, cancel)?;
                (found, Some(name))
            }
        };
        let hub = Hub::new(&found, organization.clone());
        match (link.code, found.protocol) {
            (Some(code), _) => {
                let proof = Proof::Code {
                    id: &link.id,
                    code: &code,
                };
                self.import_from_hub(&hub, proof, cancel)
            }
            (None, Protocol::Invitation) => {
                let stage = Stage::HubCode { hub, id: link.id };
                Ok(Next::Ask(stage, Step::Code))
            }
            (None, _) => self.ask_as_told(found, organization, cancel),
        }
    }

    fn open_by_name(&self, name: String, cancel: &Cancel) -> Result<Next> {
        let found = self.client.find_organization(None, &name, cancel)?;
        self.ask_as_told(found, Some(name), cancel)
    }

    /// Asks the person in the way the organization has chosen.
    fn ask_as_told(
        &self,
        found: Found,
        organization: Option<String>,
        cancel: &Cancel,
    ) -> Result<Next> {
        let hub = Hub::new(&found, organization);
        let organization = hub.name.clone();
        match found.protocol {
            Protocol::Browser => {
                let url = self.client.sign_in_address(&hub.host, false, cancel)?;
                let step = Step::Browser { organization, url };
                Ok(Next::Ask(Stage::Browser(hub), step))
            }
            Protocol::Directory => {
                let step = Step::Password { organization };
                Ok(Next::Ask(Stage::Password(hub), step))
            }
            Protocol::Invitation => Err(Error::InvitationOnly),
        }
    }

    // ---- Import from an organization's hub ----

    fn import_from_hub(&self, hub: &Hub, proof: Proof, cancel: &Cancel) -> Result<Next> {
        let fingerprint = {
            let mut state = self.state();
            let now = self.now();
            state.paused.retain(|_, until| *until > now);
            if let Some(until) = state.paused.get(&hub.host) {
                return Err(Error::TryLater((*until - now).as_secs().max(1)));
            }
            state.device.fingerprint.clone()
        };
        let import = with_new_keys(|| {
            let key = DeviceKey::generate()?;
            let answer =
                self.client
                    .import_from_hub(&hub.host, proof, &key, &fingerprint, cancel)?;
            Ok((key.open(answer.user_creds.expose()), (key, answer)))
        });
        if let Err(error) = &import {
            let no_answer = match error {
                Error::Server { status, .. } => *status >= 500,
                error => matches!(error, Error::Unreachable(_)),
            };
            if no_answer {
                let until = self.now() + HUB_PAUSE;
                self.state().paused.insert(hub.host.clone(), until);
            }
        }
        let (user, (key, answer)) = import?;
        let global = open_global(&user, &answer.global_creds)?;
        let route = Route::Hub {
            hub: hub.host.clone(),
            organization: hub.organization.clone(),
        };
        let record = SiteRecord {
            id: SiteId(String::new()),
            route,
            key,
            device_id: needed(&hub.host, answer.device_id)?,
            credential_id: needed(&hub.host, answer.credential_id)?,
            schema: or_schema(answer.schema_version, Kind::Organization),
            user,
            global,
            user_version: answer.user_creds_version,
            global_version: answer.global_creds_version,
            expires_at: answer.user_creds_expire_at.filter(|at| *at > 0),
            refreshed_at: None,
            ended: None,
            capabilities: answer.device_capabilities,
            vpn_session: None,
        };
        self.install(record, None, cancel).map(Next::Done)
    }

    // ---- Import from a single console ----

    fn import_from_console(
        &self,
        link: &ConsoleLink,
        code: &Secret,
        cancel: &Cancel,
    ) -> Result<Next> {
        let fingerprint = self.state().device.fingerprint.clone();
        let import = |at: Option<(Ipv4Addr, Pin)>| {
            with_new_keys(|| {
                let (console, cloud) = (DeviceKey::generate()?, DeviceKey::generate()?);
                let keys = ConsoleKeys {
                    console: &console,
                    cloud: &cloud,
                    fingerprint: &fingerprint,
                };
                let answer =
                    self.client
                        .import_from_console(link, code, &keys, at.clone(), cancel)?;
                if answer.is_enterprise {
                    return Err(Error::MovedToOrganization);
                }
                let user = console.open(answer.encrypted_credential.expose());
                Ok((user, (console, cloud, answer)))
            })
        };
        let near = self.find_console(link, cancel).and_then(|(address, pin)| {
            let (user, parts) = import(Some((address, pin.clone())))?;
            Ok((user, parts, Some((address, pin))))
        });
        let (user, (key, cloud_key, answer), at) = match near {
            Ok(done) => done,
            // With a network named in the link nothing but that network counts.
            Err(error) if link.wifi.is_some() || link.cloud_http.is_none() || near_only(&error) => {
                return Err(match error {
                    Error::JoinNetwork(_) => Error::JoinNetwork(link.wifi.clone()),
                    other => other,
                });
            }
            Err(_) => {
                let (user, parts) = import(None)?;
                (user, parts, None)
            }
        };
        let global = open_global(&user, &answer.encrypted_global)?;
        let ImportedByConsole {
            device_id,
            id,
            schema_version,
            version: user_version,
            console_config_version,
            ..
        } = answer;
        // On the network, a console that states no version is an old one.
        let confirmable = version(&schema_version) >= CONFIRMED_SINCE
            || (at.is_none() && schema_version.is_empty());
        log::info!("the console answered with schema version {schema_version:?}");
        let record = SiteRecord {
            id: SiteId(String::new()),
            route: Route::Cloud {
                host: link.cloud.clone(),
                code: code.clone(),
                key: cloud_key,
            },
            key,
            device_id: needed(&link.cloud, device_id)?,
            credential_id: needed(&link.cloud, id)?,
            schema: or_schema(schema_version, Kind::Console),
            user,
            global,
            user_version,
            global_version: console_config_version,
            expires_at: None,
            refreshed_at: None,
            ended: None,
            capabilities: Vec::new(),
            vpn_session: None,
        };
        let credential = record.credential()?;
        if let Some(expected) = &link.console
            && !names_console(expected, &credential.global.standard_id)
        {
            return Err(Error::OtherWorkspace);
        }
        // Until the cloud has confirmed it, the import does not count and nothing is kept.
        if confirmable && !link.by_code {
            let pass = record.cloud_pass().ok_or(Error::Internal("no cloud"))?;
            self.client.confirm(&pass, &link.id, cancel)?;
        }
        self.install(record, at, cancel).map(Next::Done)
    }

    /// Looks for the console of an invitation on this network.
    fn find_console(&self, link: &ConsoleLink, cancel: &Cancel) -> Result<(Ipv4Addr, Pin)> {
        let console = link.console.as_ref().ok_or(Error::JoinNetwork(None))?;
        let candidates = match link.address {
            Some(address) => vec![address],
            None => self.client.platform.gateways(),
        };
        let probes = thread::scope(|scope| {
            let started: Vec<_> = candidates
                .iter()
                .map(|address| {
                    let probe = || self.probe(*address, console, link.public_proxy, cancel);
                    (*address, scope.spawn(probe))
                })
                .collect();
            let ended = started.into_iter().map(|(address, probe)| {
                let pin = probe.join().unwrap_or(Err(Error::Internal("a probe")))?;
                Ok((address, pin))
            });
            ended.collect::<Vec<Result<_>>>()
        });
        let mut trouble = Error::JoinNetwork(None);
        for probe in probes {
            match probe {
                Ok(found) => return Ok(found),
                // These need the person; that nobody answered does not.
                Err(
                    error @ (Error::CertificateChanged { .. }
                    | Error::Storage(_)
                    | Error::Cancelled
                    | Error::AppRefused { .. }),
                ) => trouble = error,
                Err(_) => {}
            }
        }
        Err(trouble)
    }

    /// Checks that the machine at an address is the console with this id. Its pin is only given
    /// back here; whoever keeps the console keeps the pin.
    fn probe(
        &self,
        address: Ipv4Addr,
        console: &str,
        public_proxy: bool,
        cancel: &Cancel,
    ) -> Result<Pin> {
        let known = {
            let mut state = self.state();
            let now = self.now();
            state.silent.retain(|_, until| *until > now);
            if state.silent.contains_key(&address) {
                return Err(Error::Unreachable(address.to_string()));
            }
            let mut pins = state.pins.as_ref().ok_or(PINS_UNREADABLE)?.iter();
            let known = pins.find(|pin| pin.address == address && pin.console == console);
            known.map(|known| known.pin.clone())
        };
        match self.client.identify(address, public_proxy, known, cancel) {
            Ok((identity, pin)) if names_console(&identity.standard_id, console) => Ok(pin),
            Ok(_) => Err(Error::OtherConsole(address)),
            Err(error) => {
                let mut state = self.state();
                match &error {
                    Error::Unreachable(_) => {
                        state.silent.insert(address, self.now() + SILENT);
                    }
                    Error::CertificateChanged { known, offered, .. }
                        if state.told.insert(format!("{address} {console} {offered}")) =>
                    {
                        state.events.push_back(Event::CertificateChanged {
                            console: console.into(),
                            address,
                            known: known.clone(),
                            offered: offered.clone(),
                        });
                    }
                    _ => {}
                }
                Err(error)
            }
        }
    }

    /// Checks an address of a site, for example of its drives, and remembers its certificate.
    /// Nothing secret may be sent to an address that fails this.
    pub fn check_console(
        &self,
        site: &SiteId,
        address: Ipv4Addr,
        console: &str,
        public_proxy: bool,
    ) -> Result<Pin> {
        let (cancel, number) = {
            let mut state = self.state();
            let site = state.site(site)?;
            (site.cancel.clone(), site.number)
        };
        let pin = self.probe(address, console, public_proxy, &cancel)?;
        let mut state = self.state();
        if state.site(site)?.number != number {
            return Err(Error::Cancelled);
        }
        state.remember_pin(KnownPin {
            address,
            console: console.into(),
            site: site.clone(),
            pin: pin.clone(),
        })?;
        Ok(pin)
    }

    /// The person compared both fingerprints and trusts the console with this one from now on.
    pub fn trust_certificate(&self, console: &str, address: Ipv4Addr, offered: &Pin) -> Result<()> {
        let mut state = self.state();
        let mut pins = state.pins.clone().ok_or(PINS_UNREADABLE)?;
        let known = pins
            .iter_mut()
            .find(|pin| pin.address == address && pin.console == console)
            .ok_or(Error::UnknownSite)?;
        known.pin = offered.clone();
        state.set_pins(pins)
    }

    /// Starts with no known certificates, after they turned out to be unreadable. Each console is
    /// a first contact again, so ask the person before.
    pub fn forget_certificates(&self) -> Result<()> {
        self.state().set_pins(Vec::new())
    }

    fn install(
        &self,
        mut record: SiteRecord,
        at: Option<(Ipv4Addr, Pin)>,
        cancel: &Cancel,
    ) -> Result<SiteId> {
        let credential = record.credential()?;
        if credential.deactivated() {
            return Err(Error::NotOffered("an active account"));
        }
        let id = SiteId(credential.global.standard_id.clone());
        record.id = id.clone();
        record.refreshed_at = Some(self.client.platform.wall_ms());
        let mut state = self.state();
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if let Some((address, pin)) = at {
            state.remember_pin(KnownPin {
                address,
                console: id.0.clone(),
                site: id.clone(),
                pin,
            })?;
        }
        state.store()?.write(&Store::site_file(&id.0), &record)?;
        state.device.current = Some(id.clone());
        state.save_device()?;
        let number = state.number();
        let now = self.now();
        let mut site = Site::new(record, credential, number, now);
        // Soon, since only a refresh says when an organization's sign-in ends.
        site.last = Some(now);
        site.next = now + GAP;
        let user = site.credential.user.user_id.clone();
        let old = state.sites.insert(id.clone(), site);
        if let Some(old) = &old {
            old.cancel.cancel();
        }
        state.events.push_back(Event::SignedIn {
            site: id.clone(),
            other_person: old.is_some_and(|old| old.credential.user.user_id != user),
        });
        Ok(id)
    }

    // ---- Keeping current ----

    /// Asks the server for a newer credential, unless that was done moments ago. For a notice from
    /// the console, an opened window and the person's own wish; the timer calls it as well.
    pub fn refresh(&self, id: &SiteId) -> Result<Refreshed> {
        let (record, number, cancel) = {
            let now = self.now();
            let wall = self.client.platform.wall_ms();
            let mut state = self.state();
            let site = state.site(id)?;
            site.usable(wall)?;
            if site.running {
                return Ok(Refreshed::Running);
            }
            let soonest = site.last.map(|last| last + site.gap);
            if let Some(soonest) = soonest.filter(|soonest| *soonest > now) {
                site.next = site.next.min(soonest);
                return Ok(Refreshed::TooSoon);
            }
            site.running = true;
            site.last = Some(now);
            (site.record.clone(), site.number, site.cancel.clone())
        };
        let renewed = self.renew(record, &cancel);
        let mut state = self.state();
        let outcome = self.settle(&mut state, id, number, renewed);
        drop(state);
        self.refreshed.notify_all();
        outcome
    }

    /// The record with what the server had to say, and whether the credential changed.
    fn renew(&self, mut record: SiteRecord, cancel: &Cancel) -> Result<(SiteRecord, Credential)> {
        let versions = [&record.user_version, &record.global_version];
        let platform = self.client.platform.as_ref();
        let (user, global) = if let Some(pass) = record.hub_pass(platform)? {
            let new = self
                .client
                .refresh_from_hub(&pass, versions, &record.schema, cancel)?;
            record.expires_at = new.user_creds_expire_at.filter(|at| *at > 0);
            keep_schema(&mut record.schema, new.schema_version);
            keep_version(&mut record.user_version, new.user_creds_version);
            keep_version(&mut record.global_version, new.global_creds_version);
            (new.user_creds, new.global_creds)
        } else {
            let pass = record.cloud_pass().ok_or(Error::Internal("no cloud"))?;
            let new = self
                .client
                .refresh_from_cloud(&pass, versions, &record.schema, cancel)?;
            if new.console_version == "enterprise" {
                return Err(Error::MovedToOrganization);
            }
            keep_schema(&mut record.schema, new.schema_version);
            keep_version(&mut record.user_version, new.version);
            keep_version(&mut record.global_version, new.console_config_version);
            (new.credential, new.console_config)
        };
        if !user.is_empty() {
            let opened = record.key.open(user.expose());
            record.user = opened.map_err(|_| Error::Undecryptable)?;
        }
        if !global.is_empty() {
            record.global = open_global(&record.user, &global)?;
        }
        let credential = record.credential()?;
        // A server must not turn one site into another behind the person's back.
        if credential.global.standard_id != record.id.0 {
            return Err(Error::OtherWorkspace);
        }
        record.refreshed_at = Some(platform.wall_ms());
        Ok((record, credential))
    }

    fn settle(
        &self,
        state: &mut State,
        id: &SiteId,
        number: u64,
        renewed: Result<(SiteRecord, Credential)>,
    ) -> Result<Refreshed> {
        let now = self.now();
        // Signed out or signed in anew while the request ran: this answer is about the past.
        let site = state.site(id)?;
        if site.number != number {
            return Err(Error::Cancelled);
        }
        site.running = false;
        let (mut record, credential) = match renewed {
            Ok(new) => new,
            Err(error) => {
                site.gap = if error.is_outage() {
                    (site.gap * 2).min(LONGEST_GAP)
                } else {
                    GAP
                };
                site.next = now + if error.is_outage() { site.gap } else { REFRESH };
                if let Some(why) = Ended::from_error(&error) {
                    state.end(id, why)?;
                } else if error
                    .code()
                    .is_some_and(|c| c.as_str() == EXPIRED_BUT_WORKS)
                    && site.trouble.as_ref() != Some(&error)
                {
                    site.trouble = Some(error.clone());
                    let site = id.clone();
                    state.events.push_back(Event::ExpiredButWorks { site });
                } else {
                    site.trouble = Some(error.clone());
                }
                return Err(error);
            }
        };
        // These may have changed while this refresh ran, and are not part of its answer.
        record.capabilities = site.record.capabilities.clone();
        record.vpn_session = site.record.vpn_session.clone();
        site.gap = GAP;
        site.next = now + REFRESH;
        site.trouble = None;
        if record.expires_at != site.record.expires_at {
            site.warned = None;
        }
        let changed = *site.credential != credential;
        let changes = credential
            .services()
            .changes_since(&site.credential.services());
        let deactivated = credential.deactivated();
        state.store()?.write(&Store::site_file(&id.0), &record)?;
        let site = state.site(id)?;
        site.record = record;
        site.credential = Arc::new(credential);
        if deactivated {
            state.end(id, Ended::Deactivated)?;
            return Err(Error::SignInAgain);
        }
        if !changes.is_empty() {
            let site = id.clone();
            state.events.push_back(Event::Changed { site, changes });
        }
        Ok(if changed {
            Refreshed::Updated
        } else {
            Refreshed::Unchanged
        })
    }

    /// What the hubs should know this device can do, for example `screenshare` while that is set
    /// up. Sent with the timer.
    pub fn set_capabilities(&self, capabilities: Vec<String>) -> Result<()> {
        let mut state = self.state();
        state.device.capabilities = capabilities;
        state.save_device()
    }

    fn report_capabilities(&self, id: &SiteId) -> Result<()> {
        let now = self.now();
        let (pass, wanted, cancel, number) = {
            let mut state = self.state();
            let wanted = state.device.capabilities.clone();
            let site = state.site(id)?;
            let same = site.record.capabilities == wanted;
            if site.record.ended.is_some() || same || site.capabilities_next > now {
                return Ok(());
            }
            let Some(pass) = site.record.hub_pass(self.client.platform.as_ref())? else {
                return Ok(());
            };
            site.capabilities_next = now + CAPABILITIES;
            (pass, wanted, site.cancel.clone(), site.number)
        };
        let stored = self.client.report_capabilities(&pass, &wanted, &cancel);
        let stored = self.watch_for_end(id, stored)?;
        let mut state = self.state();
        let site = state.site(id)?;
        if site.number == number {
            site.record.capabilities = stored;
            let record = site.record.clone();
            state.store()?.write(&Store::site_file(&id.0), &record)?;
        }
        Ok(())
    }

    /// Does everything that is due: refreshes, the ends of sign-ins, warnings, sign-outs the hub
    /// has not heard of. Blocks while it does, so it belongs on a thread of its own.
    pub fn run_due(&self) {
        self.watch_the_clock();
        self.send_sign_outs();
        let now = self.now();
        let ids: Vec<_> = {
            let state = self.state();
            let live = state.sites.values().filter(|s| s.record.ended.is_none());
            live.map(|site| (site.record.id.clone(), site.next <= now))
                .collect()
        };
        for (id, due) in ids {
            if due {
                // The outcome is in the status and the events.
                let _ = self.refresh(&id);
            }
            let _ = self.report_capabilities(&id);
        }
    }

    /// How long nothing will be due. `None` when nothing is planned.
    pub fn next_due(&self) -> Option<Duration> {
        let now = self.now();
        let wall = self.client.platform.wall_ms();
        let state = self.state();
        let sites = state.sites.values().filter(|s| s.record.ended.is_none());
        let sites = sites.flat_map(|site| {
            let left = site.record.expires_at.map(|at| at - wall);
            let steps = [60, 20, 0].map(|minutes| minutes * MINUTE_MS);
            let expiry = left.into_iter().flat_map(move |left| {
                let ahead = steps.into_iter().map(move |step| left - step);
                let ahead = ahead.filter(|wait| *wait > 0);
                ahead.filter_map(|wait| u64::try_from(wait).ok())
            });
            let expiry = expiry.map(Duration::from_millis);
            expiry.chain([site.next.saturating_sub(now)])
        });
        let sign_outs = state.sign_outs.iter();
        let sign_outs = sign_outs.map(|entry| entry.next.saturating_sub(now));
        sites.chain(sign_outs).min()
    }

    fn watch_the_clock(&self) {
        let wall = self.client.platform.wall_ms();
        let mut state = self.state();
        let ids: Vec<_> = state.sites.keys().cloned().collect();
        for id in ids {
            let Ok(site) = state.site(&id) else { continue };
            let Some(at) = site.record.expires_at else {
                continue;
            };
            if site.record.ended.is_some() {
                continue;
            }
            let left = at - wall;
            if left <= 0 {
                if state.end(&id, Ended::Expired).is_err() {
                    log::warn!("the end of a sign-in could not be stored");
                }
                continue;
            }
            let due = WARNINGS.into_iter().find(|m| left <= m * MINUTE_MS);
            if let Some(due) = due.filter(|due| site.warned.is_none_or(|before| *due < before)) {
                site.warned = Some(due);
                state.events.push_back(Event::ExpiresSoon {
                    site: id,
                    minutes: (left + MINUTE_MS - 1) / MINUTE_MS,
                });
            }
        }
    }

    /// The network is another one, or back: what was given up for a while may be tried again.
    pub fn network_changed(&self) {
        let now = self.now();
        let mut state = self.state();
        state.silent.clear();
        state.paused.clear();
        for site in state.sites.values_mut() {
            site.gap = GAP;
            if site.trouble.is_some() {
                site.next = now;
            }
        }
        for entry in &mut state.sign_outs {
            entry.next = now;
        }
    }

    // ---- Signing out ----

    /// Removes a site here at once, and at the hub as soon as it can be told.
    pub fn sign_out(&self, id: &SiteId) -> Result<SignedOut> {
        let told = {
            let now = self.now();
            let mut state = self.state();
            let record = &state.site(id)?.record;
            let pass = record.hub_pass(self.client.platform.as_ref())?;
            let told = pass.as_ref().map(|pass| pass.credential_id.clone());
            // The plan is stored before the credential goes, so that a crash cannot lose it.
            if let Some(pass) = pass {
                state.sign_outs.push(SignOut {
                    pass,
                    tries: 0,
                    next: now,
                });
                state.save_sign_outs()?;
            }
            state.store()?.remove(&Store::site_file(&id.0))?;
            if let Some(site) = state.sites.remove(id) {
                site.cancel.cancel();
            }
            state
                .events
                .push_back(Event::SignedOut { site: id.clone() });
            if let Some(mut pins) = state.pins.clone() {
                pins.retain(|pin| pin.site != *id);
                state.set_pins(pins)?;
            }
            if state.device.current.as_ref() == Some(id) {
                state.device.current = state.sites.keys().next().cloned();
                state.save_device()?;
            }
            told
        };
        let Some(credential_id) = told else {
            return Ok(SignedOut::HereOnly);
        };
        self.send_sign_outs();
        let state = self.state();
        let mut left = state.sign_outs.iter();
        Ok(if left.any(|e| e.pass.credential_id == credential_id) {
            SignedOut::HubToldLater
        } else {
            SignedOut::Done
        })
    }

    fn send_sign_outs(&self) {
        let now = self.now();
        let due: Vec<_> = {
            let mut state = self.state();
            let due = state.sign_outs.iter_mut().filter(|entry| entry.next <= now);
            due.map(|entry| {
                entry.tries += 1;
                entry.next = now
                    + if entry.tries < 3 {
                        SIGN_OUT_SOON
                    } else {
                        SIGN_OUT_LATER
                    };
                entry.pass.clone()
            })
            .collect()
        };
        for pass in due {
            let done = match self.client.delete(&pass, &Cancel::default()) {
                Ok(()) => true,
                Err(error) => error
                    .code()
                    .is_some_and(|code| code.as_str() == ALREADY_GONE || code.ends_sign_in()),
            };
            if done {
                let mut state = self.state();
                state
                    .sign_outs
                    .retain(|entry| entry.pass.credential_id != pass.credential_id);
                if state.save_sign_outs().is_err() {
                    log::warn!("a finished sign-out could not be stored and is sent again");
                }
            }
        }
    }

    // ---- Requests for the other parts ----

    /// A request to the site's hub in the name of this device, for example for VPN sessions.
    pub fn call_hub(
        &self,
        id: &SiteId,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value> {
        let wall = self.client.platform.wall_ms();
        let (pass, cancel) = {
            let mut state = self.state();
            let site = state.site(id)?;
            site.usable(wall)?;
            let pass = site.record.hub_pass(self.client.platform.as_ref())?;
            let pass = pass.ok_or(Error::NotOffered("an identity hub"))?;
            (pass, site.cancel.clone())
        };
        let answer = self
            .client
            .signed_call(&pass, method, path.into(), body, &cancel);
        self.watch_for_end(id, answer)
    }

    /// The address at which a browser signs in for a VPN session.
    pub fn vpn_sign_in_address(&self, id: &SiteId) -> Result<String> {
        let (hub, cancel) = {
            let wall = self.client.platform.wall_ms();
            let mut state = self.state();
            let site = state.site(id)?;
            site.usable(wall)?;
            (site.hub()?.clone(), site.cancel.clone())
        };
        self.client.sign_in_address(&hub, true, &cancel)
    }

    /// Whether this is the hub the site belongs to, for a link that comes back from the browser.
    pub fn is_hub_of(&self, id: &SiteId, hub: &CloudHost) -> Result<bool> {
        Ok(self.state().site(id)?.hub()? == hub)
    }

    /// What the VPN keeps about its session. It is encrypted like the credential and goes with it.
    pub fn vpn_session(&self, id: &SiteId) -> Result<Option<Secret>> {
        Ok(self.state().site(id)?.record.vpn_session.clone())
    }

    pub fn set_vpn_session(&self, id: &SiteId, session: Option<Secret>) -> Result<()> {
        let mut state = self.state();
        let site = state.site(id)?;
        site.record.vpn_session = session;
        let record = site.record.clone();
        state.store()?.write(&Store::site_file(&id.0), &record)
    }

    /// A request to the site's console on the network, as the person signed in there.
    pub fn call_console(
        &self,
        id: &SiteId,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value> {
        let console = self.console(id)?;
        let body = body.map(|body| zeroize::Zeroizing::new(body.to_string().into_bytes()));
        let request = Request {
            method,
            peer: &console.peer,
            path: Secret::new(path),
            headers: console.headers,
            body,
            limit: Duration::from_secs(30),
        };
        let answer = self.client.call(request, &console.cancel);
        self.watch_for_end(id, answer)
    }

    /// The id the workspace knows this device by.
    pub fn device_id(&self, id: &SiteId) -> Result<String> {
        Ok(self.state().site(id)?.record.device_id.clone())
    }

    /// The way to UniFi's cloud for this site. What runs on it stops when the site is signed out.
    pub fn line(&self, id: &SiteId) -> Result<Line> {
        let cancel = self.state().site(id)?.cancel.clone();
        Ok(Line::with(self.client.http.clone(), cancel))
    }

    /// The site's console on this network, checked, with the person's session for it.
    pub(crate) fn console(&self, id: &SiteId) -> Result<Console> {
        const WHAT: &str = "access to the console on this network";
        let credential = self.credential(id)?;
        let token = credential.user.user_token.as_ref();
        let token = token
            .filter(|_| credential.has_feature("user_token_lan_access"))
            .filter(|token| !token.cookie_value.is_empty())
            .ok_or(Error::NotOffered(WHAT))?;
        let (name, value) = (token.cookie_name.expose(), token.cookie_value.expose());
        let plain = |text: &str| text.bytes().all(|b| b.is_ascii_graphic() && b != b';');
        if !plain(name) || !plain(value) {
            return Err(Error::NotOffered(WHAT));
        }
        let address = credential.global.console_lan_ip.parse().ok();
        let address = address
            .filter(Ipv4Addr::is_private)
            .ok_or(Error::NotOffered(WHAT))?;
        let public_proxy = credential.has_feature("ucore_public_proxy");
        let pin = self.check_console(id, address, &id.0, public_proxy)?;
        let cancel = self.state().site(id)?.cancel.clone();
        Ok(Console {
            peer: Peer::Console {
                address,
                port: 443,
                pin: Some(pin),
            },
            headers: vec![
                ("cookie", Secret::new(format!("{name}={value}"))),
                ("x-csrf-token", token.csrf_token.clone()),
            ],
            cancel,
        })
    }

    pub(crate) fn http(&self) -> &crate::http::Http {
        &self.client.http
    }

    /// A server may say in any answer that the sign-in is over.
    fn watch_for_end<T>(&self, id: &SiteId, answer: Result<T>) -> Result<T> {
        let over = |error: &Error| error.code().is_some_and(crate::record::is_session_timeout);
        if answer.as_ref().err().is_some_and(over) {
            self.state().end(id, Ended::Expired)?;
        }
        answer
    }
}

/// A console that proved to be the right one, and what to send along.
pub(crate) struct Console {
    pub peer: Peer,
    pub headers: Vec<(&'static str, Secret)>,
    pub cancel: Cancel,
}

impl Site {
    fn new(record: SiteRecord, credential: Credential, number: u64, now: Duration) -> Self {
        Self {
            record,
            credential: Arc::new(credential),
            number,
            cancel: Cancel::default(),
            running: false,
            last: None,
            gap: GAP,
            next: now,
            warned: None,
            trouble: None,
            capabilities_next: Duration::ZERO,
        }
    }

    fn hub(&self) -> Result<&CloudHost> {
        match &self.record.route {
            Route::Hub { hub, .. } => Ok(hub),
            Route::Cloud { .. } => Err(Error::NotOffered("an identity hub")),
        }
    }

    /// The end counts from its minute on, also when nobody has looked at the clock yet.
    fn usable(&self, wall: i64) -> Result<()> {
        let over = self.record.expires_at.is_some_and(|at| at <= wall);
        if over || self.record.ended.is_some() {
            return Err(Error::SignInAgain);
        }
        Ok(())
    }
}

impl Hub {
    fn new(found: &Found, organization: Option<String>) -> Self {
        let typed = organization.as_deref().unwrap_or(found.hub.as_str());
        Self {
            host: found.hub.clone(),
            name: if found.name.is_empty() {
                typed.to_owned()
            } else {
                found.name.clone()
            },
            organization,
        }
    }
}

impl SiteRecord {
    fn cloud_pass(&self) -> Option<CloudPass<'_>> {
        match &self.route {
            Route::Hub { .. } => None,
            Route::Cloud { host, code, key } => Some(CloudPass {
                host,
                key,
                credential_id: &self.credential_id,
                code,
                device_id: &self.device_id,
            }),
        }
    }
}

/// Imports, and once more with new keys when the first ones met the vendor's zero byte fault.
fn with_new_keys<T>(
    mut import: impl FnMut() -> Result<(Result<Secret, NotOpened>, T)>,
) -> Result<(Secret, T)> {
    match import()? {
        (Ok(user), rest) => return Ok((user, rest)),
        (Err(NotOpened { zero_first: false }), _) => return Err(Error::Undecryptable),
        (Err(NotOpened { zero_first: true }), _) => {}
    }
    let (user, rest) = import()?;
    Ok((user.map_err(|_| Error::Undecryptable)?, rest))
}

fn open_global(user: &Secret, sealed: &Secret) -> Result<Secret> {
    let user: Value = serde_json::from_str(user.expose()).map_err(|_| Error::Undecryptable)?;
    let key = user.get("aes_key").and_then(Value::as_str);
    let key = key.map(Secret::new).ok_or(Error::Undecryptable)?;
    crypto::open_global(sealed.expose(), &key)
}

fn needed(host: &CloudHost, id: String) -> Result<String> {
    let good = !id.is_empty() && id.len() <= 256 && id.bytes().all(|b| b.is_ascii_graphic());
    good.then_some(id)
        .ok_or_else(|| Error::Answer(host.to_string(), "an id is missing"))
}

fn or_schema(stated: String, kind: Kind) -> String {
    if stated.is_empty() {
        schema(kind).into()
    } else {
        stated
    }
}

fn keep_schema(kept: &mut String, new: String) {
    if !new.is_empty() {
        *kept = new;
    }
}

fn keep_version(kept: &mut Value, new: Value) {
    if !new.is_null() {
        *kept = new;
    }
}

/// Whether what a link or a console says in public stands for this console's id. Some show the id
/// itself, others only its hash, and the credential always has the id.
fn names_console(public: &str, id: &str) -> bool {
    public == id || public == crypto::to_base64(&crypto::sha256(id.as_bytes()))
}

/// `2.1` as numbers; anything else is older than every version.
fn version(text: &str) -> (u32, u32) {
    let mut parts = text.split('.').map(|part| part.parse().unwrap_or(0));
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0))
}

/// Whether an import on the network failed in a way the cloud would not mend.
fn near_only(error: &Error) -> bool {
    match error {
        Error::Server { status, .. } => *status < 500,
        Error::MovedToOrganization | Error::Cancelled | Error::Undecryptable => true,
        _ => false,
    }
}
