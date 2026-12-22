//! The control socket: who may ask for what, and the answers.

use crate::{
    caller::{CONNECT, Caller, MANAGE, Refusal},
    choices::{Access, Tunnel},
    core::{Core, only, spawn},
    hands::Role,
    networks,
    signal::lock,
    status,
    wire::{Lines, answer, with},
};
use account::{Account, Answer, Link, MasterKey, Owner, Secret, SiteId, Start, Step};
use nix::{
    poll::{PollFd, PollFlags, PollTimeout, poll},
    sys::socket::{getsockopt, sockopt::PeerCredentials},
};
use nm::{Interrupt, Kind, Who};
use proto::strict;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use share::Silence;
use std::{
    fs, io,
    net::Ipv4Addr,
    os::{
        fd::AsFd,
        unix::{
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
        },
    },
    path::Path,
    sync::Arc,
    thread::sleep,
    time::{Duration, Instant},
};
use trust::Managed;

const CONNECTIONS: usize = 64;

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "command",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Request {
    Status,
    /// Answers with the status now and again after every change, until the caller hangs up.
    Watch,
    /// The key for the caller's own stored sign-ins, from their keyring, in base64.
    Unlock {
        key: Secret,
    },
    /// Begins a sign-in with a link, an organization's name, or a site whose sign-in has ended.
    Login {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        link: Option<Secret>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        organization: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        site: Option<SiteId>,
        #[serde(default)]
        computer: bool,
    },
    /// What the last step asked for.
    Answer {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<Secret>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        username: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        password: Option<Secret>,
        #[serde(default)]
        computer: bool,
    },
    /// A link a browser came back with, whatever it belongs to.
    Return {
        link: Secret,
        #[serde(default)]
        computer: bool,
    },
    CancelLogin {
        #[serde(default)]
        computer: bool,
    },
    Logout {
        site: SiteId,
        #[serde(default)]
        computer: bool,
    },
    Refresh {
        site: SiteId,
        #[serde(default)]
        computer: bool,
    },
    TrustConsole {
        address: Ipv4Addr,
        #[serde(default)]
        computer: bool,
    },
    /// Connects one VPN, or with `split` only what the administrator sends through them.
    VpnConnect {
        site: SiteId,
        /// Not needed when the site has one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        vpn: Option<String>,
        #[serde(default)]
        split: bool,
        /// Where a single console leaves the choice: all traffic, or only the site's networks.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        everything: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mtu: Option<u32>,
        #[serde(default)]
        computer: bool,
    },
    VpnDisconnect,
    /// Asks for a new sign-in before the session ends.
    VpnRenew {
        #[serde(default)]
        computer: bool,
    },
    /// Joins a WiFi network of a site, the best one without a name. Answers `inUse` where that would
    /// cut another connection; only a person can say `interrupt`.
    WifiJoin {
        site: SiteId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default)]
        interrupt: bool,
        #[serde(default)]
        computer: bool,
    },
    WifiLeave {
        site: SiteId,
        #[serde(default)]
        computer: bool,
    },
    /// Signs in on every wired port. One that is in use waits for its next connection, unless
    /// `interrupt` says otherwise.
    WiredOn {
        site: SiteId,
        #[serde(default)]
        interrupt: bool,
        #[serde(default)]
        computer: bool,
    },
    WiredOff {
        site: SiteId,
        #[serde(default)]
        computer: bool,
    },
    /// Connects a drive and keeps it connected. `access` says who may use the files of the
    /// computer's own drives.
    DriveMount {
        site: SiteId,
        drive: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        access: Option<Access>,
        #[serde(default)]
        computer: bool,
    },
    DriveUnmount {
        site: SiteId,
        drive: String,
        #[serde(default)]
        computer: bool,
    },
    /// Installs a certificate authority that a site offers, the one with this fingerprint. An
    /// administrator confirms it each time.
    CertificateInstall {
        site: SiteId,
        sha256: String,
        #[serde(default)]
        computer: bool,
    },
    CertificateRemove {
        site: SiteId,
        #[serde(default)]
        computer: bool,
    },
    /// Whether sites may ask to see the caller's screen, and what it means when nobody answers.
    ScreenSharing {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        silence: Option<Silence>,
    },
    /// Ends what a viewer sees, or refuses what it asks.
    ScreenSharingStop,
    /// Takes the mouse and the keyboard back. A viewer gets them only through a question.
    ScreenSharingControl {
        on: bool,
    },
    /// From now on the service asks on this connection, and the caller answers.
    Attach {
        role: Role,
    },
}

