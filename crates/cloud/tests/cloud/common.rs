//! A person of the invented organization, signed in, whose time a test moves.

use account::{Account, Accounts, Caller, MasterKey, Owner, Platform, SiteId, Start, Step};
use cloud::{Event, SiteLink};
use mock_console::Mock;
use rustls::pki_types::CertificateDer;
use std::{
    fs, io,
    net::{Ipv4Addr, TcpStream},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

pub struct TestPlatform(pub Arc<Mock>);

impl Platform for TestPlatform {
    fn connect(&self, host: &str, port: u16, _: Duration) -> io::Result<TcpStream> {
        self.0.connect(host, port)
    }

    fn gateways(&self) -> Vec<Ipv4Addr> {
        Vec::new()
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

pub struct Setup {
    pub mock: Arc<Mock>,
    pub platform: Arc<TestPlatform>,
    pub account: Arc<Account>,
    pub site: SiteId,
    _accounts: Accounts,
    folder: PathBuf,
}

impl Setup {
    pub fn new() -> Self {
        let mock = Arc::new(Mock::start());
        mock.world(|world| {
            // Long enough that only the keys run out.
            world.lasts_ms = 48 * 60 * 60 * 1000;
            mock_console::cloud::with_console(world);
        });
        let platform = Arc::new(TestPlatform(mock.clone()));
        let key = MasterKey::generate().unwrap();
        let unique: String = key.expose()[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let folder = std::env::temp_dir().join(format!("uur-cloud-test-{unique}"));
        let accounts = Accounts::new(folder.clone(), platform.clone());
        let caller = Caller {
            uid: 4242,
            administrator: false,
        };
        let account = accounts.unlock(caller, Owner::User(4242), &key).unwrap();
        let link = mock.world(|world| world.organization_link(true));
        let Step::Done { site } = account.sign_in(Start::Link(&link)).unwrap() else {
            panic!("not signed in");
        };
        Self {
            mock,
            platform,
            account,
            site,
            _accounts: accounts,
            folder,
        }
    }

    pub fn pass(&self, time: Duration) {
        self.mock.clock().advance(time);
    }

    pub fn link(&self) -> SiteLink {
        let (account, platform) = (self.account.clone(), self.platform.clone());
        SiteLink::new(account, platform, self.site.clone()).unwrap()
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

/// Lets the link work until something happened that `wanted` takes. The set clock stands still.
pub fn until<T>(link: &mut SiteLink, wanted: impl Fn(&Event) -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        for event in link.poll(Duration::from_millis(50)) {
            if let Some(found) = wanted(&event) {
                return found;
            }
        }
        assert!(Instant::now() < end, "it did not happen");
    }
}

pub fn is(event: Event) -> impl Fn(&Event) -> Option<()> {
    move |seen| (*seen == event).then_some(())
}
