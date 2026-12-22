//! What is done with profiles: made, tried, kept, and removed again.

use crate::{
    bus::{Bus, GONE, ROOT, SETTINGS, Signals},
    error::{Error, Result},
    settings::{self, Kind, Making, Mark, Seen, Settings, Wanted},
};
use account::{Owner, Services, SiteId, WifiAccess, WiredAccess};
use serde::Serialize;
use std::{
    collections::HashMap,
    fs, io,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    thread::sleep,
    time::{Duration, Instant},
};
use zbus::{OwnedObjectPath, OwnedVariant, Variant};

const CONNECT: Duration = Duration::from_secs(30);
const SCAN: Duration = Duration::from_secs(10);
const LOOK: Duration = Duration::from_millis(200);
const LET_GO: Duration = Duration::from_secs(10);
const NOTHING: &str = "/";

const DEVICE: &str = ".Device";
const ACTIVE: &str = ".Connection.Active";
const PROFILE: &str = ".Settings.Connection";
const AUTOCONNECT: &str = "Autoconnect";

/// Whose sign-in, and to which workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Who {
    pub owner: Owner,
    pub site: SiteId,
}

impl Who {
    fn has(&self, mark: &Mark) -> bool {
        mark.owner == self.owner.to_string() && mark.site == self.site.0
    }
}

/// Whether a connection that is not ours may be cut. Only the person can say yes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interrupt {
    No,
    Yes,
}

/// Where wired sign-in belongs.
#[derive(Clone, Debug)]
pub enum Ports {
    /// Every network card that is hardware and not WiFi.
    All,
    Named(Vec<String>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PortState {
    SignedIn,
    /// The profile is in place and used when the port is connected the next time.
    Waiting,
}

#[derive(Debug)]
pub struct Port {
    pub interface: String,
    pub state: Result<PortState>,
}

/// One of our profiles, for showing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Profile {
    pub owner: String,
    pub site: String,
    pub kind: Kind,
    /// The network's or the interface's name.
    pub name: String,
    pub connected: bool,
}

/// A profile in NetworkManager that carries our mark.
struct Ours {
    path: String,
    uuid: String,
    mark: Mark,
    settings: Settings,
}

impl Ours {
    fn name(&self) -> String {
        match self.mark.kind {
            Kind::Wifi => {
                let ssid = settings::value(&self.settings, "802-11-wireless", "ssid");
                let ssid: Vec<u8> = ssid.unwrap_or_default();
                String::from_utf8_lossy(&ssid).into_owned()
            }
            Kind::Wired => {
                settings::value(&self.settings, "connection", "interface-name").unwrap_or_default()
            }
        }
    }
}

/// What a device is connected with.
struct Active {
    path: String,
    profile: String,
    uuid: String,
    name: String,
}

struct Device {
    path: String,
    interface: String,
    state: u32,
    active: Option<Active>,
}

const ETHERNET: u32 = 1;
const WIFI: u32 = 2;
/// Device states: no cable or radio, then idle, then the first step of connecting.
const UNAVAILABLE: u32 = 20;
const IDLE: u32 = 30;
const FAILED: u32 = 120;
const ACTIVATED: u32 = 2;

/// NetworkManager on this computer. Calls block; one that connects takes up to 40 seconds.
pub struct Nm {
    bus: Bus,
    certificates: PathBuf,
    busy: Mutex<()>,
    /// Goes up when someone leaves, which ends an attempt that is running.
    left: AtomicU64,
}

impl Nm {
    /// `certificates` is a folder of our own that everyone may enter, see [`crate::CERTIFICATES`].
    pub fn new(certificates: &Path) -> Result<Self> {
        Ok(Self {
            bus: Bus::open()?,
            certificates: certificates.into(),
            busy: Mutex::default(),
            left: AtomicU64::new(0),
        })
    }