/// Makes the socket. Anyone may connect; each request is checked against who asks.
pub fn listen(path: &Path) -> io::Result<UnixListener> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    if UnixStream::connect(path).is_ok() {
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

pub fn run(core: &Arc<Core>, listener: &UnixListener) {
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(stream) => stream,
            Err(error) => {
                log::warn!("control socket: {error}");
                sleep(Duration::from_secs(1));
                continue;
            }
        };
        {
            let mut callers = lock(&core.callers);
            if callers.0 >= CONNECTIONS {
                continue;
            }
            callers.0 += 1;
        }
        let served = core.clone();
        let started = spawn("caller", move || {
            if let Err(error) = converse(&served, stream) {
                log::debug!("control socket: {error}");
            }
            hung_up(&served);
        });
        if let Err(error) = started {
            log::warn!("control socket: {error}");
            hung_up(core);
        }
    }
}

fn hung_up(core: &Core) {
    let mut callers = lock(&core.callers);
    *callers = (callers.0 - 1, Instant::now());
}

fn converse(core: &Arc<Core>, stream: UnixStream) -> io::Result<()> {
    let peer = getsockopt(&stream, PeerCredentials)?;
    let caller = Caller::new(peer.uid(), peer.gid(), Some(peer.pid()));
    let mut lines = Lines::from_anyone(stream);
    while let Some(line) = lines.read()? {
        let request = match strict::parse::<Request>(&line) {
            Ok(request) => request,
            Err(_) => {
                let words = "The service did not understand this.";
                lines.write(&answer(Err(Refusal::new("badRequest", words))))?;
                continue;
            }
        };
        match request {
            Request::Watch => return watch(core, &caller, &lines),
            Request::Attach { role } => return attach(core, &caller, role, lines),
            _ => lines.write(&answer(carry_out(core, &caller, request)))?,
        }
    }
    Ok(())
}

/// Whether the other end hung up, or said something, within this time.
fn stirs(lines: &Lines, wanted: PollFlags, limit: Duration) -> bool {
    let limit = PollTimeout::try_from(limit).unwrap_or(PollTimeout::MAX);
    let mut ends = [PollFd::new(lines.stream().as_fd(), wanted)];
    poll(&mut ends, limit).is_ok_and(|ready| ready > 0)
}

fn watch(core: &Core, caller: &Caller, lines: &Lines) -> io::Result<()> {
    let mut told = Map::new();
    loop {
        let seen = core.changed.now();
        let status = status::status(core, caller);
        if status != told {
            lines.write(&answer(Ok(with("status", &status))))?;
            told = status;
        }
        // Any word from the caller, or none, is the end. A counter that goes up is no change worth
        // a line at once.
        let end = Instant::now() + Duration::from_secs(5);
        while core.changed.now() == seen && Instant::now() < end {
            if stirs(lines, PollFlags::POLLIN, Duration::from_millis(200)) {
                return Ok(());
            }
        }
    }
}

/// Lends the connection to the service until either end lets go.
fn attach(core: &Arc<Core>, caller: &Caller, role: Role, lines: Lines) -> io::Result<()> {
    let owner = match role {
        Role::Drives if caller.uid.is_root() => Owner::Machine,
        _ => Owner::User(caller.uid.as_raw()),
    };
    if role == Role::Screen {
        return core.sharing.attach(core, owner, lines);
    }
    lines.write(&answer(Ok(Map::new())))?;
    let end = lines.stream().try_clone()?;
    let hand = core.hands.attach(owner, role, lines);
    core.changed.raise();
    if role == Role::Drives {
        core.drives.arrived(core, owner);
    }
    core.nudge(owner);
    // A closed end shows by itself. What the helper says is read by whoever asked it.
    let mut ends = [PollFd::new(end.as_fd(), PollFlags::empty())];
    while Arc::strong_count(&hand) > 1 {
        let limit = PollTimeout::from(1000u16);
        if poll(&mut ends, limit).is_ok_and(|ready| ready > 0) {
            break;
        }
    }
    core.hands.detach(owner, role, &hand);
    core.changed.raise();
    Ok(())
}

/// Whose account a request is about. Root has none of its own besides the computer's.
fn owner(caller: &Caller, computer: bool) -> Owner {
    if computer || caller.uid.is_root() {
        Owner::Machine
    } else {
        Owner::User(caller.uid.as_raw())
    }
}

