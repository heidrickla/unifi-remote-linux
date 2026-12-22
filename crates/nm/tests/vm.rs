//! Against a real NetworkManager, wpa_supplicant and hostapd with its RADIUS server, on simulated
//! radios and cables. Runs only in the virtual machine of tests/net-files-vm.

use account::{Credential, Kind, Owner, Secret, Services, SiteId, WifiAccess};
use mock_console::{
    Mock,
    machine::{is_ours, ok, sh, try_sh},
};
use nm::{Error, Interrupt, Kind as For, Nm, PortState, Ports, Who};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const OFFICE: &str = "Acme Office 5%";
const HIDDEN: &str = "Acme Hidden";
const MODERN: &str = "Acme Modern";
const OURS: &str = "Acme Office 5% (unifi-remote-linux)";
const FOLDER: &str = "/etc/NetworkManager/system-connections";
const PASSWORD: &str = "radius-password-5512";
const NEW_PASSWORD: &str = "radius-password-new-8841";

fn main() {
    if !is_ours() {
        return;
    }
    no_network_manager();
    prepare();
    let test = Test::new();
    test.wifi();
    test.wifi_for_one_user();
    test.wifi_refuses_impostors();
    test.wifi_follows_the_credential();
    test.wifi_after_a_kill();
    test.wired();
    test.wired_leaves_other_ports_alone();
    test.nothing_is_left();
}

/// The credential of the mock's organization with this machine's networks in it.
struct Workspace {
    user: Value,
    global: Value,
}

impl Workspace {
    fn new() -> Self {
        let (mut user, mut global) = Mock::start().world(|world| {
            let part =
                |parts: &std::collections::BTreeMap<&str, Value>| parts["organization"].clone();
            (part(&world.user), part(&world.global))
        });
        user["aes_key"] = "".into();
        user["token"] = PASSWORD.into();
        let network = |name: &str, kind: &str, hidden: bool| {
            json!({"site_id": "site-1", "ssid": name, "wpa_type": kind, "hide_ssid": hidden,
                "enable": true, "domain": "radius.example"})
        };
        global["services"]["wifi"]["list"] = json!([
            network(OFFICE, "WPA2 Enterprise", false),
            network(HIDDEN, "WPA3 Enteprise", true),
            network(MODERN, "WPA3", false),
            network("Acme Nowhere", "WPA2 Enterprise", false),
        ]);
        let ca = fs::read_to_string("/run/t/good-ca.pem").unwrap();
        global["services"]["wifi"]["certificate"] = json!({"ca": ca});
        global["radius_cert"]["ca"] = ca.into();
        Self { user, global }
    }

    fn with(change: impl FnOnce(&mut Self)) -> Self {
        let mut new = Self::new();
        change(&mut new);
        new
    }

    fn services(&self) -> Services {
        let part = |value: &Value| Secret::new(value.to_string());
        let (user, global) = (part(&self.user), part(&self.global));
        let read = Credential::read(Kind::Organization, &user, &global);
        read.unwrap().services()
    }

    fn network(&self, name: &str) -> WifiAccess {
        let mut all = self.services().wifi.into_iter();
        all.find(|access| access.network.ssid == name).unwrap()
    }

    /// Starts the example program, which reads the credential from its input.
    fn program(&self, words: &[&str]) -> Child {
        let mut child = Command::new("/opt/tests/nm")
            .args(words)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let all = json!({"kind": "organization", "user": self.user, "global": self.global});
        let mut input = child.stdin.take().unwrap();
        input.write_all(all.to_string().as_bytes()).unwrap();
        child
    }
}

fn no_network_manager() {
    sh("systemctl stop NetworkManager");
    let error = Nm::new(Path::new(nm::CERTIFICATES)).err();
    assert_eq!(error, Some(Error::NoNetworkManager));
    let (running, _) = try_sh("systemctl is-active -q NetworkManager");
    assert!(!running, "asking must not start it");
    sh("systemctl start NetworkManager; nm-online -s -q -t 20");
    ok("without NetworkManager there is a clear answer, and it is not started");
}