    fn busy(&self) -> MutexGuard<'_, ()> {
        self.busy.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Joins a network. The profile stays, and NetworkManager joins again by itself, until it is
    /// taken back with [`Nm::leave`] or [`Nm::sign_out`].
    pub fn join(&self, who: &Who, access: &WifiAccess, interrupt: Interrupt) -> Result<()> {
        let left = self.left.load(Ordering::SeqCst);
        let _busy = self.busy();
        let mut wanted = Wanted::wifi(access)?;
        if !self.bus.get::<bool>(ROOT, "", "WirelessEnabled")? {
            return Err(Error::WifiOff);
        }
        let ssid = &access.network.ssid;
        let old = self.ours()?.into_iter().find(|profile| {
            who.has(&profile.mark) && profile.mark.kind == Kind::Wifi && profile.name() == *ssid
        });
        let device = self.radio()?;
        if let Some(active) = &device.active {
            let current = old.as_ref().filter(|old| old.uuid == active.uuid);
            if let Some(current) = current
                && self.up_to_date(current, &wanted, who)?
                && self.is_up(active)
            {
                return Ok(());
            }
            self.may_cut(who, &device, active, interrupt)?;
        }
        if !access.network.hide_ssid {
            wanted.see(self.look_for(&device, ssid)?);
        }
        let joined = self.connect(who, &device, &wanted, old, left);
        joined.map_err(|error| match error {
            Error::NetworkNotFound(_) => Error::NetworkNotFound(ssid.clone()),
            other => other,
        })
    }

    /// Our own connection for the same sign-in may be replaced; any other only when asked.
    fn may_cut(&self, who: &Who, device: &Device, active: &Active, asked: Interrupt) -> Result<()> {
        let ours = self.ours()?;
        let own = ours
            .iter()
            .any(|ours| ours.uuid == active.uuid && who.has(&ours.mark));
        if own || asked == Interrupt::Yes {
            return Ok(());
        }
        Err(Error::InUse {
            interface: device.interface.clone(),
            connection: active.name.clone(),
        })
    }

    /// Uses `old` when it is still right. Otherwise tries a new profile first, and only when that
    /// has worked it is kept and the old one goes.
    fn connect(
        &self,
        who: &Who,
        device: &Device,
        wanted: &Wanted,
        old: Option<Ours>,
        left: u64,
    ) -> Result<()> {
        let login = wanted.ca().is_some();
        let before = device.active.as_ref().map(|active| active.profile.clone());
        let back = |error| {
            // The device was taken from another connection: give it back.
            if let Some(before) = &before {
                let _ = self.activate(before, &device.path);
            }
            Err(error)
        };
        if let Some(old) = &old
            && self.up_to_date(old, wanted, who)?
        {
            return self.attempt(device, &old.path, login, left).or_else(back);
        }
        let trial = self.add(who, wanted, true)?;
        let worked = self
            .attempt(device, &trial.path, login, left)
            .and_then(|()| self.keep(who, wanted, &trial));
        match worked {
            Ok(()) => old.map_or(Ok(()), |old| self.delete(&old)),
            Err(error) => {
                self.delete(&trial)?;
                back(error)
            }
        }
    }

    /// Puts wired sign-in on the ports. A port that is connected with something else keeps that
    /// unless `interrupt` says otherwise, and signs in when it is connected the next time. Call
    /// it again when an adapter comes: what is in place already stays as it is.
    pub fn wired(
        &self,
        who: &Who,
        access: &WiredAccess,
        ports: &Ports,
        interrupt: Interrupt,
    ) -> Result<Vec<Port>> {
        let left = self.left.load(Ordering::SeqCst);
        let _busy = self.busy();
        let mut ours = self.ours()?;
        ours.retain(|profile| profile.mark.kind == Kind::Wired);
        if let Some(other) = ours.iter().find(|profile| !who.has(&profile.mark)) {
            return Err(Error::OtherWorkspace {
                owner: other.mark.owner.clone(),
                site: other.mark.site.clone(),
            });
        }
        let devices = self.ports(ports)?;
        if devices.is_empty() {
            return Err(Error::NoAdapter("wired"));
        }
        let state = |device: Device| {
            let wanted = Wanted::wired(access, &device.interface)?;
            let at = ours.iter().position(|ours| ours.name() == device.interface);
            Ok(Port {
                state: self.port(
                    who,
                    &device,
                    &wanted,
                    at.map(|at| ours.remove(at)),
                    interrupt,
                    left,
                ),
                interface: device.interface,
            })
        };
        devices.into_iter().map(state).collect()
    }

