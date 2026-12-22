//! The whole service in this process against the invented servers, asked over its socket.

mod sharing;

use crate::{core::Core, network::Network, server, wire::Lines};
use account::{Accounts, MasterKey};
use base64::{Engine, prelude::BASE64_STANDARD};
use mock_console::{Clock, Mock};
use nix::unistd::Uid;
use serde_json::{Map, Value, json};
use std::{
    fs,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    thread,
};

pub struct Setup {
    pub mock: Mock,
    pub folder: PathBuf,
    pub core: Arc<Core>,
    key: String,
    starts: AtomicU32,
}

impl Setup {
    pub fn new(name: &str) -> Self {
        let mock = Mock::with_clock(Clock::real());
        let folder = std::env::temp_dir().join(format!("uur-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let hosts: Map<_, _> = mock
            .directory()
            .into_iter()
            .map(|(name, address)| (name, Value::from(address.to_string())))
            .collect();
        let servers = json!({"hosts": hosts, "root": BASE64_STANDARD.encode(mock.root())});
        fs::write(folder.join("servers.json"), servers.to_string()).unwrap();
        let key = MasterKey::generate().unwrap();
        let setup = Self {
            core: Arc::new(core(&folder)),
            mock,
            key: BASE64_STANDARD.encode(key.expose()),
            folder,
            starts: AtomicU32::new(0),
        };
        setup.listen();
        setup
    }

    fn socket(&self) -> PathBuf {
        let start = self.starts.load(Ordering::Relaxed);
        self.folder.join(format!("control-{start}"))
    }

    fn listen(&self) {
        let listener = server::listen(&self.socket()).unwrap();
        let core = self.core.clone();
        self.core.start();
        thread::spawn(move || server::run(&core, &listener));
    }

    /// The service again, on the files it left.
    pub fn restart(&mut self) {
        for owner in [account::Owner::Machine, me()] {
            self.core.close(owner);
        }
        self.starts.fetch_add(1, Ordering::Relaxed);
        self.core = Arc::new(core(&self.folder));
        self.listen();
    }

    pub fn ask(&self, request: Value) -> Map<String, Value> {
        let stream = UnixStream::connect(self.socket()).unwrap();
        Lines::from_the_service(stream).ask(&request).unwrap()
    }

    pub fn have(&self, request: Value) -> Map<String, Value> {
        let answer = self.ask(request.clone());
        assert_eq!(answer["ok"], true, "{request}: {answer:?}");
        answer
    }

    pub fn unlock(&self) {
        self.have(json!({"command": "unlock", "key": self.key}));
    }

    pub fn account(&self, computer: bool) -> Value {
        let answer = self.have(json!({"command": "status"}));
        crate::session::account_in(&answer, computer)
            .unwrap()
            .clone()
    }

    /// Every file and folder the service keeps.
    pub fn left(&self) -> Vec<String> {
        fn list(folder: &Path, found: &mut Vec<String>) {
            for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
                found.push(entry.path().display().to_string());
                list(&entry.path(), found);
            }
        }
        let mut found = Vec::new();
        list(&self.folder.join("state"), &mut found);
        found
    }

    /// Signs in to the organization and gives the site.
    pub fn sign_in(&self, computer: bool) -> String {
        let link = self.mock.world(|world| world.organization_link(true));
        let done = self.have(json!({"command": "login", "link": link, "computer": computer}));
        assert_eq!(done["next"]["step"], "done", "{done:?}");
        done["next"]["site"].as_str().unwrap().into()
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

fn core(folder: &Path) -> Core {
    let network = Network::new(Some(&folder.join("servers.json"))).unwrap();
    let nobody = || Err(std::io::ErrorKind::Unsupported.into());
    Core::new(&folder.join("state"), network, nobody).unwrap()
}

pub fn me() -> account::Owner {
    account::Owner::User(Uid::effective().as_raw())
}

#[test]
fn a_person_signs_in_to_two_sites_and_out_again_without_a_trace() {
    let mut setup = Setup::new("two-sites");
    let locked = setup.ask(json!({"command": "login", "organization": "acme-test"}));
    assert_eq!(
        (&locked["error"], &locked["inUse"]),
        (&json!("locked"), &json!(false))
    );
    setup.unlock();
    let one = setup.sign_in(false);
    let link = setup
        .mock
        .world(|world| world.console_link(|invite| invite.with_code = false));
    let step = setup.have(json!({"command": "login", "link": link}));
    assert_eq!(step["next"]["step"], "code");
    assert_eq!(setup.account(false)["waiting"]["step"], "code");
    let wrong = setup.ask(json!({"command": "answer", "code": "12a4"}));
    assert_eq!(wrong["error"], "badAnswer");
    let code = setup
        .mock
        .world(|world| world.invites.last().unwrap().code.clone());
    let done = setup.have(json!({"command": "answer", "code": code}));
    let two = done["next"]["site"].as_str().unwrap().to_owned();
    let account = setup.account(false);
    assert_eq!(account["sites"].as_array().unwrap().len(), 2);
    assert!(account["waiting"].is_null());
    // The computer's account is another one.
    assert_eq!(setup.account(true)["sites"], json!([]));

    setup.restart();
    assert_eq!(setup.account(false)["locked"], true);
    setup.unlock();
    assert_eq!(setup.account(false)["sites"].as_array().unwrap().len(), 2);

    for site in [one, two] {
        setup.have(json!({"command": "logout", "site": site}));
    }
    assert_eq!(setup.left(), [""; 0]);
}

#[test]
fn the_computers_own_sign_in_opens_by_itself() {
    let mut setup = Setup::new("machine");
    let site = setup.sign_in(true);
    setup.restart();
    assert_eq!(setup.account(true)["sites"][0]["site"], site.as_str());
    let done = setup.have(json!({"command": "logout", "site": site, "computer": true}));
    assert_eq!(done["signedOut"], "done");
    assert_eq!(setup.left(), [""; 0]);
}

#[test]
fn a_password_and_a_browser_sign_in_work_over_the_socket() {
    let setup = Setup::new("steps");
    setup.unlock();
    setup
        .mock
        .world(|world| world.organization.protocols = vec!["delegated"]);
    let login = json!({"command": "login", "organization": "acme-test"});
    assert_eq!(setup.have(login.clone())["next"]["step"], "password");
    let password = setup
        .mock
        .world(|world| world.organization.passwords["pat"].clone());
    let answer = json!({"command": "answer", "username": "pat", "password": password});
    let site = setup.have(answer)["next"]["site"].clone();
    setup.have(json!({"command": "logout", "site": site}));

    setup.unlock();
    setup
        .mock
        .world(|world| world.organization.protocols = vec!["saml"]);
    assert_eq!(setup.have(login)["next"]["step"], "browser");
    let link = setup.mock.world(|world| world.return_link());
    let done = setup.have(json!({"command": "return", "link": link}));
    assert_eq!(done["next"]["step"], "done");
}

#[test]
fn a_locked_account_needs_the_same_key() {
    let setup = Setup::new("key");
    setup.unlock();
    setup.sign_in(false);
    setup.core.close(me());
    let other = MasterKey::generate().unwrap();
    let key = BASE64_STANDARD.encode(other.expose());
    let refused = setup.ask(json!({"command": "unlock", "key": key}));
    assert_eq!(refused["error"], "storage");
    let accounts = Accounts::new(
        setup.folder.join("state/accounts"),
        Arc::new(account::Machine),
    );
    let caller = account::Caller {
        uid: Uid::effective().as_raw(),
        administrator: false,
    };
    assert!(
        accounts.in_use(caller, me()).unwrap(),
        "nothing was replaced"
    );
    setup.unlock();
    assert_eq!(setup.account(false)["sites"].as_array().unwrap().len(), 1);
}

#[test]
fn a_vpn_that_cannot_run_is_said_and_not_kept() {
    let setup = Setup::new("vpn");
    setup.unlock();
    let site = setup.sign_in(false);
    let account = setup.account(false);
    assert_eq!(account["sites"][0]["vpns"][0]["id"], "v1");
    assert_eq!(account["vpn"]["phase"], "off");
    // Nobody started the tunnels here, as on a computer without the rights for them.
    for split in [true, false] {
        let request = json!({"command": "vpnConnect", "site": site, "vpn": "v1", "split": split});
        let refused = setup.ask(request);
        assert_eq!(refused["error"], "vpn");
        assert_eq!(refused["reason"], "not_root");
    }
    assert_eq!(setup.core.kept.get().of(me()).vpn, None);
    let nothing = setup.ask(json!({"command": "vpnDisconnect"}));
    assert_eq!(nothing["error"], "vpn");
    assert_eq!(nothing["reason"], "not_connected");
}
