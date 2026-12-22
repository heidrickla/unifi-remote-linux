//! The machine's trust store, for each family of distributions. Run as root.

use crate::authority::Authority;
use std::{
    fmt,
    fs::{self, OpenOptions, Permissions},
    io::{self, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const PREFIX: &str = "unifi-remote-linux-";
const SUFFIX: &str = ".crt";
const PROGRAMS: [&str; 2] = ["usr/sbin", "usr/bin"];

struct Family {
    /// Where an administrator's own certificates go.
    folder: &'static str,
    program: &'static str,
    after_install: &'static [&'static str],
    after_removal: &'static [&'static str],
}

/// No two of these folders exist on the same system.
const FAMILIES: [Family; 4] = [
    // Debian, Ubuntu
    Family {
        folder: "usr/local/share/ca-certificates",
        program: "update-ca-certificates",
        after_install: &[],
        after_removal: &["--fresh"],
    },
    // Fedora, RHEL
    Family {
        folder: "etc/pki/ca-trust/source/anchors",
        program: "update-ca-trust",
        after_install: &["extract"],
        after_removal: &["extract"],
    },
    // openSUSE
    Family {
        folder: "etc/pki/trust/anchors",
        program: "update-ca-certificates",
        after_install: &[],
        after_removal: &[],
    },
    // Arch
    Family {
        folder: "etc/ca-certificates/trust-source/anchors",
        program: "update-ca-trust",
        after_install: &["extract"],
        after_removal: &["extract"],
    },
];

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// This system keeps its certificates in a way this app does not know, or not at all.
    UnknownSystem,
    /// The administrator did not say yes.
    NotApproved,
    /// The workspace took it back while the question was open.
    NotOfferedAnyMore,
    /// A file under our name holds something else. It is left alone.
    Changed(PathBuf),
    File(io::ErrorKind),
    /// The system's own program failed. After an install the certificate was taken out again.
    Update,
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::File(error.kind())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::UnknownSystem => f.write_str(
                "This system's certificate store was not found. Install the package \"ca-certificates\" and try again.",
            ),
            Self::NotApproved => f.write_str("Nothing was installed."),
            Self::NotOfferedAnyMore => {
                f.write_str("The workspace no longer asks for this certificate. Nothing was installed.")
            }
            Self::Changed(path) => write!(
                f,
                "{} was changed by someone else and was left alone. Look at it and delete it yourself.",
                path.display()
            ),
            Self::File(kind) => write!(f, "The certificate store cannot be changed: {kind}."),
            Self::Update => f.write_str("The system could not update its certificate store."),
        }
    }
}

/// What an administrator is asked before a certificate is installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question<'a> {
    pub authority: &'a Authority,
}

impl Question<'_> {
    /// What it allows, in one sentence. Show the subject, the fingerprint and the dates with it.
    pub fn meaning(&self) -> String {
        format!(
            "This lets {} read the encrypted web traffic of every program and every user on this computer.",
            self.authority.site
        )
    }

    /// Where it does not reach.
    pub fn limits(&self) -> &'static str {
        "Firefox and some other programs keep certificates of their own. They are not changed."
    }
}

/// Someone who may decide for the whole machine.
pub trait Administrator {
    /// Shows the question with "No" as the default, and has polkit confirm that an administrator
    /// answers. True only for a yes: a closed window, a time limit or nobody to ask is a no.
    fn approves(&mut self, question: &Question) -> bool;
}

/// The trust store of this machine.
#[derive(Debug)]
pub struct Store {
    folder: PathBuf,
    program: PathBuf,
    after_install: &'static [&'static str],
    after_removal: &'static [&'static str],
}

impl Store {
    pub fn find() -> Result<Self, Error> {
        Self::find_in(Path::new("/"))
    }

    fn find_in(root: &Path) -> Result<Self, Error> {
        let program = |name| {
            let mut places = PROGRAMS.iter().map(|folder| root.join(folder).join(name));
            places.find(|path| path.is_file())
        };
        let mut found = FAMILIES.iter().filter_map(|family| {
            let folder = root.join(family.folder);
            folder.is_dir().then_some(Self {
                folder,
                program: program(family.program)?,
                after_install: family.after_install,
                after_removal: family.after_removal,
            })
        });
        found.next().ok_or(Error::UnknownSystem)
    }