    fn port(
        &self,
        who: &Who,
        device: &Device,
        wanted: &Wanted,
        old: Option<Ours>,
        interrupt: Interrupt,
        left: u64,
    ) -> Result<PortState> {
        let had = old.is_some();
        let right = match &old {
            Some(old) => self.up_to_date(old, wanted, who)?,
            None => false,
        };
        let connected = match &device.active {
            Some(active) => {
                if right && old.as_ref().is_some_and(|old| old.uuid == active.uuid) {
                    return Ok(PortState::SignedIn);
                }
                self.may_cut(who, device, active, interrupt).is_ok()
            }
            None => device.state == IDLE,
        };
        if connected {
            match self.connect(who, device, wanted, old, left) {
                Ok(()) => return Ok(PortState::SignedIn),
                // Nobody asked for a sign-in on this port. Another one may, later.
                Err(Error::TimedOut) if !had => {}
                Err(error) => return Err(error),
            }
        } else if !right {
            self.add(who, wanted, false)?;
            if let Some(old) = old {
                self.delete(&old)?;
            }
        }
        if connected {
            self.add(who, wanted, false)?;
        }
        Ok(PortState::Waiting)
    }

    /// After the credential changed: removes what is no longer offered and renews what is there.
    /// It never makes a first connection, and never cuts one that is not ours.
    pub fn update(&self, who: &Who, services: &Services) -> Result<()> {
        let left = self.left.load(Ordering::SeqCst);
        let _busy = self.busy();
        let mut result = Ok(());
        for ours in self.ours()? {
            if who.has(&ours.mark) {
                result = result.and(self.renew(who, ours, services, left));
            }
        }
        result
    }

    fn renew(&self, who: &Who, ours: Ours, services: &Services, left: u64) -> Result<()> {
        let name = ours.name();
        let wanted = match ours.mark.kind {
            Kind::Wifi => {
                let mut offered = services
                    .wifi
                    .iter()
                    .filter(|access| settings::offered(access));
                let access = offered.find(|access| access.network.ssid == name);
                access.map(Wanted::wifi)
            }
            Kind::Wired => {
                let access = services.wired.as_ref();
                access.map(|access| Wanted::wired(access, &name))
            }
        };
        let Some(wanted) = wanted else {
            return self.delete(&ours);
        };
        let mut wanted = wanted?;
        // Which kind of key an access point wants does not come from the workspace.
        wanted.see_like(&ours.settings);
        if self.up_to_date(&ours, &wanted, who)? {
            return Ok(());
        }
        let devices = self.devices()?.into_iter();
        let mut using = devices.filter(|device| {
            let active = device.active.as_ref();
            active.is_some_and(|active| active.uuid == ours.uuid)
        });
        match using.next() {
            Some(device) => self.connect(who, &device, &wanted, Some(ours), left),
            None => {
                self.add(who, &wanted, false)?;
                self.delete(&ours)
            }
        }
    }

    /// Takes the WiFi or the wired sign-in of one workspace back.
    pub fn leave(&self, who: &Who, kind: Kind) -> Result<()> {
        self.remove(|mark| who.has(mark) && mark.kind == kind)
    }

    /// Removes everything that came from a sign-in, and nothing else.
    pub fn sign_out(&self, who: &Who) -> Result<()> {
        self.remove(|mark| who.has(mark))
    }

    /// For the service's start: removes what an earlier run left half done, and what belongs to a
    /// sign-in that is not in `signed_in`.
    pub fn clean_up(&self, signed_in: &[Who]) -> Result<()> {
        self.remove(|mark| mark.trial || !signed_in.iter().any(|who| who.has(mark)))
    }

    fn remove(&self, which: impl Fn(&Mark) -> bool) -> Result<()> {
        self.left.fetch_add(1, Ordering::SeqCst);
        let _busy = self.busy();
        let ours = self.ours()?;
        let (go, stay): (Vec<_>, Vec<_>) = ours.into_iter().partition(|ours| which(&ours.mark));
        let mut result = Ok(());
        for ours in &go {
            result = result.and(self.delete(ours));
        }
        // Certificates whose profile is gone, also from a run that was killed in between.
        let files = fs::read_dir(&self.certificates)
            .into_iter()
            .flatten()
            .flatten();
        for file in files {
            let used = |ours: &Ours| self.ca_file(&ours.uuid) == file.path();
            if !stay.iter().chain(&go).any(used) {
                result = result.and(remove_file(&file.path()));
            }
        }
        result
    }