/// Lets the caller at an owner's account. `action` is what polkit is asked about for their own; the
/// computer's always takes an administrator.
fn admit(
    caller: &Caller,
    computer: bool,
    action: Option<&str>,
) -> Result<(account::Caller, Owner), Refusal> {
    let owner = owner(caller, computer);
    match owner {
        Owner::Machine => caller.administers(Some(MANAGE))?,
        Owner::User(_) => {
            action.map_or(Ok(()), |action| caller.confirms(action, &[]))?;
        }
    }
    let administrator = owner == Owner::Machine;
    let uid = caller.uid.as_raw();
    Ok((account::Caller { uid, administrator }, owner))
}

fn carry_out(
    core: &Arc<Core>,
    caller: &Caller,
    request: Request,
) -> Result<Map<String, Value>, Refusal> {
    match request {
        Request::Status | Request::Watch | Request::Attach { .. } => {
            return Ok(with("status", status::status(core, caller)));
        }
        Request::Unlock { key } => {
            let bad = || Refusal::new("badRequest", "This is not a key.");
            let owner = Owner::User(caller.uid.as_raw());
            if caller.uid.is_root() {
                return Err(bad());
            }
            let key = {
                use base64::{Engine, prelude::BASE64_STANDARD};
                let bytes = BASE64_STANDARD.decode(key.expose()).map_err(|_| bad())?;
                MasterKey::from_bytes(&bytes).ok_or_else(bad)?
            };
            let uid = caller.uid.as_raw();
            let own = account::Caller {
                uid,
                administrator: false,
            };
            core.unlock(own, owner, &key)?;
        }
        Request::Login {
            link,
            organization,
            site,
            computer,
        } => {
            let start = match (&link, &organization, &site) {
                (Some(link), None, None) => Start::Link(link.expose()),
                (None, Some(name), None) => Start::Organization(name),
                (None, None, Some(site)) => Start::Again(site),
                _ => return Err(Refusal::new("badRequest", "Give a link, a name or a site.")),
            };
            may_begin(start)?;
            let (own, owner) = admit(caller, computer, None)?;
            let account = core.account(own, owner)?;
            return go_on(core, owner, account.sign_in(start));
        }
        Request::Answer {
            code,
            username,
            password,
            computer,
        } => {
            let given = match (&code, &username, &password) {
                (Some(code), None, None) => Answer::Code(code),
                (None, Some(username), Some(password)) => Answer::Password { username, password },
                _ => {
                    return Err(Refusal::new(
                        "badRequest",
                        "Give a code, or both of the others.",
                    ));
                }
            };
            let (own, owner) = admit(caller, computer, None)?;
            let account = core.account(own, owner)?;
            return go_on(core, owner, account.answer(given));
        }
        Request::Return { link, computer } => {
            let (own, owner) = admit(caller, computer, None)?;
            let account = core.account(own, owner)?;
            return match Link::parse(link.expose())? {
                Link::VpnSession { .. } => {
                    core.tunnels.answer(own, link.expose())?;
                    Ok(Map::new())
                }
                Link::Return { .. } => {
                    go_on(core, owner, account.answer(Answer::ReturnLink(&link)))
                }
                _ => Err(Refusal::new(
                    "badLink",
                    "This link does not belong to a sign-in that is waiting.",
                )),
            };
        }
        Request::CancelLogin { computer } => {
            let (own, owner) = admit(caller, computer, None)?;
            core.account(own, owner)?.cancel_sign_in();
            core.wait_for_step(owner, None);
        }
        Request::Logout { site, computer } => {
            let (own, owner) = admit(caller, computer, None)?;
            let account = core.account(own, owner)?;
            core.sharing.take_down(core, owner, &site);
            let how = account.sign_out(&site)?;
            core.attend(owner);
            return Ok(with("signedOut", how));
        }
        Request::Refresh { site, computer } => {
            let (own, owner) = admit(caller, computer, None)?;
            let how = core.account(own, owner)?.refresh(&site)?;
            core.nudge(owner);
            return Ok(with("refreshed", how));
        }
        Request::TrustConsole { address, computer } => {
            let (own, owner) = admit(caller, computer, None)?;
            core.trust_console(own, owner, address)?;
        }
        Request::VpnConnect {
            site,
            vpn,
            split,
            everything,
            mtu,
            computer,
        } => {
            let (own, owner) = admit(caller, computer, Some(CONNECT))?;
            let account = core.account(own, owner)?;
            let tunnel = if split {
                Tunnel::Split(split::Request {
                    site,
                    mtu,
                    unattended: false,
                })
            } else {
                Tunnel::Full(vpn::Request {
                    vpn: pick_vpn(&account, &site, vpn)?,
                    site,
                    traffic: everything.map(|all| match all {
                        true => vpn::Traffic::All,
                        false => vpn::Traffic::Site,
                    }),
                    mtu,
                    unattended: false,
                })
            };
            core.tunnels.connect(owner, &account, tunnel.clone())?;
            // What is on comes back after a restart, until somebody turns it off.
            let tunnel = Some(tunnel.unattended());
            core.kept
                .change(|choices| choices.owner(owner).vpn = tunnel)?;
        }
        Request::VpnDisconnect => {
            let runs = core.tunnels.runs_for();
            let own = Owner::User(caller.uid.as_raw());
            // Somebody else's takes an administrator. One's own never asks.
            let own = match runs {
                Some(whose) if whose != own => admit(caller, true, None)?.0,
                _ => admit(caller, false, None)?.0,
            };
            let done = core.tunnels.disconnect(own);
            if let Some(whose) = runs.or(Some(owner(caller, false))) {
                core.kept
                    .change(|choices| choices.owner(whose).vpn = None)?;
            }
            done?;
        }
        Request::VpnRenew { computer } => {
            let (own, _) = admit(caller, computer, None)?;
            core.tunnels.renew(own)?;
        }
        Request::WifiJoin {
            site,
            name,
            interrupt,
            computer,
        } => {
            let (own, owner) = admit(caller, computer, Some(CONNECT))?;
            let account = core.account(own, owner)?;
            let who = Who { owner, site };
            let joined =
                core.networks
                    .join(core, &account, &who, name.as_deref(), cutting(interrupt))?;
            let chosen = joined.clone();
            core.choose(&who.owner, &who.site, |site| site.wifi.insert(chosen))?;
            return Ok(with("joined", joined));
        }
        Request::WifiLeave { site, computer } => {
            let (_, owner) = admit(caller, computer, None)?;
            core.choose(&owner, &site, |site| site.wifi.clear())?;
            core.networks
                .leave(core, &Who { owner, site }, Kind::Wifi)?;
        }
        Request::WiredOn {
            site,
            interrupt,
            computer,
        } => {
            let (own, owner) = admit(caller, computer, Some(CONNECT))?;
            let account = core.account(own, owner)?;
            let who = Who { owner, site };
            let ports = core
                .networks
                .wire(core, &account, &who, cutting(interrupt))?;
            core.choose(&who.owner, &who.site, |site| site.wired = true)?;
            return Ok(with("ports", networks::told(&ports)));
        }
        Request::DriveMount {
            site,
            drive,
            access,
            computer,
        } => {
            let (own, owner) = admit(caller, computer, Some(CONNECT))?;
            let account = core.account(own, owner)?;
            if let Some(access) = access.filter(|_| owner == Owner::Machine) {
                core.kept.change(|choices| choices.access = access)?;
            }
            let mounted = core.drives.mount(core, owner, &account, &site, &drive)?;
            core.choose(&owner, &site, |site| site.drives.insert(drive))?;
            return Ok(with("mounted", mounted));
        }
        Request::DriveUnmount {
            site,
            drive,
            computer,
        } => {
            let (_, owner) = admit(caller, computer, None)?;
            let had = core.chosen(owner, &site).drives.contains(&drive);
            // First, or the service connects it again at once.
            core.choose(&owner, &site, |site| site.drives.remove(&drive))?;
            if let Err(refusal) = core.drives.unmount(core, owner, &site, &drive) {
                if had {
                    core.choose(&owner, &site, |site| site.drives.insert(drive))?;
                }
                return Err(refusal);
            }
        }
        Request::CertificateInstall {
            site,
            sha256,
            computer,
        } => {
            let (own, owner) = admit(caller, computer, None)?;
            let account = core.account(own, owner)?;
            let certificates = &core.certificates;
            certificates.install(core, caller, owner, &account, &site, &sha256)?;
        }
        Request::CertificateRemove { site, computer } => {
            let (_, owner) = admit(caller, computer, None)?;
            core.certificates.remove(core, owner, &site)?;
        }
        Request::ScreenSharing { on, silence } => {
            return core.sharing.set(core, owner(caller, false), on, silence);
        }
        Request::ScreenSharingStop => core.sharing.stop(core, owner(caller, false))?,
        Request::ScreenSharingControl { on: false } => {
            core.sharing.revoke_control(core, owner(caller, false))?;
        }
        Request::ScreenSharingControl { on: true } => {
            return Err(Refusal::new(
                "badRequest",
                "Only a viewer can ask for control, and only you can answer.",
            ));
        }
        Request::WiredOff { site, computer } => {
            let (_, owner) = admit(caller, computer, None)?;
            core.choose(&owner, &site, |site| site.wired = false)?;
            core.networks
                .leave(core, &Who { owner, site }, Kind::Wired)?;
        }
    }
    Ok(Map::new())
}