    /// Asks an administrator and installs. `still_offered` is asked after the yes, since that can
    /// take minutes: look at the credential again and see whether it still has this certificate.
    pub fn install(
        &self,
        authority: &Authority,
        administrator: &mut dyn Administrator,
        still_offered: impl FnOnce(&Authority) -> bool,
    ) -> Result<(), Error> {
        if !administrator.approves(&Question { authority }) {
            return Err(Error::NotApproved);
        }
        if !still_offered(authority) {
            return Err(Error::NotOfferedAnyMore);
        }
        let path = self.path(&authority.sha1);
        self.ours(&authority.sha1)?;
        // Written beside and renamed, so that the system never reads half a certificate.
        let new = path.with_extension("new");
        let written = remove(&new).and_then(|()| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o644)
                .open(&new)?;
            file.write_all(authority.to_pem().as_bytes())?;
            file.set_permissions(Permissions::from_mode(0o644))?;
            file.sync_all()?;
            fs::rename(&new, &path)
        });
        if let Err(error) = written {
            let _ = remove(&new);
            return Err(error.into());
        }
        self.update(self.after_install).inspect_err(|_| {
            let undone = remove(&path).is_ok() && self.update(self.after_removal).is_ok();
            if !undone {
                log::error!("a certificate that failed to install could not be taken out again");
            }
        })
    }

    /// The certificates this app installed. Nobody else's are listed or touched.
    pub fn installed(&self) -> Result<Vec<Authority>, Error> {
        let mut found = Vec::new();
        for entry in fs::read_dir(&self.folder)? {
            let name = entry?.file_name();
            let sha1 = name
                .to_str()
                .and_then(|name| name.strip_prefix(PREFIX)?.strip_suffix(SUFFIX));
            let Some(sha1) = sha1.filter(|sha1| is_sha1(sha1)) else {
                continue;
            };
            match self.ours(sha1) {
                Ok(Some(authority)) => found.push(authority),
                Ok(None) => {}
                Err(error) => log::warn!("{error}"),
            }
        }
        found.sort_by(|a, b| a.sha1.cmp(&b.sha1));
        Ok(found)
    }

    /// Takes one of ours out. One that is gone already is no error, and the store is updated all
    /// the same, so that a removal which was interrupted can be finished by asking again.
    pub fn remove(&self, sha1: &str) -> Result<(), Error> {
        if !is_sha1(sha1) {
            return Err(Error::File(io::ErrorKind::InvalidInput));
        }
        self.ours(sha1)?;
        remove(&self.path(sha1))?;
        self.update(self.after_removal)
    }

    /// Takes all of ours out, when the app is uninstalled.
    pub fn remove_all(&self) -> Result<(), Error> {
        for authority in self.installed()? {
            remove(&self.path(&authority.sha1))?;
        }
        self.update(self.after_removal)
    }

    fn path(&self, sha1: &str) -> PathBuf {
        self.folder.join(format!("{PREFIX}{sha1}{SUFFIX}"))
    }

    /// The certificate in our file of that name, or `None` when there is no such file.
    fn ours(&self, sha1: &str) -> Result<Option<Authority>, Error> {
        let path = self.path(sha1);
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
            Ok(about) if !about.is_file() => return Err(Error::Changed(path)),
            Ok(_) => {}
        }
        let text = String::from_utf8(fs::read(&path)?).ok();
        let authority = text.and_then(|text| Authority::from_pem(&text));
        match authority.filter(|authority| authority.sha1 == sha1) {
            Some(authority) => Ok(Some(authority)),
            None => Err(Error::Changed(path)),
        }
    }

    fn update(&self, arguments: &[&str]) -> Result<(), Error> {
        let output = Command::new(&self.program)
            .args(arguments)
            .env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .stdin(Stdio::null())
            .output()?;
        if output.status.success() {
            return Ok(());
        }
        let said = String::from_utf8_lossy(&output.stderr);
        log::error!("{} failed: {}", self.program.display(), said.trim());
        Err(Error::Update)
    }
}