    /// Our profiles, connected or not.
    pub fn profiles(&self) -> Result<Vec<Profile>> {
        let devices = self.devices()?;
        let up = |ours: &Ours| {
            let mut active = devices.iter().filter_map(|device| device.active.as_ref());
            active.any(|active| active.uuid == ours.uuid && self.is_up(active))
        };
        let ours = self.ours()?;
        let show = |ours: &Ours| Profile {
            owner: ours.mark.owner.clone(),
            site: ours.mark.site.clone(),
            kind: ours.mark.kind,
            name: ours.name(),
            connected: up(ours),
        };
        Ok(ours.iter().map(show).collect())
    }

    /// Waits until an adapter came or went or the connection to the network changed, and says
    /// whether that happened within `limit`.
    pub fn wait_for_change(&self, limit: Duration) -> Result<bool> {
        let mut changes = self.bus.changes()?;
        let end = Instant::now() + limit;
        while Instant::now() < end {
            if changes.next().is_some() {
                return Ok(true);
            }
            sleep(LOOK);
        }
        Ok(false)
    }

    fn ours(&self) -> Result<Vec<Ours>> {
        let paths: Vec<OwnedObjectPath> =
            self.bus
                .call(SETTINGS, ".Settings", "ListConnections", &())?;
        let mut found = Vec::new();
        for path in paths {
            let path = path.as_str().to_owned();
            // One may be deleted while we look.
            let settings = match self.read(&path, "GetSettings", &()) {
                Ok(settings) => settings,
                Err(error) if is_gone(&error) => continue,
                Err(error) => return Err(error),
            };
            if let Some(mark) = Mark::read(&settings) {
                let uuid = settings::value(&settings, "connection", "uuid").unwrap_or_default();
                found.push(Ours {
                    path,
                    uuid,
                    mark,
                    settings,
                });
            }
        }
        Ok(found)
    }

    fn read<B>(&self, path: &str, method: &str, body: &B) -> Result<Settings>
    where
        B: Serialize + zbus::DynamicType,
    {
        type Sent = HashMap<String, HashMap<String, OwnedVariant>>;
        let sent: Sent = self.bus.call(path, PROFILE, method, body)?;
        let part = |(name, keys): (String, HashMap<String, OwnedVariant>)| {
            let keys = keys
                .into_iter()
                .map(|(key, value)| (key, Variant::from(value)));
            (name, keys.collect())
        };
        Ok(sent.into_iter().map(part).collect())
    }

    /// Whether a profile of ours does what is wanted now, its password and certificate included.
    fn up_to_date(&self, ours: &Ours, wanted: &Wanted, who: &Who) -> Result<bool> {
        let mut now = Settings::new();
        for (name, keys) in &ours.settings {
            let copy = keys
                .iter()
                .filter_map(|(k, v)| Some((k.clone(), v.try_clone().ok()?)));
            now.insert(name.clone(), copy.collect());
        }
        for part in ["802-1x", "802-11-wireless-security"] {
            if now.contains_key(part) {
                let secrets = match self.read(&ours.path, "GetSecrets", &(part,)) {
                    // Also what it says of a part that has none by its nature.
                    Err(Error::NetworkManager(name)) if name.ends_with("NoSecrets") => continue,
                    other => other?,
                };
                for (name, keys) in secrets {
                    now.entry(name).or_default().extend(keys);
                }
            }
        }
        let wanted_now = self.settings(who, wanted, &ours.uuid, false, ours.mark.kind)?;
        let ca = fs::read_to_string(self.ca_file(&ours.uuid)).ok();
        Ok(!ours.mark.trial && settings::same(&now, &wanted_now) && ca.as_deref() == wanted.ca())
    }