fn cutting(yes: bool) -> Interrupt {
    match yes {
        true => Interrupt::Yes,
        false => Interrupt::No,
    }
}

/// The VPN that was named, or the only one there is.
fn pick_vpn(account: &Account, site: &SiteId, vpn: Option<String>) -> Result<String, Refusal> {
    if let Some(vpn) = vpn {
        return Ok(vpn);
    }
    let mut all = account.credential(site)?.services().vpn;
    if all.len() > 1 {
        return Err(Refusal::new(
            "whichVpn",
            "This site has several VPNs. Say which one.",
        ));
    }
    let only = all.pop().ok_or(vpn::Reason::NotOffered)?;
    Ok(only.server.id)
}

/// Whether an administrator allows this sign-in, as far as it can be said before it was made.
fn may_begin(start: Start) -> Result<(), Refusal> {
    let managed = Managed::read().map_err(|error| Refusal::new("managed", error.to_string()))?;
    let allowed = match start {
        Start::Organization(name) => managed.allows(Some(name)),
        Start::Link(link) => match Link::parse(link)? {
            Link::Console(_) => managed.allows(None),
            // Which organization it is shows only once the hub was asked.
            _ => true,
        },
        Start::Again(_) => true,
    };
    if allowed {
        return Ok(());
    }
    Err(Refusal::new("managed", only(&managed)))
}