fn is_sha1(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authority::tests::authority;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A system of one family whose program only writes down how it was called, and fails when a
    /// file says so.
    struct System(PathBuf, Store);

    impl System {
        fn new(family: usize) -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            let root =
                std::env::temp_dir().join(format!("uur-trust-{}-{number}", std::process::id()));
            let Family {
                folder, program, ..
            } = FAMILIES[family];
            fs::create_dir_all(root.join(folder)).unwrap();
            fs::create_dir_all(root.join("usr/sbin")).unwrap();
            let path = root.join("usr/sbin").join(program);
            let script = format!(
                "#!/bin/sh\necho \"run $*\" >> {0}/log\n[ ! -e {0}/fail ]\n",
                root.display()
            );
            fs::write(&path, script).unwrap();
            fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();
            let store = Store::find_in(&root).unwrap();
            Self(root, store)
        }

        fn log(&self) -> String {
            fs::read_to_string(self.0.join("log")).unwrap_or_default()
        }

        fn files(&self) -> usize {
            fs::read_dir(&self.1.folder).unwrap().count()
        }
    }

    impl Drop for System {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct Says(bool, Vec<String>);

    impl Administrator for Says {
        fn approves(&mut self, question: &Question) -> bool {
            self.1.push(question.meaning());
            self.0
        }
    }

    fn yes() -> Says {
        Says(true, Vec::new())
    }

    #[test]
    fn each_family_installs_lists_and_removes() {
        for family in 0..FAMILIES.len() {
            let system = System::new(family);
            let (one, two) = (authority("One"), authority("Two"));
            system.1.install(&one, &mut yes(), |_| true).unwrap();
            system.1.install(&two, &mut yes(), |_| true).unwrap();
            // Once more changes nothing.
            system.1.install(&two, &mut yes(), |_| true).unwrap();
            assert_eq!(system.1.installed().unwrap().len(), 2);
            let mode = fs::metadata(system.1.path(&one.sha1))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o644);
            system.1.remove(&one.sha1).unwrap();
            system.1.remove(&one.sha1).unwrap();
            let left = system.1.installed().unwrap();
            assert_eq!(
                left.iter().map(|a| &a.sha256).collect::<Vec<_>>(),
                [&two.sha256]
            );
            system.1.remove_all().unwrap();
            assert_eq!(system.files(), 0);
            let calls = |arguments: &[&str]| format!("run {}\n", arguments.join(" "));
            let (add, take) = (calls(system.1.after_install), calls(system.1.after_removal));
            assert_eq!(system.log(), add.repeat(3) + &take.repeat(3));
        }
        assert_eq!(
            Store::find_in(Path::new("/nonexistent")).unwrap_err(),
            Error::UnknownSystem
        );
    }

    #[test]
    fn nothing_is_installed_without_a_yes() {
        let system = System::new(0);
        let one = authority("One");
        let mut no = Says(false, Vec::new());
        assert_eq!(
            system.1.install(&one, &mut no, |_| true),
            Err(Error::NotApproved)
        );
        assert_eq!(
            no.1,
            [
                "This lets Main read the encrypted web traffic of every program and every user on this computer."
            ]
        );
        let taken_back = system.1.install(&one, &mut yes(), |_| false);
        assert_eq!(taken_back, Err(Error::NotOfferedAnyMore));
        // Each one is asked about by itself, also when it was there before.
        system.1.install(&one, &mut yes(), |_| true).unwrap();
        assert!(
            system
                .1
                .install(&authority("Two"), &mut no, |_| true)
                .is_err()
        );
        assert!(system.1.install(&one, &mut no, |_| true).is_err());
        assert_eq!((system.files(), system.log().as_str()), (1, "run \n"));
    }

    #[test]
    fn a_failed_update_leaves_nothing_behind() {
        let system = System::new(1);
        fs::write(system.0.join("fail"), "").unwrap();
        let one = authority("One");
        assert_eq!(
            system.1.install(&one, &mut yes(), |_| true),
            Err(Error::Update)
        );
        assert_eq!(system.files(), 0);
        // A removal that was interrupted is finished by asking again.
        fs::remove_file(system.0.join("fail")).unwrap();
        system.1.install(&one, &mut yes(), |_| true).unwrap();
        fs::write(system.0.join("fail"), "").unwrap();
        assert_eq!(system.1.remove(&one.sha1), Err(Error::Update));
        fs::remove_file(system.0.join("fail")).unwrap();
        assert_eq!(system.1.remove(&one.sha1), Ok(()));
    }

    #[test]
    fn what_is_not_ours_stays() {
        let system = System::new(2);
        let (own, other) = (authority("Own"), authority("Other"));
        let folder = &system.1.folder;
        let outside = system.0.join("outside");
        fs::write(&outside, other.to_pem()).unwrap();
        // The administrator's own copy of the same one, one that only looks like ours, one whose
        // content is another, and a link.
        fs::write(folder.join("company.crt"), own.to_pem()).unwrap();
        fs::write(folder.join(format!("{PREFIX}company.crt")), other.to_pem()).unwrap();
        let changed = system.1.path(&"a".repeat(40));
        fs::write(&changed, other.to_pem()).unwrap();
        let link = system.1.path(&other.sha1);
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        system.1.install(&own, &mut yes(), |_| true).unwrap();

        assert_eq!(system.1.installed().unwrap().len(), 1);
        for path in [&changed, &link] {
            let sha1 = path
                .file_stem()
                .unwrap()
                .to_str()
                .unwrap()
                .replace(PREFIX, "");
            assert_eq!(system.1.remove(&sha1), Err(Error::Changed(path.clone())));
        }
        for wrong in ["", "../company", "company", &"A".repeat(40)] {
            assert!(
                matches!(system.1.remove(wrong), Err(Error::File(_))),
                "{wrong}"
            );
        }
        system.1.remove_all().unwrap();
        assert_eq!(system.files(), 4);
        assert!(outside.is_file());
        assert_eq!(
            fs::read_to_string(folder.join("company.crt")).unwrap(),
            own.to_pem()
        );
    }
}