    fn settings(
        &self,
        who: &Who,
        wanted: &Wanted,
        uuid: &str,
        trial: bool,
        kind: Kind,
    ) -> Result<Settings> {
        let user = match who.owner {
            Owner::Machine => None,
            Owner::User(uid) => {
                let user = nix::unistd::User::from_uid(uid.into()).ok().flatten();
                Some(user.ok_or(Error::UnknownUser(uid))?.name)
            }
        };
        let mark = Mark {
            owner: who.owner.to_string(),
            site: who.site.0.clone(),
            kind,
            trial,
        };
        Ok(wanted.settings(&Making {
            mark: &mark,
            uuid,
            ca_file: &self.ca_file(uuid).to_string_lossy(),
            user: user.as_deref(),
        }))
    }

    fn ca_file(&self, uuid: &str) -> PathBuf {
        self.certificates.join(format!("{uuid}.pem"))
    }

    /// Adds a profile: to try, in memory only and never used by NetworkManager on its own, or to
    /// stay.
    fn add(&self, who: &Who, wanted: &Wanted, trial: bool) -> Result<Ours> {
        const ON_DISK: u32 = 1;
        const IN_MEMORY: u32 = 2;
        let uuid = fs::read_to_string("/proc/sys/kernel/random/uuid");
        let uuid = uuid.map_err(|_| Error::Certificates("no random number"))?;
        let uuid = uuid.trim().to_owned();
        let kind = wanted.kind();
        let settings = self.settings(who, wanted, &uuid, trial, kind)?;
        if let Some(ca) = wanted.ca() {
            self.write_ca(&uuid, ca)
                .map_err(|_| Error::Certificates("the file cannot be written"))?;
        }
        let place = if trial { IN_MEMORY } else { ON_DISK };
        let nothing: HashMap<&str, Variant> = HashMap::new();
        let body = (&settings, place, nothing);
        let added = self
            .bus
            .call(SETTINGS, ".Settings", "AddConnection2", &body);
        let added: Result<(OwnedObjectPath, HashMap<String, OwnedVariant>)> = added;
        match added {
            Ok((path, _)) => Ok(Ours {
                path: path.as_str().to_owned(),
                uuid,
                mark: Mark::read(&settings).ok_or(Error::Unusable("the mark cannot be read"))?,
                settings,
            }),
            Err(error) => {
                remove_file(&self.ca_file(&uuid))?;
                Err(error)
            }
        }
    }

    /// Everyone may read these: NetworkManager checks a private profile's files as its user, and
    /// a certificate is no secret.
    fn write_ca(&self, uuid: &str, pem: &str) -> io::Result<()> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(&self.certificates)?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(self.ca_file(uuid))?;
        file.write_all(pem.as_bytes())?;
        file.sync_all()
    }

    /// A trial that worked goes to disk, where NetworkManager uses it by itself from now on.
    fn keep(&self, who: &Who, wanted: &Wanted, trial: &Ours) -> Result<()> {
        const ON_DISK: u32 = 1;
        let settings = self.settings(who, wanted, &trial.uuid, false, trial.mark.kind)?;
        let nothing: HashMap<&str, Variant> = HashMap::new();
        let body = (settings, ON_DISK, nothing);
        let _: HashMap<String, OwnedVariant> =
            self.bus.call(&trial.path, PROFILE, "Update2", &body)?;
        Ok(())
    }

    /// Deleting a profile also ends its connection, and the person's own networks come back.
    fn delete(&self, ours: &Ours) -> Result<()> {
        let mut using = self.devices().unwrap_or_default();
        using.retain(|device| {
            let active = device.active.as_ref();
            active.is_some_and(|active| active.uuid == ours.uuid)
                && self.bus.get(&device.path, DEVICE, AUTOCONNECT) == Ok(true)
        });
        match self.bus.call::<_, ()>(&ours.path, PROFILE, "Delete", &()) {
            Err(error) if !is_gone(&error) => return Err(error),
            _ => remove_file(&self.ca_file(&ours.uuid))?,
        }
        for device in &using {
            self.let_go(device);
        }
        Ok(())
    }

    /// NetworkManager connects nothing by itself on a device whose profile was deleted, until this
    /// is set again.
    fn let_go(&self, device: &Device) {
        let end = Instant::now() + LET_GO;
        let state = || self.bus.get::<u32>(&device.path, DEVICE, "State");
        while state().is_ok_and(|state| state > IDLE) && Instant::now() < end {
            sleep(LOOK);
        }
        // An adapter that was unplugged meanwhile needs nothing.
        let _ = self.bus.set(&device.path, DEVICE, AUTOCONNECT, true);
    }

