//! An account that talks to the invented servers.

use account::{Account, Accounts, Caller, Event, MasterKey, Owner, Platform, SiteId, Start, Step};
use mock_console::Mock;
use rustls::pki_types::CertificateDer;
use std::{
    fs, io,
    net::{Ipv4Addr, TcpStream},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

pub struct TestPlatform {
    pub mock: Arc<Mock>,
    pub gateways: Mutex<Vec<Ipv4Addr>>,
    /// Runs once when the library next asks for the time of day, which it does last in a sign-in.
    pub at_the_clock: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Platform for TestPlatform {
    fn connect(&self, host: &str, port: u16, _: Duration) -> io::Result<TcpStream> {
        self.mock.connect(host, port)
    }

    fn gateways(&self) -> Vec<Ipv4Addr> {
        self.gateways.lock().unwrap().clone()
    }

    fn wall_ms(&self) -> i64 {
        let act = self.at_the_clock.lock().unwrap().take();
        if let Some(act) = act {
            act();
        }
        self.mock.clock().wall_ms()
    }

    fn uptime(&self) -> Duration {
        self.mock.clock().uptime()
    }

    fn extra_roots(&self) -> Vec<CertificateDer<'static>> {
        vec![self.mock.root()]
    }

    fn device(&self) -> (String, String) {
        ("test-machine".into(), "Test Maker".into())
    }
}

/// The invented servers, a folder and one user's account in it.
pub struct Setup {
    pub mock: Arc<Mock>,
    pub platform: Arc<TestPlatform>,
    pub folder: PathBuf,
    pub key: MasterKey,
    pub accounts: Accounts,
    pub account: Arc<Account>,
}

pub const OWNER: Owner = Owner::User(4242);
pub const CALLER: Caller = Caller {
    uid: 4242,
    administrator: false,
};
pub const ORGANIZATION: &str = "std-org-0001";
pub const CONSOLE: &str = "std-console-0001";

impl Setup {
    pub fn new() -> Self {
        let mock = Arc::new(Mock::start());
        let platform = Arc::new(TestPlatform {
            mock: mock.clone(),
            gateways: Mutex::default(),
            at_the_clock: Mutex::default(),
        });
        let unique = MasterKey::generate().unwrap().expose()[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let folder = std::env::temp_dir().join(format!("uur-account-test-{unique}"));
        let key = MasterKey::generate().unwrap();
        let accounts = Accounts::new(folder.clone(), platform.clone());
        let account = accounts.unlock(CALLER, OWNER, &key).unwrap();
        Self {
            mock,
            platform,
            folder,
            key,
            accounts,
            account,
        }
    }

    /// Closes the account and opens it from its files, as after a restart.
    pub fn restart(&mut self) {
        self.accounts.lock(OWNER);
        self.account = self.accounts.unlock(CALLER, OWNER, &self.key).unwrap();
    }

    pub fn files(&self) -> PathBuf {
        self.folder.join(OWNER.to_string())
    }

    pub fn pass(&self, time: Duration) {
        self.mock.clock().advance(time);
    }

    /// Signs in with an invitation to the organization.
    pub fn organization(&self) -> SiteId {
        let link = self.mock.world(|world| world.organization_link(true));
        self.done(Start::Link(&link))
    }

    /// Signs in with an invitation to the console.
    pub fn console(&self) -> SiteId {
        let link = self.mock.world(|world| world.console_link(|_| {}));
        self.done(Start::Link(&link))
    }

    pub fn done(&self, start: Start) -> SiteId {
        match self.account.sign_in(start).unwrap() {
            Step::Done { site } => site,
            other => panic!("{other:?}"),
        }
    }

    pub fn ended(&self) -> Vec<Event> {
        let mut events = self.account.take_events();
        events.retain(|event| matches!(event, Event::Ended { .. }));
        events
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let strangers = self.mock.strangers();
        let _ = fs::remove_dir_all(&self.folder);
        if !std::thread::panicking() {
            assert_eq!(strangers, [""; 0], "only the invented servers are asked");
        }
    }
}

pub fn seconds(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}
