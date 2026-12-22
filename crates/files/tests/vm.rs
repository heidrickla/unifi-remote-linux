//! Against a real Samba, the kernel's CIFS and a user's GVFS. Runs only in the virtual machine of
//! tests/net-files-vm.

use account::{Account, Accounts, Caller, MasterKey, Owner, Platform, SiteId, Start, Step};
use files::{Access, Drive, Error, Mounts, drives};
use mock_console::{
    Clock, Mock, NAS,
    machine::{is_ours, ok, sh, try_sh},
};
use rustls::pki_types::CertificateDer;
use serde_json::json;
use std::{
    fs, io,
    net::{Ipv4Addr, TcpListener, TcpStream},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const FAST: Ipv4Addr = Ipv4Addr::new(10, 73, 0, 20);
const SLOW: Ipv4Addr = Ipv4Addr::new(10, 73, 0, 21);
const FALSE: Ipv4Addr = Ipv4Addr::new(10, 73, 0, 66);
/// With everything that a careless use of a mounting program would trip over.
const PASSWORD: &str = "dr,ive pa%ss=w\\ord'\"5512";
const NEW_PASSWORD: &str = "another-drive-pass-7";
const ROOT: &str = "/mnt/unifi";
const LIST: &str = "/var/lib/unifi-remote-linux/drives.json";
const PAT: &str = "/mnt/unifi/Main/Pat";

fn main() {
    if !is_ours() {
        return;
    }
    let test = Test::new();

    test.machine_mounts();
    test.a_false_drive_gets_nothing();
    test.what_goes_wrong_is_said();
    test.the_password_is_nowhere();
    test.a_drive_that_goes_away();
    test.the_drive_moves_and_changes_its_password();
    test.after_a_kill();
    test.desktop();
    let (_, log) = try_sh("journalctl --no-pager | grep -cF -e \"dr,ive\" -e another-drive-pass");
    assert_eq!(log, "0");
    ok("the drive's password is in no log");
}

struct Mocked(Arc<Mock>);

impl Platform for Mocked {
    fn connect(&self, host: &str, port: u16, _: Duration) -> io::Result<TcpStream> {
        if host.starts_with("10.73.") && !cable() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.0.connect(host, port)
    }

    fn gateways(&self) -> Vec<Ipv4Addr> {
        Vec::new()
    }

    fn extra_roots(&self) -> Vec<CertificateDer<'static>> {
        vec![self.0.root()]
    }
}

struct Test {
    mock: Arc<Mock>,
    account: Arc<Account>,
    site: SiteId,
    mounts: Mounts,
    /// How often someone connected to the false drive.
    visits: Arc<AtomicU32>,
}

/// Whether the drives' network is there. The mock answers for them from elsewhere.
fn cable() -> bool {
    fs::read_to_string("/sys/class/net/nas0/operstate")
        .unwrap()
        .trim()
        == "up"
}