/// Tells the next step, once everything that follows from the last one is done.
fn go_on(
    core: &Arc<Core>,
    owner: Owner,
    step: account::Result<Step>,
) -> Result<Map<String, Value>, Refusal> {
    let step = step?;
    match &step {
        Step::Done { site } => {
            core.wait_for_step(owner, None);
            core.attend(owner);
            core.nudge(owner);
            core.still_there(owner, site)?;
        }
        _ => core.wait_for_step(owner, Some(step.clone())),
    }
    Ok(with("next", step))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn requests_read_as_documented() {
        let read = |value: Value| strict::parse::<Request>(&value.to_string());
        for good in [
            json!({"command": "status"}),
            json!({"command": "login", "organization": "acme"}),
            json!({"command": "login", "link": "identity-standard://x", "computer": true}),
            json!({"command": "answer", "code": "1234"}),
            json!({"command": "logout", "site": "std-1"}),
            json!({"command": "trustConsole", "address": "192.168.1.1"}),
            json!({"command": "attach", "role": "drives"}),
            json!({"command": "screenSharing", "on": true, "silence": "refuse"}),
            json!({"command": "screenSharingStop"}),
            json!({"command": "screenSharingControl", "on": false}),
            json!({"command": "vpnConnect", "site": "std-1", "split": true}),
            json!({"command": "vpnDisconnect"}),
            json!({"command": "wifiJoin", "site": "std-1", "name": "Office", "interrupt": true}),
            json!({"command": "wiredOff", "site": "std-1"}),
            json!({"command": "certificateInstall", "site": "std-1", "sha256": "ab"}),
            json!({"command": "driveMount", "site": "std-1", "drive": "d",
                "access": {"uid": 1000, "gid": 1000, "mode": 0o700}}),
        ] {
            assert!(read(good.clone()).is_ok(), "{good}");
        }
        for bad in [
            json!({"command": "logout"}),
            json!({"command": "attach", "role": "king"}),
            json!({"command": "screenSharing", "silence": "maybe"}),
            json!({"command": "format"}),
        ] {
            assert!(read(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn root_has_only_the_computers_account() {
        let root = Caller::new(0, 0, None);
        let sam = Caller::new(4242, 4242, None);
        assert_eq!(owner(&root, false), Owner::Machine);
        assert_eq!(owner(&sam, false), Owner::User(4242));
        assert_eq!(owner(&sam, true), Owner::Machine);
        assert_eq!(admit(&sam, true, None).unwrap_err().code, "notAllowed");
        let refused = admit(&sam, false, Some(CONNECT)).unwrap_err();
        assert_eq!(refused.code, "notConfirmed");
    }
}