/// The radios, the servers' certificates and the person's own profiles.
fn prepare() {
    sh(r#"set -e; mkdir -p /run/t; cd /run/t
authority() { openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 30 -subj "/CN=$1" \
    -keyout $1-key.pem -out $1-ca.pem -addext basicConstraints=critical,CA:TRUE; }
server() { openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj "/CN=$2" -keyout $3-key.pem -out $3.csr
    printf "subjectAltName=DNS:$2" > ext
    openssl x509 -req -in $3.csr -CA $1-ca.pem -CAkey $1-key.pem -days 30 -extfile ext -out $3.pem; }
authority good; authority other
server good radius.example right; server other radius.example wrong-ca; server good evil.example wrong-name
modprobe mac80211_hwsim radios=2
ip netns add air; ip -n air link set lo up
udevadm settle
iw phy $(cat /sys/class/net/wlan1/phy80211/name) set netns name air
# NetworkManager may have given it another one, and four networks need one that ends in 0.
ip -n air link set wlan1 address 02:00:00:00:01:00
echo '0.0.0.0/0 radius' > clients
enterprise='ieee8021x=1
auth_server_addr=127.0.0.1
auth_server_shared_secret=radius'
cat > air.conf <<END
interface=wlan1
driver=nl80211
hw_mode=g
channel=1
ssid=Acme Office 5%
$enterprise
wpa=2
wpa_key_mgmt=WPA-EAP
rsn_pairwise=CCMP
bss=ap1
ssid=Acme Hidden
ignore_broadcast_ssid=1
$enterprise
wpa=2
wpa_key_mgmt=WPA-EAP-SHA256
rsn_pairwise=CCMP
ieee80211w=2
bss=ap2
ssid=Acme Modern
wpa=2
wpa_key_mgmt=SAE
sae_password=radius-password-5512
rsn_pairwise=CCMP
ieee80211w=2
bss=ap3
ssid=Home
wpa=2
wpa_key_mgmt=WPA-PSK
wpa_passphrase=the-persons-own
rsn_pairwise=CCMP
END"#);
    radius("right", PASSWORD);
    access_point();
    sh(
        r"set -e; cd /run/t; ip netns exec air dnsmasq --conf-file=/dev/null --port=0 --pid-file=/run/t/air-dhcp.pid \
  --log-facility=/run/t/air-dhcp.log --dhcp-leasefile=/run/t/air.leases \
  --dhcp-range=10.71.1.50,10.71.1.99 --dhcp-range=10.71.2.50,10.71.2.99 \
  --dhcp-range=10.71.3.50,10.71.3.99 --dhcp-range=10.71.4.50,10.71.4.99
nmcli connection add type wifi con-name Home ssid Home wifi-sec.key-mgmt wpa-psk wifi-sec.psk the-persons-own
nmcli connection add type wifi con-name 'My office' ssid 'Acme Office 5%' autoconnect no \
  wifi-sec.key-mgmt wpa-eap 802-1x.eap peap 802-1x.identity me 802-1x.phase2-auth mschapv2 802-1x.password mine
nmcli connection add type ethernet con-name 'lan5 (unifi-remote-linux)' ifname lan5 autoconnect no",
    );
}

/// Starts the four networks.
fn access_point() {
    sh(r"set -e; cd /run/t
if [ -f air.pid ]; then kill $(cat air.pid); while [ -f air.pid ]; do sleep 0.1; done; fi
ip netns exec air hostapd -B -P /run/t/air.pid -f air.log air.conf
n=1; for i in wlan1 ap1 ap2 ap3; do ip -n air addr replace 10.71.$n.1/24 dev $i; n=$((n+1)); done");
}

/// Starts the sign-in server with one of the certificates and one password for everyone.
fn radius(certificate: &str, password: &str) {
    sh(&format!(
        r#"set -e; cd /run/t
if [ -f radius.pid ]; then kill $(cat radius.pid); while [ -f radius.pid ]; do sleep 0.1; done; fi
printf '* TTLS\n"pat" TTLS-PAP "{password}" [2]\n"pat@radius" TTLS-PAP "{password}" [2]\n' > users
cat > radius.conf <<END
driver=none
interface=lo
radius_server_clients=/run/t/clients
radius_server_auth_port=1812
eap_server=1
eap_user_file=/run/t/users
ca_cert=/run/t/good-ca.pem
server_cert=/run/t/{certificate}.pem
private_key=/run/t/{certificate}-key.pem
END
rm -f radius.log
ip netns exec air hostapd -B -dd -P /run/t/radius.pid -f radius.log radius.conf"#
    ));
}

/// The same for the switch, which asks its own list of users.
fn switch(certificate: &str) {
    sh(&format!(
        r#"set -e; cd /run/t
if [ -f switch.pid ]; then kill $(cat switch.pid); while [ -f switch.pid ]; do sleep 0.1; done; fi
cat > switch.conf <<END
interface=sw5
driver=wired
ieee8021x=1
use_pae_group_addr=1
eap_server=1
eap_user_file=/run/t/users
ca_cert=/run/t/good-ca.pem
server_cert=/run/t/{certificate}.pem
private_key=/run/t/{certificate}-key.pem
END
rm -f switch.log
ip netns exec switch hostapd -B -dd -P /run/t/switch.pid -f switch.log switch.conf"#
    ));
}

/// A cable from an interface here to one in the switch, where addresses are given out.
fn cable(number: u32) {
    sh(&format!(
        "set -e; ip link add lan{number} type veth peer name sw{number} netns switch
ip -n switch addr add 10.72.{number}.1/24 dev sw{number}
ip -n switch link set sw{number} up; ip link set lan{number} up
udevadm settle; nmcli device set lan{number} managed yes
ip netns exec switch dnsmasq --conf-file=/dev/null --port=0 --interface=sw{number} --bind-interfaces \
  --dhcp-range=10.72.{number}.50,10.72.{number}.99 --pid-file=/run/t/sw{number}.pid \
  --log-facility=/run/t/sw{number}.log --dhcp-leasefile=/run/t/sw{number}.leases"
    ));
}

fn replug(number: u32) {
    sh(&format!("ip -n switch link set sw{number} down"));
    let interface = format!("lan{number}");
    wait_until("unplugged", || connected(&interface).is_empty());
    sh(&format!("ip -n switch link set sw{number} up"));
}

fn who(owner: Owner) -> Who {
    let site = SiteId("std-org-0001".into());
    Who { owner, site }
}

/// Every profile in NetworkManager's folders, with its content.
fn profiles() -> String {
    sh(
        "shopt -s nullglob; cd /etc/NetworkManager/system-connections; stat -c '%n %a %U %Y' *
        sha256sum * /run/NetworkManager/system-connections/* </dev/null",
    )
}

fn certificates() -> usize {
    let files = fs::read_dir(nm::CERTIFICATES);
    files.into_iter().flatten().count()
}

/// The profile a device is connected with, by its own name.
fn connected(device: &str) -> String {
    let show = "nmcli -g GENERAL.STATE,GENERAL.CONNECTION device show";
    let (_, text) = try_sh(&format!("{show} {device}"));
    match text.split_once('\n') {
        Some((state, name)) if state.starts_with("100") => name.to_owned(),
        _ => String::new(),
    }
}

/// Which activation of a profile runs, to see that it was never interrupted.
fn activation(name: &str) -> String {
    let show = "nmcli -g GENERAL.DBUS-PATH connection show --active";
    sh(&format!("{show} '{name}'"))
}

fn count(what: &str, file: &str) -> usize {
    let text = fs::read(file).unwrap();
    String::from_utf8_lossy(&text).matches(what).count()
}

fn wait_until(what: &str, good: impl Fn() -> bool) -> Duration {
    let start = Instant::now();
    while !good() {
        assert!(start.elapsed() < Duration::from_secs(60), "never: {what}");
        thread::sleep(Duration::from_millis(100));
    }
    start.elapsed()
}

struct Test {
    nm: Nm,
    machine: Who,
    /// The person's profiles as they were.
    before: String,
}

impl Test {
    fn new() -> Self {
        Self {
            nm: Nm::new(Path::new(nm::CERTIFICATES)).unwrap(),
            machine: who(Owner::Machine),
            before: profiles(),
        }
    }

    fn untouched(&self, when: &str) {
        assert_eq!(profiles(), self.before, "{when}");
        assert_eq!(certificates(), 0, "{when}");
    }

    fn home(&self) {
        wait_until("at home", || {
            connected("wlan0") == "Home" || try_sh("nmcli -w 30 connection up Home").0
        });
    }

    fn join(&self, workspace: &Workspace, name: &str, interrupt: Interrupt) -> nm::Result<()> {
        self.nm
            .join(&self.machine, &workspace.network(name), interrupt)
    }

    fn wifi(&self) {
        let workspace = Workspace::new();
        self.home();
        let path = activation("Home");
        let error = self.join(&workspace, OFFICE, Interrupt::No).unwrap_err();
        assert!(matches!(&error, Error::InUse { connection, .. } if connection == "Home"));
        assert_eq!(activation("Home"), path);
        self.untouched("after a refusal");
        ok("a connection the person uses is not cut unasked");

        let start = Instant::now();
        self.join(&workspace, OFFICE, Interrupt::Yes).unwrap();
        let took = start.elapsed().as_secs_f32();
        assert!(sh("iw dev wlan0 link").contains(&format!("SSID: {OFFICE}")));
        assert!(sh("ip -4 addr show wlan0").contains("10.71.1."));
        assert!(count("TTLS/PAP: Correct user password", "/run/t/radius.log") > 0);
        assert_eq!(connected("wlan0"), OURS);
        ok(&format!(
            "joined with TTLS and PAP in {took:.1} s and got an address"
        ));

        let file = sh(&format!("grep -l radius.example {FOLDER}/*"));
        assert_eq!(sh(&format!("stat -c '%a %U' '{file}'")), "600 root");
        assert!(fs::read_to_string(&file).unwrap().contains(PASSWORD));
        let (_, log) = try_sh("journalctl --no-pager | grep -cF radius-password");
        assert_eq!(log, "0");
        ok("the password is in NetworkManager's own file for root, and in no log");
        let path = activation(OURS);
        self.join(&workspace, OFFICE, Interrupt::No).unwrap();
        assert_eq!(activation(OURS), path);
        ok("joining again changes nothing");

        // As after a start of the computer. Which known network comes first then is
        // NetworkManager's choice.
        sh("systemctl restart NetworkManager");
        self.nm
            .clean_up(std::slice::from_ref(&self.machine))
            .unwrap();
        wait_until("connected by itself", || !connected("wlan0").is_empty());
        sh(&format!("nmcli -w 30 connection up '{OURS}'"));
        ok("the profile stays and works after NetworkManager was restarted");

        // A person's copy of our profile is theirs.
        sh(&format!("nmcli connection clone '{OURS}' Copy"));
        let copy = || sh(&format!("sha256sum {FOLDER}/Copy.nmconnection"));
        let before = copy();
        self.nm.sign_out(&self.machine).unwrap();
        assert_eq!(copy(), before);
        sh("nmcli connection delete Copy");
        self.untouched("after a sign-out");
        ok("a sign-out leaves the person's profiles as they were, a copy of ours among them");

        self.join(&workspace, HIDDEN, Interrupt::Yes).unwrap();
        assert!(sh("ip -4 addr show wlan0").contains("10.71.2."));
        ok("joined a hidden WPA3 Enterprise network with protected management frames");
        self.join(&workspace, MODERN, Interrupt::No).unwrap();
        assert!(sh("ip -4 addr show wlan0").contains("10.71.3."));
        ok("joined a network with only WPA3 and a password");
        self.nm.leave(&self.machine, For::Wifi).unwrap();
        self.untouched("after leaving");

        self.home();
        let path = activation("Home");
        let missing = self.join(&workspace, "Acme Nowhere", Interrupt::Yes);
        assert_eq!(missing, Err(Error::NetworkNotFound("Acme Nowhere".into())));
        assert_eq!(activation("Home"), path, "looking does not cut");
        sh("nmcli radio wifi off");
        let off = self.join(&workspace, OFFICE, Interrupt::Yes);
        assert_eq!(off, Err(Error::WifiOff));
        sh("nmcli radio wifi on");
        // That was every radio of this machine.
        access_point();
        ok("a network out of range and a radio that is off have their own answers");
    }

    fn wifi_for_one_user(&self) {
        let workspace = Workspace::new();
        sh(
            "systemd-run -q --unit pat-session -p User=pat -p PAMName=login sleep infinity
            until loginctl list-sessions --no-legend | grep -q pat; do sleep 0.2; done",
        );
        self.home();
        let pat = who(Owner::User(1000));
        let network = workspace.network(OFFICE);
        self.nm.join(&pat, &network, Interrupt::Yes).unwrap();
        let sees = |user: &str| {
            let show = "nmcli -g connection.id connection show";
            try_sh(&format!("runuser -u {user} -- {show} '{OURS}'")).0
        };
        assert!(sees("pat"));
        assert!(!sees("sam"));
        self.nm.sign_out(&self.machine).unwrap();
        assert_eq!(connected("wlan0"), OURS, "another owner's sign-out");
        self.nm.sign_out(&pat).unwrap();
        sh("systemctl stop pat-session");
        self.untouched("after one user's sign-out");
        ok("one user's profile is hidden from others and ends with that user's sign-out");
    }

    fn wifi_refuses_impostors(&self) {
        let workspace = Workspace::new();
        for (certificate, password, expected) in [
            ("wrong-ca", PASSWORD, Error::ServerNotTrusted),
            ("wrong-name", PASSWORD, Error::ServerNotTrusted),
            ("right", "something else", Error::Refused),
        ] {
            self.home();
            radius(certificate, password);
            let start = Instant::now();
            let error = self.join(&workspace, OFFICE, Interrupt::Yes).unwrap_err();
            let took = start.elapsed().as_secs_f32();
            assert_eq!(error, expected, "{certificate}");
            let sent = count("TTLS/PAP", "/run/t/radius.log") > 0;
            assert_eq!(sent, certificate == "right", "{certificate}");
            self.untouched(certificate);
            wait_until("home again", || connected("wlan0") == "Home");
            ok(&format!(
                "{certificate}: {error:?} after {took:.1} s, the person's network is back"
            ));
        }
        radius("right", PASSWORD);
    }

    fn wifi_follows_the_credential(&self) {
        let workspace = Workspace::new();
        self.join(&workspace, OFFICE, Interrupt::Yes).unwrap();
        let first = profiles();
        self.nm
            .update(&self.machine, &workspace.services())
            .unwrap();
        assert_eq!(profiles(), first, "nothing changed");

        // The workspace announces a password that the server does not know yet.
        let changed = Workspace::with(|w| w.user["token"] = NEW_PASSWORD.into());
        let changed = changed.services();
        let error = self.nm.update(&self.machine, &changed).unwrap_err();
        assert_eq!(error, Error::Refused);
        assert_eq!(
            profiles(),
            first,
            "the old one stays until the new one works"
        );
        wait_until("the old one is back", || connected("wlan0") == OURS);
        radius("right", NEW_PASSWORD);
        self.nm.update(&self.machine, &changed).unwrap();
        assert_eq!(connected("wlan0"), OURS);
        let (old, _) = try_sh(&format!(
            "grep -rqF {PASSWORD} {FOLDER} /run/NetworkManager"
        ));
        assert!(!old, "the old password is gone");
        assert_eq!(certificates(), 1);
        ok("a new password takes the old one's place only once it works");

        let none = Workspace::with(|w| w.global["services"]["wifi"]["list"] = json!([]));
        self.nm.update(&self.machine, &none.services()).unwrap();
        self.untouched("after the workspace took the network back");
        radius("right", PASSWORD);
        ok("a network that is no longer offered goes");
    }

    fn wifi_after_a_kill(&self) {
        let workspace = Workspace::new();
        self.home();
        // A server that does not answer keeps the attempt open.
        sh("kill -STOP $(cat /run/t/radius.pid)");
        let mut program = workspace.program(&["--interrupt", "join", OFFICE]);
        let trial = || try_sh("grep -rqs radius.example /run/NetworkManager/system-connections").0;
        wait_until("an attempt runs", trial);
        assert!(
            !try_sh(&format!("grep -rq radius.example {FOLDER}")).0,
            "in memory only"
        );
        program.kill().unwrap();
        program.wait().unwrap();
        assert!(trial() && certificates() == 1, "the kill left something");
        self.nm
            .clean_up(std::slice::from_ref(&self.machine))
            .unwrap();
        self.untouched("after a kill and a clean start");
        self.home();
        ok("what a killed run left is removed at the next start");

        thread::scope(|scope| {
            let join = scope.spawn(|| self.join(&workspace, OFFICE, Interrupt::Yes));
            wait_until("an attempt runs", trial);
            let start = Instant::now();
            self.nm.sign_out(&self.machine).unwrap();
            assert_eq!(join.join().unwrap(), Err(Error::Cancelled));
            assert!(start.elapsed() < Duration::from_secs(3));
        });
        self.untouched("after a sign-out during an attempt");
        sh("kill -CONT $(cat /run/t/radius.pid)");
        ok("a sign-out ends an attempt that is running");
    }

    fn wired(&self) {
        sh("ip netns add switch; ip -n switch link set lo up");
        cable(5);
        let ports = Ports::Named(vec!["lan5".into()]);
        let access = Workspace::new().services().wired.unwrap();
        let sign_in = |who: &Who| {
            let done = self.nm.wired(who, &access, &ports, Interrupt::No);
            done.map(|mut done| done.remove(0).state)
        };
        for certificate in ["wrong-ca", "wrong-name"] {
            switch(certificate);
            assert_eq!(
                sign_in(&self.machine),
                Ok(Err(Error::ServerNotTrusted)),
                "{certificate}"
            );
            assert_eq!(count("TTLS/PAP", "/run/t/switch.log"), 0);
            self.untouched(certificate);
            ok(&format!(
                "wired, {certificate}: refused before the password was sent"
            ));
        }
        switch("right");
        let start = Instant::now();
        assert_eq!(sign_in(&self.machine), Ok(Ok(PortState::SignedIn)));
        let took = start.elapsed().as_secs_f32();
        assert!(sh("ip -4 addr show lan5").contains("10.72.5."));
        assert!(count("TTLS/PAP: Correct user password", "/run/t/switch.log") > 0);
        assert_eq!(sign_in(&self.machine), Ok(Ok(PortState::SignedIn)));
        ok(&format!("signed in on a cable in {took:.1} s"));

        replug(5);
        wait_until("signed in again", || {
            connected("lan5") == "lan5 (unifi-remote-linux)"
        });
        sh(
            "systemctl restart NetworkManager; ip link set lan5 up; nmcli device set lan5 managed yes",
        );
        wait_until("signed in again", || {
            connected("lan5") == "lan5 (unifi-remote-linux)"
        });
        ok("signed in by itself after the cable was plugged in and after a restart");

        let mut other = self.machine.clone();
        other.site = SiteId("another".into());
        assert!(matches!(sign_in(&other), Err(Error::OtherWorkspace { .. })));
        let none = Workspace::with(|w| w.user["services"]["port_security"]["list"] = json!([]));
        self.nm.update(&self.machine, &none.services()).unwrap();
        self.untouched("after the wired sign-in was taken back");
        ok("one workspace has the wired sign-in, and it goes when it is not offered");
    }

    /// The machine's own network card is in use by the person, and a second cable leads to a port
    /// that asks for nothing.
    fn wired_leaves_other_ports_alone(&self) {
        let card = sh("cd /sys/class/net; for n in *; do
            [ ! -e $n/device ] || [ -e $n/phy80211 ] || echo $n; done");
        sh(&format!(
            "set -e; nmcli connection add type ethernet con-name Card ifname {card}
            nmcli -w 30 connection up Card"
        ));
        cable(6);
        sh(
            "set -e; nmcli connection add type ethernet con-name Desk ifname lan6
            nmcli -w 30 connection up Desk",
        );
        let before = profiles();
        let access = Workspace::new().services().wired.unwrap();
        let wired = |ports: &Ports, interrupt| {
            let done = self.nm.wired(&self.machine, &access, ports, interrupt);
            let done = done.unwrap().into_iter();
            done.map(|port| (port.interface, port.state))
                .collect::<Vec<_>>()
        };
        let waiting = |name: &str| [(name.to_owned(), Ok(PortState::Waiting))];
        assert_eq!(
            wired(&Ports::All, Interrupt::No),
            waiting(&card),
            "hardware only"
        );
        assert_eq!(connected(&card), "Card");
        let desk = Ports::Named(vec!["lan6".into()]);
        assert_eq!(wired(&desk, Interrupt::No), waiting("lan6"));
        assert_eq!(connected("lan6"), "Desk");
        ok("ports in use keep their connection");

        replug(6);
        let took = wait_until("the person's profile", || connected("lan6") == "Desk");
        let took = took.as_secs_f32();
        ok(&format!(
            "a port without 802.1X gets the person's profile after {took:.1} s"
        ));

        self.nm.sign_out(&self.machine).unwrap();
        assert_eq!(wired(&desk, Interrupt::Yes), waiting("lan6"));
        wait_until("the person's profile", || connected("lan6") == "Desk");
        self.nm.sign_out(&self.machine).unwrap();
        assert_eq!(profiles(), before);
        ok("when signing in there was asked for, the person's connection comes back");

        thread::scope(|scope| {
            let wait = scope.spawn(|| self.nm.wait_for_change(Duration::from_secs(10)));
            thread::sleep(Duration::from_secs(1));
            sh("ip link add lan7 type dummy");
            assert_eq!(wait.join().unwrap(), Ok(true));
        });
        ok("a new adapter is noticed");
        sh("nmcli connection delete Card Desk; ip link delete lan7");
    }

    fn nothing_is_left(&self) {
        self.untouched("at the end");
        assert_eq!(self.nm.profiles().unwrap(), []);
        let (_, log) = try_sh("journalctl --no-pager | grep -cF radius-password");
        assert_eq!(log, "0");
        let (found, files) = try_sh("grep -rlF radius-password /etc /var/lib /run/NetworkManager");
        assert!(!found, "{files}");
        ok("at the end nothing of ours is left, and no secret in a log or file");
    }
}
