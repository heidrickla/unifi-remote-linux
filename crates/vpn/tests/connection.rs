//! When it connects, waits, comes back and ends, with a machine whose clock and network the test
//! sets and the invented servers. What happens in the kernel is tested by `vm/`.

use account::{Account, Accounts, Caller, Error, MasterKey, Owner, Platform, SiteId, Start, Step};
use mock_console::{Fault, Kind, Mock};
use rustls::pki_types::CertificateDer;
use serde_json::{Value, json};
use std::{
    fs, io,
    net::{IpAddr, SocketAddr, TcpStream},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use vpn::{Dns, Event, Peer, Phase, Reason, Request, System, Traffic, Tunnel, Vpn};

const KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const OTHER_KEY: &str = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=";
const ALICE: Caller = Caller {
    uid: 1000,
    administrator: false,
};

struct Fake {
    mock: Arc<Mock>,
    now: Mutex<Now>,
}

struct Now {
    network: Vec<String>,
    asleep: Duration,
    addresses: Vec<SocketAddr>,
    /// The servers that answer.
    alive: Vec<SocketAddr>,
    gateway: bool,
    configured: Vec<(Tunnel, SocketAddr)>,
    interface: bool,
    held: bool,
    handshake: Option<(i64, i64)>,
    asked_held: Vec<bool>,
    gateway_asked: usize,
    refuse: Option<Reason>,
    /// The kernel answers with errors.
    broken: bool,
}

impl Fake {
    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl System for Fake {
    fn uptime(&self) -> Duration {
        self.mock.clock().uptime()
    }
    fn awake(&self) -> Duration {
        self.uptime() - self.now().asleep
    }
    fn wall(&self) -> i64 {
        self.mock.clock().wall_ms() / 1000
    }
    fn network(&self) -> Vec<String> {
        self.now().network.clone()
    }
    fn resolve(&self, _: &Tunnel, held: bool) -> Vec<SocketAddr> {
        self.now().asked_held.push(held);
        self.now().addresses.clone()
    }
    fn configure(&self, tunnel: &Tunnel, server: SocketAddr) -> Result<(), Reason> {
        let mut now = self.now();
        if let Some(reason) = &now.refuse {
            return Err(reason.clone());
        }
        now.configured.push((tunnel.clone(), server));
        now.interface = true;
        now.handshake = None;
        Ok(())
    }
    fn hold(&self, _: &Tunnel, _: SocketAddr) -> Result<Dns, Reason> {
        if self.now().broken {
            return Err(Reason::Kernel("anything", "busy".into()));
        }
        self.now().held = true;
        Ok(Dns::Set)
    }
    fn peer(&self) -> Result<Option<Peer>, Reason> {
        let wall = self.wall();
        let mut now = self.now();
        if now.broken {
            return Err(Reason::Kernel("anything", "busy".into()));
        }
        let server = now.configured.last().map(|(_, server)| *server);
        // Like WireGuard: a new handshake every two minutes while the server answers.
        let old = now.handshake.is_none_or(|(at, _)| wall - at >= 120);
        if old && server.is_some_and(|server| now.alive.contains(&server)) {
            now.handshake = Some((wall, 0));
        }
        let handshake = now.handshake;
        Ok(now.interface.then_some(Peer {
            handshake,
            ..Peer::default()
        }))
    }
    fn ask_gateway(&self, _: IpAddr) -> bool {
        self.now().gateway_asked += 1;
        self.now().gateway
    }
    fn remove(&self) -> Result<(), Reason> {
        let mut now = self.now();
        now.interface = false;
        now.held = false;
        Ok(())
    }
}

struct Servers(Arc<Mock>);

impl Platform for Servers {
    fn connect(&self, host: &str, port: u16, _: Duration) -> io::Result<TcpStream> {
        self.0.connect(host, port)
    }
    fn wall_ms(&self) -> i64 {
        self.0.clock().wall_ms()
    }
    fn uptime(&self) -> Duration {
        self.0.clock().uptime()
    }
    fn extra_roots(&self) -> Vec<CertificateDer<'static>> {
        vec![self.0.root()]
    }
}

struct Setup {
    mock: Arc<Mock>,
    fake: Arc<Fake>,
    folder: PathBuf,
    account: Arc<Account>,
    owner: Owner,
    site: SiteId,
    vpn: Vpn,
}

fn server(number: u8) -> SocketAddr {
    ([198, 51, 100, number], 51820).into()
}

fn seconds(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

impl Setup {
    fn new() -> Self {
        Self::of(Owner::User(1000), Kind::Organization)
    }

    fn of(owner: Owner, kind: Kind) -> Self {
        let mock = Arc::new(Mock::start());
        let link = mock.world(|world| {
            let change = json!({
                "server": {"server_endpoint": "vpn.example:51820", "server_public_key": KEY,
                    "gateway_ip": "10.9.0.1", "dns": ["10.9.0.1"], "subnets": ["10.9.0.0/24"]},
                "client": {"private_key": KEY, "address": "10.9.0.2/32"},
            });
            world.change_vpn(kind, &change);
            match kind {
                Kind::Organization => world.organization_link(true),
                Kind::Console => world.console_link(|_| {}),
            }
        });
        let key = MasterKey::generate().unwrap();
        let unique: String = key.expose()[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let folder = std::env::temp_dir().join(format!("uur-vpn-test-{unique}"));
        let accounts = Accounts::new(folder.clone(), Arc::new(Servers(mock.clone())));
        let caller = Caller {
            uid: 1000,
            administrator: owner == Owner::Machine,
        };
        let account = accounts.unlock(caller, owner, &key).unwrap();
        let Step::Done { site } = account.sign_in(Start::Link(&link)).unwrap() else {
            panic!("a link with its code is enough");
        };
        let fake = Arc::new(Fake {
            mock: mock.clone(),
            now: Mutex::new(Now {
                network: vec!["home".into()],
                asleep: Duration::ZERO,
                addresses: vec![server(1)],
                alive: vec![server(1)],
                gateway: true,
                configured: Vec::new(),
                interface: true,
                held: true,
                handshake: None,
                asked_held: Vec::new(),
                gateway_asked: 0,
                refuse: None,
                broken: false,
            }),
        });
        let vpn = Vpn::new(fake.clone()).unwrap();
        assert!(
            !fake.now().interface && !fake.now().held,
            "leftovers are gone"
        );
        Self {
            mock,
            fake,
            folder,
            account,
            owner,
            site,
            vpn,
        }
    }

    fn request(&self, unattended: bool) -> Request {
        Request {
            site: self.site.clone(),
            vpn: if self.site.0.contains("console") {
                "v9"
            } else {
                "v1"
            }
            .into(),
            traffic: None,
            mtu: None,
            unattended,
        }
    }

    fn connect(&self, unattended: bool) -> Result<(), Reason> {
        let request = self.request(unattended);
        self.vpn.connect(&self.account, self.owner, request)
    }

    fn connected() -> Self {
        let setup = Self::new();
        setup.connect(false).unwrap();
        setup.pass(1);
        setup.is(Phase::Connected, None);
        setup
    }

    /// Lets time pass the way the service's loop does.
    fn pass(&self, time: u64) {
        self.vpn.run_due();
        let end = self.fake.uptime() + seconds(time);
        while self.fake.uptime() < end {
            let left = end - self.fake.uptime();
            let step = self.vpn.next_due().unwrap_or(left).min(left);
            self.mock
                .clock()
                .advance(step.max(Duration::from_millis(1)));
            self.vpn.run_due();
        }
    }

    #[track_caller]
    fn is(&self, phase: Phase, reason: Option<&str>) {
        let status = self.vpn.status();
        assert_eq!((status.phase, status.reason), (phase, reason), "{status:?}");
        // Whatever happens: held while a connection is wanted that has worked, and only then.
        let held = matches!(phase, Phase::Connected | Phase::Reconnecting);
        assert_eq!(self.fake.now().held, held, "{status:?}");
    }

    fn tries(&self) -> usize {
        self.fake.now().configured.len()
    }

    fn change(&self, change: Value) {
        let kind = Kind::Organization;
        self.mock.world(|world| world.change_vpn(kind, &change));
        self.mock.clock().advance(seconds(11));
        self.account.refresh(&self.site).unwrap();
        self.vpn.run_due();
    }

    fn mfa(&self) {
        self.mock
            .world(|world| world.change_vpn(Kind::Organization, &json!({"mfa": true})));
        self.mock.clock().advance(seconds(11));
        self.account.refresh(&self.site).unwrap();
    }

    fn sign_in(&self) -> Result<(), Reason> {
        let link = self.mock.world(|world| world.vpn_link());
        self.vpn.answer(ALICE, &link)
    }

    fn preshared(&self) -> bool {
        let now = self.fake.now();
        now.configured
            .last()
            .is_some_and(|(t, _)| t.preshared.is_some())
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

#[test]
fn connects_after_the_first_handshake_and_not_before() {
    let setup = Setup::new();
    setup.fake.now().alive.clear();
    setup.connect(false).unwrap();
    setup.pass(10);
    setup.is(Phase::Connecting, None);
    setup.fake.now().alive = vec![server(1)];
    setup.pass(1);
    setup.is(Phase::Connected, None);
    let status = setup.vpn.status();
    assert_eq!((status.all_traffic, status.dns), (true, Dns::Set));
    assert!(status.message.contains("IPv6 is held back"), "{status:?}");
    let phases: Vec<_> = setup
        .vpn
        .take_events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Changed { status } => Some(status.phase),
            _ => None,
        })
        .collect();
    assert_eq!(phases, [Phase::Connecting, Phase::Connected]);
    setup.vpn.disconnect(ALICE).unwrap();
    setup.is(Phase::Off, Some("disconnected"));
    assert_eq!(setup.vpn.next_due(), None);
}

#[test]
fn a_person_is_told_when_no_address_of_the_server_answers() {
    let setup = Setup::new();
    setup.fake.now().alive.clear();
    setup.fake.now().addresses = vec![server(1), server(2)];
    setup.connect(false).unwrap();
    setup.pass(29);
    setup.is(Phase::Connecting, None);
    setup.pass(2);
    setup.is(Phase::Off, Some("no_answer"));
    let tried: Vec<_> = setup
        .fake
        .now()
        .configured
        .iter()
        .map(|(_, s)| *s)
        .collect();
    assert_eq!(tried, [server(1), server(2)]);
}

#[test]
fn the_second_address_is_used_when_the_first_is_silent() {
    let setup = Setup::new();
    setup.fake.now().alive = vec![server(2)];
    setup.fake.now().addresses = vec![server(1), server(2)];
    setup.connect(false).unwrap();
    setup.pass(16);
    setup.is(Phase::Connected, None);
    assert_eq!(setup.vpn.status().server, Some(server(2)));
    // Next time it comes first, and the silent one costs no time.
    setup.fake.now().network = vec!["cafe".into()];
    setup.pass(6);
    setup.is(Phase::Connected, None);
    assert_eq!(setup.vpn.status().server, Some(server(2)));
}

#[test]
fn an_outage_holds_the_traffic_and_tries_with_growing_pauses() {
    let setup = Setup::connected();
    setup.pass(100);
    setup.fake.now().alive.clear();
    let before = setup.tries();
    setup.pass(200);
    setup.is(Phase::Reconnecting, Some("outage"));
    // 15 s for each try and 5, 10, 20, 40, 80, 160, 300, 300 .. s between them.
    setup.pass(3600);
    let tries = setup.tries() - before;
    assert!((13..=17).contains(&tries), "{tries} tries in an hour");
    setup.is(Phase::Reconnecting, Some("outage"));
    assert!(setup.fake.now().asked_held.last().unwrap());
    // The server comes back during a pause, and WireGuard finds it before the next try.
    setup.fake.now().alive = vec![server(1)];
    setup.pass(6);
    setup.is(Phase::Connected, None);
}

#[test]
fn a_new_network_or_a_wake_up_is_tried_at_once() {
    let setup = Setup::connected();
    setup.fake.now().alive.clear();
    setup.pass(1500);
    setup.is(Phase::Reconnecting, Some("outage"));
    for change in ["network", "sleep"] {
        let before = setup.tries();
        match change {
            "network" => setup.fake.now().network = vec!["cafe".into()],
            _ => {
                setup.mock.clock().advance(seconds(3600));
                setup.fake.now().asleep += seconds(3600);
            }
        }
        setup.pass(6);
        assert_eq!(setup.tries(), before + 1, "{change}");
    }
    setup.fake.now().alive = vec![server(1)];
    setup.pass(6);
    setup.is(Phase::Connected, None);
    let before = setup.tries();
    setup.fake.now().network = vec!["home".into()];
    setup.pass(6);
    setup.is(Phase::Connected, None);
    assert_eq!(
        setup.tries(),
        before + 1,
        "also while it still seemed to work"
    );
}

#[test]
fn nothing_is_counted_without_a_network() {
    let setup = Setup::connected();
    setup.fake.now().network.clear();
    setup.fake.now().alive.clear();
    setup.pass(3600);
    setup.is(Phase::Reconnecting, Some("no_network"));
    assert_eq!(setup.tries(), 1);
    setup.fake.now().network = vec!["home".into()];
    setup.fake.now().alive = vec![server(1)];
    setup.pass(6);
    setup.is(Phase::Connected, None);
}

#[test]
fn a_silent_gateway_reconnects_once_and_never_in_a_loop() {
    let setup = Setup::connected();
    setup.pass(100);
    assert!(setup.fake.now().gateway_asked >= 9);
    setup.fake.now().gateway = false;
    setup.pass(3600);
    assert_eq!(setup.tries(), 2);
    setup.is(Phase::Connected, None);
    // One that never answered says nothing.
    let setup = Setup::new();
    setup.fake.now().gateway = false;
    setup.connect(false).unwrap();
    setup.pass(600);
    assert_eq!(setup.tries(), 1);
}

#[test]
fn a_tunnel_that_fails_again_and_again_is_not_hurried() {
    let setup = Setup::connected();
    let before = setup.tries();
    for _ in 0..20 {
        // Somebody removes the interface each time it is up.
        setup.fake.now().interface = false;
        setup.pass(30);
    }
    let tries = setup.tries() - before;
    assert!(tries <= 8, "{tries} tries in ten minutes");
}

#[test]
fn an_error_of_the_kernel_does_not_let_traffic_out() {
    let setup = Setup::connected();
    setup.pass(100);
    setup.fake.now().broken = true;
    setup.pass(300);
    setup.is(Phase::Reconnecting, Some("outage"));
    setup.fake.now().broken = false;
    setup.pass(120);
    setup.is(Phase::Connected, None);
}

#[test]
fn unattended_waits_for_the_network_and_the_server() {
    let setup = Setup::of(Owner::Machine, Kind::Organization);
    setup.fake.now().network.clear();
    setup.fake.now().addresses.clear();
    setup.fake.now().alive.clear();
    setup.connect(true).unwrap();
    setup.pass(60);
    setup.is(Phase::Connecting, Some("no_network"));
    setup.fake.now().network = vec!["lan".into()];
    setup.pass(60);
    setup.is(Phase::Connecting, Some("server_unknown"));
    setup.fake.now().addresses = vec![server(1)];
    setup.pass(300);
    setup.is(Phase::Connecting, Some("no_answer"));
    setup.fake.now().alive = vec![server(1)];
    setup.pass(400);
    setup.is(Phase::Connected, None);
}

#[test]
fn what_waiting_does_not_mend_ends_it() {
    for reason in [Reason::NoWireguard, Reason::NotRoot, Reason::NameTaken] {
        let setup = Setup::of(Owner::Machine, Kind::Organization);
        setup.fake.now().refuse = Some(reason.clone());
        setup.connect(true).unwrap();
        setup.pass(1);
        setup.is(Phase::Off, Some(reason.code()));
    }
}

#[test]
fn the_credential_decides_whether_it_may_run() {
    let refused = [
        (json!({"enable": false}), "paused"),
        (json!({"deleted": true}), "deleted"),
        (
            json!({"exceptions": ["CODE_IDENTITY_VPN_PAUSED"]}),
            "paused",
        ),
        (
            json!({"exceptions": ["CODE_VPN_IP_RUN_OUT"]}),
            "addresses_used_up",
        ),
        (json!({"groups": []}), "not_offered"),
        (json!({"server_endpoint": ""}), "broken"),
    ];
    for (change, reason) in refused {
        let setup = Setup::connected();
        setup.change(json!({"server": change}));
        setup.is(Phase::Off, Some(reason));
        assert_eq!(setup.connect(false).unwrap_err().code(), reason);
    }
    let setup = Setup::connected();
    setup.change(json!({"server": {"exceptions": ["CODE_IDENTITY_VPN_NO_PUBLIC_IP"]}}));
    setup.is(Phase::Connected, None);
    let health = json!({"available": true, "running": false, "configured": true});
    setup.change(json!({"server": {"health": health}}));
    setup.is(Phase::Connected, None);
    setup.vpn.disconnect(ALICE).unwrap();
    assert_eq!(setup.connect(false), Err(Reason::NotRunning));
}

#[test]
fn a_changed_server_reconnects_without_letting_traffic_out() {
    let setup = Setup::connected();
    setup.fake.now().addresses = vec![server(9)];
    setup.fake.now().alive = vec![server(9)];
    setup.change(json!({"server": {"server_endpoint": "new.example:51820"}}));
    assert!(setup.fake.now().held);
    setup.pass(1);
    setup.is(Phase::Connected, None);
    assert_eq!(setup.vpn.status().server, Some(server(9)));
    let before = setup.tries();
    setup.change(json!({"server": {"location": "elsewhere"}}));
    setup.pass(1);
    assert_eq!(setup.tries(), before, "a change that does not matter");
}

#[test]
fn the_end_of_the_sign_in_and_another_person_end_it() {
    let setup = Setup::connected();
    setup.account.sign_out(&setup.site).unwrap();
    setup.pass(6);
    setup.is(Phase::Off, Some("account"));

    let setup = Setup::connected();
    let link = setup.mock.world(|world| {
        world.change(|world| {
            for user in world.user.values_mut() {
                user["user_id"] = "user-0002".into();
            }
        });
        world.organization_link(true)
    });
    setup.account.sign_in(Start::Link(&link)).unwrap();
    setup.pass(6);
    setup.is(Phase::Off, Some("other_person"));
}

#[test]
fn a_vpn_belongs_to_who_connected_it() {
    let setup = Setup::connected();
    let bob = Caller {
        uid: 1001,
        administrator: false,
    };
    assert_eq!(setup.vpn.disconnect(bob), Err(Reason::NotAllowed));
    assert_eq!(setup.vpn.renew(bob), Err(Reason::NotAllowed));
    let request = setup.request(false);
    let taken = setup
        .vpn
        .connect(&setup.account, Owner::User(1001), request);
    assert_eq!(taken, Err(Reason::InUse));
    setup.is(Phase::Connected, None);
    let root = Caller {
        uid: 0,
        administrator: true,
    };
    setup.vpn.disconnect(root).unwrap();
    assert_eq!(setup.vpn.disconnect(root), Err(Reason::NotConnected));
}

#[test]
fn on_a_single_console_the_site_alone_can_go_through() {
    let setup = Setup::of(Owner::User(1000), Kind::Console);
    let mut request = setup.request(false);
    request.traffic = Some(Traffic::Site);
    setup
        .vpn
        .connect(&setup.account, setup.owner, request)
        .unwrap();
    setup.pass(1);
    let status = setup.vpn.status();
    assert_eq!(
        (status.phase, status.all_traffic),
        (Phase::Connected, false)
    );
}

// ---- Sessions with MFA ----

#[test]
fn mfa_asks_for_a_browser_then_connects_with_the_key_of_the_session() {
    let setup = Setup::new();
    setup.mfa();
    assert_eq!(setup.sign_in(), Err(Reason::NoSignInWaiting));
    setup.connect(false).unwrap();
    setup.pass(1);
    setup.is(Phase::SignIn, None);
    let events = setup.vpn.take_events();
    let asks = |event: &&Event| matches!(event, Event::SignIn { .. });
    assert_eq!(events.iter().filter(asks).count(), 1);
    assert!(events.iter().any(
        |event| matches!(event, Event::SignIn { url, .. } if url.contains("purpose=vpn_session"))
    ));
    assert_eq!(
        setup.vpn.answer(ALICE, "nonsense"),
        Err(Reason::NotAVpnLink)
    );
    let link = setup.mock.world(|world| world.vpn_link());
    let other = link.replace("acme-test", "other-org");
    assert_eq!(setup.vpn.answer(ALICE, &other), Err(Reason::OtherHub));
    let wrong = format!("{link}x");
    assert!(matches!(
        setup.vpn.answer(ALICE, &wrong),
        Err(Reason::Account(_))
    ));
    // After all that the right link still counts.
    setup.vpn.answer(ALICE, &link).unwrap();
    setup.pass(1);
    setup.is(Phase::Connected, None);
    assert!(setup.preshared());
    let sent = setup.mock.seen("/vpn/session");
    for request in &sent {
        assert!(!request.header("x-identity-sig").is_empty());
        assert!(
            request
                .header("user-agent")
                .starts_with("unifi-remote-linux/")
        );
        assert_eq!(request.header("client-type"), "unifi-remote-linux");
    }
    // The key is in no event and no status.
    let key = setup
        .mock
        .world(|world| world.vpn.active.clone().unwrap().preshared);
    let said = format!("{:?} {:?}", setup.vpn.take_events(), setup.vpn.status());
    assert!(!said.contains(&key));

    // The session is still good, so connecting again asks nobody, not even unattended.
    setup.vpn.disconnect(ALICE).unwrap();
    setup.connect(true).unwrap();
    setup.pass(1);
    setup.is(Phase::Connected, None);
}

#[test]
fn nobody_signing_in_ends_the_wait() {
    let setup = Setup::new();
    setup.mfa();
    setup.connect(false).unwrap();
    setup.pass(14 * 60);
    setup.is(Phase::SignIn, None);
    setup.pass(2 * 60);
    setup.is(Phase::Off, Some("sign_in_timed_out"));
    assert_eq!(setup.tries(), 0);
}

#[test]
fn unattended_says_that_mfa_needs_a_person_and_does_not_retry() {
    for (owner, reason) in [
        (Owner::Machine, "mfa_unattended"),
        (Owner::User(1000), "sign_in_to_connect"),
    ] {
        let setup = Setup::of(owner, Kind::Organization);
        setup.mfa();
        assert_eq!(setup.connect(true).unwrap_err().code(), reason);
        setup.pass(3600);
        assert_eq!(setup.mock.seen("/vpn/session").len(), 0);
        assert_eq!(setup.tries(), 0);
        // With a session that is over it is the same, after one question to the hub.
        setup.connect(false).unwrap();
        setup.pass(1);
        let link = setup.mock.world(|world| world.vpn_link());
        let caller = Caller {
            uid: 1000,
            administrator: true,
        };
        setup.vpn.answer(caller, &link).unwrap();
        setup.vpn.disconnect(caller).unwrap();
        setup.mock.world(|world| world.vpn.active = None);
        setup.connect(true).unwrap();
        setup.pass(3600);
        setup.is(Phase::Off, Some(reason));
        assert_eq!(setup.mock.seen("/vpn/session/status").len(), 1);
    }
}

#[test]
fn a_session_warns_can_be_renewed_and_ends() {
    let setup = Setup::new();
    setup.mfa();
    setup.mock.world(|world| world.vpn.seconds = 3600);
    setup.connect(false).unwrap();
    setup.pass(1);
    setup.sign_in().unwrap();
    setup.pass(1700);
    setup.vpn.take_events();
    setup.pass(200);
    let soon = |event: &Event| matches!(event, Event::SessionEndsSoon { .. });
    assert_eq!(
        setup.vpn.take_events().iter().filter(|e| soon(e)).count(),
        1
    );
    let id = setup
        .mock
        .world(|world| world.vpn.active.clone().unwrap().id);
    setup.vpn.renew(ALICE).unwrap();
    setup.is(Phase::Connected, None);
    let before = setup.tries();
    setup.sign_in().unwrap();
    setup.pass(1);
    setup.is(Phase::Connected, None);
    assert_eq!(setup.tries(), before + 1, "a new key needs a new handshake");
    let now = setup
        .mock
        .world(|world| world.vpn.active.clone().unwrap().id);
    assert_eq!(now, id, "renewed, not replaced");
    // Nobody renews the second time.
    setup.pass(3700);
    setup.is(Phase::Off, Some("session_ended"));
    setup.pass(3600);
    assert!(setup.connect(true).is_err());
    // A new sign-in connects by itself.
    setup.connect(false).unwrap();
    setup.pass(1);
    setup.sign_in().unwrap();
    setup.pass(1);
    setup.is(Phase::Connected, None);
}

#[test]
fn a_refused_renewal_opens_a_new_session_and_a_conflict_ends_the_other() {
    let setup = Setup::new();
    setup.mfa();
    setup.mock.world(|world| world.other_vpn_session());
    setup.connect(false).unwrap();
    setup.pass(1);
    setup.sign_in().unwrap();
    setup.pass(1);
    setup.is(Phase::Connected, None);
    let of = || setup.mock.world(|world| world.vpn.active.clone().unwrap());
    assert_ne!(of().credential, "cred-other");
    let first = of().id;
    setup.mock.world(|world| world.vpn.no_renewal = true);
    setup.vpn.renew(ALICE).unwrap();
    setup.sign_in().unwrap();
    assert_ne!(of().id, first);

    // If the conflict stays, it is reported and not fought over.
    setup.vpn.renew(ALICE).unwrap();
    let conflict = Fault::Code(409, mock_console::codes::VPN_CONFLICT.into());
    setup.mock.fail("/vpn/session", 100, conflict);
    let before = setup.mock.seen("/vpn/session").len();
    assert!(matches!(setup.sign_in(), Err(Reason::Account(_))));
    assert!(setup.mock.seen("/vpn/session").len() - before <= 5);
}

#[test]
fn an_outage_asks_the_hub_whether_the_session_still_counts() {
    let setup = Setup::new();
    setup.mfa();
    setup.connect(false).unwrap();
    setup.pass(1);
    setup.sign_in().unwrap();
    setup.pass(100);
    setup.fake.now().alive.clear();
    setup.mock.fail("/vpn/session/status", 3, Fault::Cut);
    setup.pass(230);
    setup.is(Phase::Reconnecting, Some("outage"));
    setup.mock.heal();
    setup.mock.world(|world| world.vpn.active = None);
    setup.pass(400);
    setup.is(Phase::Off, Some("session_ended"));
}

#[test]
fn switching_mfa_on_ends_the_tunnel_and_off_forgets_the_session() {
    let setup = Setup::connected();
    setup.change(json!({"mfa": true}));
    setup.is(Phase::Off, Some("sign_in_to_connect"));
    setup.connect(false).unwrap();
    setup.pass(1);
    setup.sign_in().unwrap();
    setup.pass(1);
    assert!(setup.preshared());
    setup.change(json!({"mfa": false}));
    setup.pass(1);
    setup.is(Phase::Connected, None);
    assert!(!setup.preshared());
    assert_eq!(setup.account.vpn_session(&setup.site), Ok(None));
}

#[test]
fn a_session_with_a_key_of_the_wrong_length_is_reported() {
    let setup = Setup::new();
    setup.mfa();
    setup
        .mock
        .world(|world| world.vpn.preshared = Some(OTHER_KEY[..40].into()));
    setup.connect(false).unwrap();
    setup.pass(1);
    assert_eq!(setup.sign_in(), Err(Reason::SessionDamaged));
    setup.is(Phase::SignIn, None);
    assert_eq!(setup.tries(), 0);
}

#[test]
fn a_hub_that_cannot_be_asked_does_not_connect_a_person() {
    let setup = Setup::new();
    setup.mfa();
    setup.mock.fail("/identity_provider/url", 1, Fault::Cut);
    setup.connect(false).unwrap();
    setup.pass(1);
    setup.is(Phase::Off, Some("account"));
    let told = setup.vpn.status().message;
    let hub = Error::Unreachable("acme-test.ui.direct".into()).to_string();
    assert_eq!(told, hub);
}