    fn devices(&self) -> Result<Vec<Device>> {
        let paths: Vec<OwnedObjectPath> = self.bus.call(ROOT, "", "GetDevices", &())?;
        // An adapter that is unplugged while we look is not there.
        Ok(paths
            .iter()
            .filter_map(|path| self.device(path.as_str()).ok().flatten())
            .collect())
    }

    /// `None` for one that NetworkManager may not touch.
    fn device(&self, path: &str) -> Result<Option<Device>> {
        if !self.bus.get::<bool>(path, DEVICE, "Managed")? {
            return Ok(None);
        }
        let active: OwnedObjectPath = self.bus.get(path, DEVICE, "ActiveConnection")?;
        Ok(Some(Device {
            path: path.to_owned(),
            interface: self.bus.get(path, DEVICE, "Interface")?,
            state: self.bus.get(path, DEVICE, "State")?,
            active: self.active(active.as_str()).ok(),
        }))
    }

    fn active(&self, path: &str) -> Result<Active> {
        if path == NOTHING {
            return Err(Error::NetworkManager(GONE.into()));
        }
        let profile: OwnedObjectPath = self.bus.get(path, ACTIVE, "Connection")?;
        Ok(Active {
            path: path.to_owned(),
            profile: profile.as_str().to_owned(),
            uuid: self.bus.get(path, ACTIVE, "Uuid")?,
            name: self.bus.get(path, ACTIVE, "Id")?,
        })
    }

    fn is_up(&self, active: &Active) -> bool {
        self.bus.get::<u32>(&active.path, ACTIVE, "State") == Ok(ACTIVATED)
    }

    /// The WiFi adapter to use: one that is idle before one that is connected.
    fn radio(&self) -> Result<Device> {
        let mut found = Vec::new();
        for device in self.devices()? {
            let kind = self.bus.get::<u32>(&device.path, DEVICE, "DeviceType");
            if kind == Ok(WIFI) && device.state > UNAVAILABLE {
                found.push(device);
            }
        }
        let best = found
            .into_iter()
            .min_by_key(|device| device.active.is_some());
        best.ok_or(Error::NoAdapter("WiFi"))
    }

    fn ports(&self, ports: &Ports) -> Result<Vec<Device>> {
        let mut found = Vec::new();
        for device in self.devices()? {
            let good = match ports {
                Ports::Named(names) => names.contains(&device.interface),
                Ports::All => {
                    let hardware = Path::new("/sys/class/net")
                        .join(&device.interface)
                        .join("device");
                    let kind = self.bus.get::<u32>(&device.path, DEVICE, "DeviceType");
                    kind == Ok(ETHERNET) && hardware.exists()
                }
            };
            if good {
                found.push(device);
            }
        }
        Ok(found)
    }

    /// Finds a network by its name, with a new scan when it is not known yet.
    fn look_for(&self, device: &Device, ssid: &str) -> Result<Seen> {
        const RADIO: &str = ".Device.Wireless";
        const POINT: &str = ".AccessPoint";
        let end = Instant::now() + SCAN;
        let mut round = 0u32;
        loop {
            let points: Vec<OwnedObjectPath> =
                self.bus
                    .call(&device.path, RADIO, "GetAllAccessPoints", &())?;
            let mut seen = None;
            for point in points {
                let name: Result<Vec<u8>> = self.bus.get(point.as_str(), POINT, "Ssid");
                if name.is_ok_and(|name| name == ssid.as_bytes()) {
                    let keys = |name| {
                        self.bus
                            .get::<u32>(point.as_str(), POINT, name)
                            .unwrap_or(0)
                    };
                    let seen: &mut Seen = seen.get_or_insert_default();
                    seen.keys |= keys("RsnFlags") | keys("WpaFlags");
                }
            }
            if let Some(seen) = seen {
                return Ok(seen);
            }
            if Instant::now() >= end {
                return Err(Error::NetworkNotFound(ssid.into()));
            }
            if round.is_multiple_of(15) {
                // Refused while another scan runs, which does as well.
                let name = Variant::from(vec![ssid.as_bytes().to_vec()]);
                let how = HashMap::from([("ssids", name)]);
                let _ = self
                    .bus
                    .call::<_, ()>(&device.path, RADIO, "RequestScan", &(how,));
            }
            round += 1;
            sleep(LOOK);
        }
    }