/// Starts Samba with this password for `pat`, in a network of its own.
fn samba(password: &str) {
    sh(
        "if [ -f /run/t/smbd.pid ]; then kill $(cat /run/t/smbd.pid); while pgrep -x smbd >/dev/null; do sleep 0.1; done; fi",
    );
    let mut child = Command::new("smbpasswd")
        .args(["-c", "/run/t/smb.conf", "-s", "-a", "pat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    io::Write::write_all(
        &mut child.stdin.take().unwrap(),
        format!("{password}\n{password}\n").as_bytes(),
    )
    .unwrap();
    assert!(child.wait().unwrap().success());
    sh("ip netns exec nas smbd -D -s /run/t/smb.conf
        until ip netns exec nas smbclient -s /run/t/smb.conf -N -L 10.73.0.20 >/dev/null 2>&1; do sleep 0.2; done
        pgrep -o -x smbd > /run/t/smbd.pid");
}

/// Stops or continues every Samba process, as if the drive hung.
fn hang(yes: bool) {
    sh(&format!(
        "pkill -{} -x smbd",
        if yes { "STOP" } else { "CONT" }
    ));
}

fn within(limit: u64, what: &str, work: impl FnOnce()) -> f32 {
    let start = Instant::now();
    work();
    let took = start.elapsed();
    assert!(took < Duration::from_secs(limit), "{what} took {took:?}");
    took.as_secs_f32()
}

fn wait_until(what: &str, good: impl Fn() -> bool) {
    let start = Instant::now();
    while !good() {
        assert!(start.elapsed() < Duration::from_secs(60), "never: {what}");
        thread::sleep(Duration::from_millis(100));
    }
}

fn nothing_left(when: &str) {
    assert_eq!(sh("grep -c ' cifs ' /proc/mounts || true"), "0", "{when}");
    assert!(!Path::new(LIST).exists(), "{when}");
    assert!(!Path::new("/mnt/unifi/Main").exists(), "{when}");
}

impl Test {
    fn new() -> Self {
        sh(
            r"set -e; mkdir -p /run/t /srv/nas/pat /srv/nas/docs /srv/nas/sued; chown -R pat: /srv/nas
ip netns add nas; ip -n nas link set lo up
ip link add nas0 type veth peer name nas1 netns nas; ip addr add 10.73.0.1/24 dev nas0; ip link set nas0 up
ip -n nas addr add 10.73.0.20/24 dev nas1; ip -n nas addr add 10.73.0.21/24 dev nas1; ip -n nas link set nas1 up
ip addr add 10.73.0.66/32 dev lo
cat > /run/t/smb.conf <<END
[global]
smb ports = 445 1445
server min protocol = SMB3
server signing = mandatory
unix charset = UTF-8
map to guest = never
load printers = no
log file = /run/t/smbd.log
pid directory = /run/t
[Pat]
path = /srv/nas/pat
read only = no
[Shared Docs]
path = /srv/nas/docs
read only = no
[Büro Süd]
path = /srv/nas/sued
read only = no
END",
        );
        sh("sed -i '/^pid directory/d' /run/t/smb.conf");
        samba(PASSWORD);
        let visits = Arc::new(AtomicU32::new(0));
        let listener = TcpListener::bind((FALSE, 445)).unwrap();
        let count = visits.clone();
        thread::spawn(move || {
            for _ in listener.incoming() {
                count.fetch_add(1, Ordering::SeqCst);
            }
        });

        let mock = Arc::new(Mock::with_clock(Clock::real()));
        mock.set_consoles(vec![mock_console::names::CONSOLE, FAST, SLOW, FALSE]);
        mock.world(|world| {
            for (address, id) in [(FAST, NAS), (SLOW, NAS), (FALSE, "std-somebody-else")] {
                world.set_console_at(address, id);
            }
        });
        let accounts = Accounts::new("/run/t/accounts".into(), Arc::new(Mocked(mock.clone())));
        let caller = Caller {
            uid: 0,
            administrator: true,
        };
        let key = MasterKey::generate().unwrap();
        let account = accounts.unlock(caller, Owner::Machine, &key).unwrap();
        let access = Access {
            uid: 1000,
            gid: 1000,
            mode: 0o750,
        };
        let mounts = Mounts::for_machine(Path::new(ROOT), Path::new(LIST), access);
        let site = SiteId("std-org-0001".into());
        let test = Self {
            mock,
            account,
            site,
            mounts,
            visits,
        };
        test.offer(&[FAST, SLOW], 445, PASSWORD);
        test
    }

    /// Changes the workspace and signs in to it anew.
    fn offer(&self, addresses: &[Ipv4Addr], port: u16, password: &str) {
        let shared = ["Shared Docs", "Büro Süd", "Not There"];
        let link = self.mock.world(|world| {
            world.change(|world| {
                world.offer_drive(addresses, port, &shared);
                let user = world.user.get_mut("organization").unwrap();
                user["services"]["drive"]["list"][0]["smb"]["password"] = password.into();
            });
            world.organization_link(true)
        });
        let step = self.account.sign_in(Start::Link(&link)).unwrap();
        assert!(matches!(step, Step::Done { site } if site == self.site));
    }

    fn drives(&self) -> Vec<Drive> {
        drives(&self.account.credential(&self.site).unwrap())
    }

    fn check(&self, address: Ipv4Addr, console: &str) -> account::Result<()> {
        let checked = self
            .account
            .check_console(&self.site, address, console, false);
        checked.map(drop)
    }

    fn mount(&self, share: &str) -> files::Result<PathBuf> {
        let drives = self.drives();
        let drive = drives.iter().find(|drive| drive.share == share).unwrap();
        let check = |address, console: &str| self.check(address, console);
        let done = self.mounts.mount(&self.site, drive, &check);
        done.map(|mounted| mounted.target.into())
    }

    fn update(&self) -> Vec<(String, Error)> {
        let check = |address, console: &str| self.check(address, console);
        self.mounts.update(&self.site, &self.drives(), &check)
    }

    fn machine_mounts(&self) {
        // Mounts of the person's own, one of them where ours are.
        sh("mkdir -p /mnt/own /mnt/unifi/own
            printf 'username=pat\npassword=' > /run/t/own; chmod 600 /run/t/own");
        let own = format!("username=pat\npassword={PASSWORD}\n");
        fs::write("/run/t/own", own).unwrap();
        sh(
            "mount -t cifs //10.73.0.20/Pat /mnt/own -o credentials=/run/t/own; mount -t tmpfs own /mnt/unifi/own",
        );
        let own = || sh("grep -E ' (/mnt/own|/mnt/unifi/own) ' /proc/mounts");
        let before = own();

        for share in ["Pat", "Shared Docs", "Büro Süd"] {
            let place = self.mount(share).unwrap();
            assert_eq!(place, Path::new(ROOT).join("Main").join(share));
            fs::write(place.join("note.txt"), share).unwrap();
        }
        assert_eq!(
            fs::read_to_string("/srv/nas/sued/note.txt").unwrap(),
            "Büro Süd"
        );
        let table = sh(&format!("grep ' {PAT} ' /proc/mounts"));
        for part in ["vers=3.1.1", "sec=ntlmsspi", "soft", "nosuid", "nodev"] {
            assert!(table.contains(part), "{part}: {table}");
        }
        let sessions = sh("cat /proc/fs/cifs/DebugData");
        assert!(sessions.contains("signed"), "{sessions}");
        let place = fs::metadata(PAT).unwrap();
        assert_eq!(
            (place.uid(), place.gid(), place.mode() & 0o777),
            (1000, 1000, 0o750)
        );
        let note = fs::metadata(format!("{PAT}/note.txt")).unwrap();
        assert_eq!(note.mode() & 0o777, 0o640);
        assert!(!try_sh(&format!("runuser -u sam -- ls {PAT}")).0);
        ok("three drives are mounted, signed, with SMB 3.1.1, for the user they are meant for");

        let id = || sh(&format!("findmnt -n -o ID {PAT}"));
        let first = id();
        assert_eq!(self.mount("Pat").unwrap(), Path::new(PAT));
        assert_eq!(self.update(), []);
        assert_eq!(id(), first);
        ok("mounting again and an update without a change do nothing");

        let open = fs::File::open(format!("{PAT}/note.txt")).unwrap();
        assert_eq!(
            self.mounts.unmount(&self.site, "site-1/Pat"),
            Err(Error::Busy)
        );
        assert_eq!(id(), first);
        drop(open);
        self.mounts.unmount(&self.site, "site-1/Pat").unwrap();
        assert!(!Path::new(PAT).exists());
        ok("a drive in use is not cut, and goes when it is free");

        self.mount("Pat").unwrap();
        let open = fs::File::open(format!("{PAT}/note.txt")).unwrap();
        self.mounts.sign_out(&self.site).unwrap();
        drop(open);
        assert_eq!(own(), before);
        assert!(!Path::new("/mnt/unifi/Main").exists() && !Path::new(LIST).exists());
        sh("umount /mnt/own /mnt/unifi/own; rmdir /mnt/own /mnt/unifi/own");
        nothing_left("after a sign-out");
        ok("a sign-out takes all of ours, in use or not, and none of the person's");

        self.offer(&[FAST], 1445, PASSWORD);
        self.mount("Pat").unwrap();
        assert!(sh("ss -Htn dst 10.73.0.20").contains(":1445"));
        self.mounts.sign_out(&self.site).unwrap();
        self.offer(&[FAST, SLOW], 445, PASSWORD);
        ok("another port is used when the workspace names one");
    }

    fn a_false_drive_gets_nothing(&self) {
        self.offer(&[FALSE], 445, PASSWORD);
        let error = self.mount("Pat").unwrap_err();
        assert_eq!(
            error,
            Error::NotChecked(account::Error::OtherConsole(FALSE))
        );
        self.offer(&[FALSE, FAST], 445, PASSWORD);
        self.mount("Pat").unwrap();
        assert!(sh(&format!("grep ' {PAT} ' /proc/mounts")).contains("addr=10.73.0.20"));
        self.mounts.sign_out(&self.site).unwrap();
        // The right name but another certificate than the first time.
        self.mock.replace_console_certificate();
        let error = self.mount("Pat").unwrap_err();
        let changed = matches!(&error, Error::NotChecked(account::Error::OtherConsole(_)));
        assert!(changed, "the first address: {error:?}");
        assert_eq!(
            self.visits.load(Ordering::SeqCst),
            0,
            "nobody even connected"
        );
        nothing_left("after false drives");
        ok("a false drive is not even connected to, and the next address is used");

        // The same machine with the right id is contacted, so the count means something.
        self.account.forget_certificates().unwrap();
        self.offer(&[FALSE], 445, PASSWORD);
        self.mock.world(|world| world.set_console_at(FALSE, NAS));
        self.mount("Pat").unwrap_err();
        assert!(self.visits.load(Ordering::SeqCst) > 0);
        self.mock
            .world(|world| world.set_console_at(FALSE, "std-somebody-else"));
        self.offer(&[FAST, SLOW], 445, PASSWORD);
        nothing_left("after a machine that is no drive");
        ok("the count of connections to the false drive works");
    }

    fn what_goes_wrong_is_said(&self) {
        assert_eq!(self.mount("Not There"), Err(Error::NoSuchFolder));
        nothing_left("after a folder that is not there");
        self.offer(&[FAST, SLOW], 445, "not the password");
        assert_eq!(self.mount("Pat"), Err(Error::Refused));
        nothing_left("after a wrong password");
        self.offer(&[FAST, SLOW], 445, PASSWORD);
        sh("mkdir -p /mnt/unifi/Main/Pat; echo mine > /mnt/unifi/Main/Pat/file");
        assert_eq!(self.mount("Pat"), Err(Error::PlaceTaken(PAT.into())));
        assert_eq!(fs::read_to_string(format!("{PAT}/file")).unwrap(), "mine\n");
        sh("rm /mnt/unifi/Main/Pat/file; rmdir /mnt/unifi/Main/Pat /mnt/unifi/Main");
        sh("mv /usr/sbin/mount.cifs /usr/sbin/away");
        assert_eq!(self.mount("Pat"), Err(Error::NeedsPackage("cifs-utils")));
        sh("mv /usr/sbin/away /usr/sbin/mount.cifs");
        nothing_left("after errors");
        ok(
            "a missing folder, a wrong password, a taken place and a missing program are told apart",
        );
    }

    /// Looks at the mounting program while it hangs.
    fn the_password_is_nowhere(&self) {
        hang(true);
        thread::scope(|scope| {
            let mount = scope.spawn(|| self.mount("Pat"));
            wait_until("the program runs", || try_sh("pgrep -x mount.cifs").0);
            let seen = sh(
                "for p in $(pgrep -x mount.cifs); do tr '\\0' '\\n' < /proc/$p/cmdline; tr '\\0' '\\n' < /proc/$p/environ; done",
            );
            assert!(seen.contains("credentials=/proc/self/fd/0") && !seen.contains("dr,ive"));
            let took = within(60, "a drive that hangs", || {
                assert_eq!(mount.join().unwrap(), Err(Error::TimedOut));
            });
            ok(&format!(
                "the password is not in an argument or a variable; a drive that hangs is given up after {took:.0} s"
            ));
        });
        hang(false);
        wait_until("the late mount is gone", || {
            sh("grep -c ' cifs ' /proc/mounts || true") == "0"
        });
        self.mounts.clean_up(&[]).unwrap();
        nothing_left("after a drive that hung");
    }

    fn a_drive_that_goes_away(&self) {
        self.mount("Pat").unwrap();
        fs::write(format!("{PAT}/note.txt"), "before").unwrap();
        sh("ip link set nas0 down");
        let took = within(20, "an update without the drive", || {
            assert_eq!(
                self.update(),
                [("site-1/Pat".to_owned(), Error::Unreachable(FAST))]
            );
        });
        within(2, "the list", || {
            assert_eq!(self.mounts.mounted().unwrap().len(), 1)
        });
        ok(&format!(
            "without the network an update says so after {took:.1} s"
        ));
        let took = within(90, "a program that reads", || {
            assert!(!try_sh(&format!("ls -l {PAT}/note.txt && cat {PAT}/note.txt")).0);
        });
        ok(&format!(
            "a program that reads from it gets an error after {took:.0} s"
        ));
        sh("ip link set nas0 up; ip addr replace 10.73.0.1/24 dev nas0");
        // The account does not ask a silent address again for 30 seconds.
        wait_until("the drive is back", || self.update().is_empty());
        assert_eq!(
            fs::read_to_string(format!("{PAT}/note.txt")).unwrap(),
            "before"
        );
        ok("after the network is back the drive works again");

        sh("ip link set nas0 down");
        let took = within(30, "a sign-out without the drive", || {
            self.mounts.sign_out(&self.site).unwrap();
        });
        nothing_left("after a sign-out without the drive");
        sh("ip link set nas0 up; ip addr replace 10.73.0.1/24 dev nas0");
        ok(&format!(
            "a sign-out while the drive is away takes {took:.1} s and leaves nothing"
        ));
    }

    fn the_drive_moves_and_changes_its_password(&self) {
        wait_until("the drive answers", || self.mount("Pat").is_ok());
        let at = |address: &str| sh(&format!("grep ' {PAT} ' /proc/mounts")).contains(address);
        assert!(at("addr=10.73.0.20"));
        self.offer(&[SLOW], 445, PASSWORD);
        assert_eq!(self.update(), []);
        assert!(at("addr=10.73.0.21"));
        ok("a drive that moved is mounted at its new address");

        samba(NEW_PASSWORD);
        self.offer(&[SLOW], 445, NEW_PASSWORD);
        assert_eq!(self.update(), []);
        fs::write(format!("{PAT}/note.txt"), "after").unwrap();
        ok("a drive with a new password is mounted again");
        self.mock.world(|world| {
            world.change(|world| {
                let user = world.user.get_mut("organization").unwrap();
                user["services"]["drive"]["list"][0]["enabled"] = false.into();
            });
        });
        self.offer(&[SLOW], 445, NEW_PASSWORD);
        assert_eq!(self.update(), []);
        nothing_left("after the drive was switched off");
        self.mock.world(|world| {
            let user = world.user.get_mut("organization").unwrap();
            user["services"]["drive"]["list"][0]["enabled"] = true.into();
        });
        samba(PASSWORD);
        self.offer(&[FAST, SLOW], 445, PASSWORD);
        ok("a drive that is no longer offered goes");
    }

    /// The example program, which signs in with a link of its own.
    fn program(&self, words: &str) -> Child {
        let mut hosts = self.mock.directory();
        hosts.retain(|(name, _)| cable() || !name.starts_with("10.73."));
        let hosts = hosts.into_iter();
        let hosts: serde_json::Map<_, _> = hosts
            .map(|(name, at)| (name, at.to_string().into()))
            .collect();
        let root = mock_console::seal::base64(&self.mock.root());
        let servers = json!({"hosts": hosts, "root": root});
        fs::write("/run/t/servers.json", servers.to_string()).unwrap();
        let link = self.mock.world(|world| world.organization_link(true));
        let mut child = Command::new("bash")
            .args(["-c", words])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        io::Write::write_all(&mut child.stdin.take().unwrap(), link.as_bytes()).unwrap();
        child
    }

    fn after_a_kill(&self) {
        hang(true);
        let mut program =
            self.program("exec /opt/tests/files --mock /run/t/servers.json mount site-1/Pat");
        wait_until("the program runs", || try_sh("pgrep -x mount.cifs").0);
        program.kill().unwrap();
        program.wait().unwrap();
        // As systemd does with everything a service started.
        sh("pkill -KILL -x mount.cifs");
        hang(false);
        assert!(Path::new(LIST).exists(), "the kill left something");
        wait_until("the late mount ended", || !try_sh("pgrep -x mount.cifs").0);
        self.mounts
            .clean_up(std::slice::from_ref(&self.site))
            .unwrap();
        nothing_left("after a kill in the middle");
        sh("rm -r /var/lib/unifi-remote-linux/try-*");
        ok("what a run that was killed while mounting left is removed at the next start");

        self.mount("Pat").unwrap();
        let access = Access {
            uid: 0,
            gid: 0,
            mode: 0o700,
        };
        let next = Mounts::for_machine(Path::new(ROOT), Path::new(LIST), access);
        next.clean_up(std::slice::from_ref(&self.site)).unwrap();
        assert_eq!(next.mounted().unwrap().len(), 1);
        next.clean_up(&[]).unwrap();
        nothing_left("after a start without the sign-in");
        ok("the next run keeps the mounts of a sign-in and takes those without one");

        self.mount("Pat").unwrap();
        sh(&format!("umount {PAT}; mount -t tmpfs theirs {PAT}"));
        next.clean_up(&[]).unwrap();
        assert_eq!(sh(&format!("findmnt -n -o SOURCE {PAT}")), "theirs");
        sh(&format!("umount {PAT}; rmdir -p {PAT} 2>/dev/null || true"));
        nothing_left("after a mount of someone else's");
        ok("what the person mounted at the same place stays");
    }

    fn desktop(&self) {
        sh("chmod 755 /run/t; chmod 644 /run/t/servers.json
            systemd-run -q --unit pat-session -p User=pat -p PAMName=login sleep infinity
            until [ -S /run/user/1000/bus ]; do sleep 0.2; done");
        const AS: &str = "exec runuser -u pat -- env XDG_RUNTIME_DIR=/run/user/1000 \
            DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus";
        let run = |words: &str| {
            let words =
                format!("{AS} /opt/tests/files --mock /run/t/servers.json --desktop {words}");
            let output = self.program(&words).wait_with_output().unwrap();
            let text = [output.stdout, output.stderr].concat();
            let text = String::from_utf8_lossy(&text).trim().to_owned();
            (output.status.success(), text)
        };
        let pat = |words: &str| try_sh(&format!("{AS} {words}"));
        let shown = || pat("gio mount -l").1;

        let (good, text) = run("mount 'site-1/Büro Süd'");
        assert!(good, "{text}");
        assert_eq!(text, "smb://pat@10.73.0.20/B%C3%BCro%20S%C3%BCd");
        assert!(
            pat(&format!("gio cat '{text}/note.txt'"))
                .1
                .contains("Büro Süd")
        );
        let (good, text) = run("mount site-1/Pat");
        assert!(good, "{text}");
        let folder = "/run/user/1000/gvfs/smb-share:server=10.73.0.20,share=pat,user=pat";
        wait_until("the folder is there", || {
            pat(&format!("cat '{folder}/note.txt'")).0
        });
        ok("a person's drives are mounted in their session and in their file manager's folder");

        // The person opens another folder themselves, the usual way.
        fs::write("/run/t/words", format!("\n{PASSWORD}\n")).unwrap();
        sh("chmod 644 /run/t/words");
        let theirs = "smb://pat@10.73.0.20/Shared%20Docs";
        let (good, text) = pat(&format!("bash -c \"gio mount '{theirs}' < /run/t/words\""));
        assert!(good, "{text}");
        // Theirs is used as it is, and not mounted again at the drive's other address.
        assert_eq!(run("mount 'site-1/Shared Docs'"), (true, theirs.to_owned()));
        let (good, text) = run("sign-out");
        assert!(good, "{text}");
        let left = shown();
        assert!(
            left.contains("ocs") && !left.contains("smb://pat@10.73.0.20/pat"),
            "{left}"
        );
        assert!(pat(&format!("gio mount -u '{theirs}'")).0);
        assert!(!shown().contains("smb://"));
        assert!(!Path::new("/run/user/1000/unifi-remote-linux/drives.json").exists());
        ok("a sign-out disconnects them, and not the folder the person had opened themselves");

        self.offer(&[FAST], 445, "not the password");
        let (good, text) = run("mount site-1/Pat");
        assert!(!good && text == Error::Refused.to_string(), "{text}");
        let visits = self.visits.load(Ordering::SeqCst);
        self.offer(&[FALSE], 445, PASSWORD);
        let (good, text) = run("mount site-1/Pat");
        assert!(
            !good && text.ends_with("Your password was not sent."),
            "{text}"
        );
        assert_eq!(self.visits.load(Ordering::SeqCst), visits);
        self.offer(&[FAST], 445, PASSWORD);
        assert!(!shown().contains("smb://"));
        ok("a wrong password is told apart, and a false drive is not connected to");

        assert!(run("mount site-1/Pat").0);
        sh("ip link set nas0 down");
        let took = within(60, "an update without the drive", || {
            let (_, text) = run("update");
            assert!(text.contains("cannot be reached"), "{text}");
        });
        sh("ip link set nas0 up; ip addr replace 10.73.0.1/24 dev nas0");
        ok(&format!(
            "without the network an update says so after {took:.1} s"
        ));
        wait_until("the drive is back", || {
            let (good, text) = run("update");
            good && text.is_empty() && pat("gio cat smb://pat@10.73.0.20/Pat/note.txt").0
        });
        ok("after the network is back the drive works again");
        sh("ip link set nas0 down");
        let took = within(60, "a sign-out without the drive", || {
            let (good, text) = run("sign-out");
            assert!(good, "{text}");
        });
        assert!(!shown().contains("smb://"));
        sh("ip link set nas0 up; ip addr replace 10.73.0.1/24 dev nas0");
        ok(&format!(
            "a sign-out while the drive is away takes {took:.1} s"
        ));
    }
}