    fn activate(&self, profile: &str, device: &str) -> Result<String> {
        let path =
            |path| zbus::ObjectPath::try_from(path).map_err(|_| Error::NetworkManager(GONE.into()));
        let body = (path(profile)?, path(device)?, path(NOTHING)?);
        let active: OwnedObjectPath = self.bus.call(ROOT, "", "ActivateConnection", &body)?;
        Ok(active.as_str().to_owned())
    }

    /// Connects with a profile and waits for the end of it, one way or the other.
    fn attempt(&self, device: &Device, profile: &str, login: bool, left: u64) -> Result<()> {
        let mut watch = Watch {
            states: self.bus.device_states(&device.path)?,
            sign_ins: self.bus.sign_ins()?,
            wrong_server: false,
            refused: false,
            signed_in: false,
            login,
            reason: 0,
        };
        let active = self.activate(profile, &device.path)?;
        let end = Instant::now() + CONNECT;
        let stop = |error| {
            if let Ok(path) = zbus::ObjectPath::try_from(active.as_str()) {
                let _ = self
                    .bus
                    .call::<_, ()>(ROOT, "", "DeactivateConnection", &(path,));
            }
            Err(error)
        };
        loop {
            sleep(LOOK);
            let state = self.bus.get::<u32>(&active, ACTIVE, "State");
            watch.look(&self.bus, &device.interface);
            match state {
                Ok(ACTIVATED) => return Ok(()),
                Ok(0 | 1) => {}
                Ok(_) => return Err(watch.error()),
                Err(error) if is_gone(&error) => return Err(watch.error()),
                Err(error) => return Err(error),
            }
            if watch.wrong_server || watch.refused {
                return stop(watch.error());
            }
            if self.left.load(Ordering::SeqCst) != left {
                return stop(Error::Cancelled);
            }
            if Instant::now() >= end {
                return stop(watch.error());
            }
        }
    }
}

/// What an attempt has shown so far.
struct Watch {
    states: Signals,
    sign_ins: Signals,
    wrong_server: bool,
    refused: bool,
    signed_in: bool,
    /// Signs in to a server, whose answer is then the only sign of a wrong password: without a
    /// server NetworkManager ends the same way.
    login: bool,
    /// Why the device failed, as NetworkManager numbers it.
    reason: u32,
}

impl Watch {
    fn look(&mut self, bus: &Bus, interface: &str) {
        for message in self.states.by_ref() {
            const GETTING_ADDRESS: u32 = 70;
            if let Ok((new, _, reason)) = message.body().deserialize::<(u32, u32, u32)>() {
                // What follows a failure is the next profile's.
                if self.reason == 0 {
                    self.signed_in |= new == GETTING_ADDRESS;
                    self.reason = if new == FAILED { reason } else { 0 };
                }
            }
        }
        for message in self.sign_ins.by_ref() {
            let body = message.body();
            let Ok((what, how)) = body.deserialize::<(&str, &str)>() else {
                continue;
            };
            let bad = how != "success";
            if bad && bus.is_about(&message, interface) {
                self.wrong_server |= what == "remote certificate verification";
                self.refused |= what == "completion";
            }
        }
    }

    fn error(&self) -> Error {
        const NO_SECRETS: u32 = 7;
        const NOT_FOUND: u32 = 53;
        match self.reason {
            _ if self.wrong_server => Error::ServerNotTrusted,
            _ if self.signed_in => Error::NoAddress,
            _ if self.refused => Error::Refused,
            NO_SECRETS if !self.login => Error::Refused,
            NOT_FOUND => Error::NetworkNotFound(String::new()),
            _ => Error::TimedOut,
        }
    }
}

fn is_gone(error: &Error) -> bool {
    matches!(error, Error::NetworkManager(name) if name == GONE)
}

fn remove_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(Error::Certificates("the file cannot be removed"))
        }
        _ => Ok(()),
    }
}
