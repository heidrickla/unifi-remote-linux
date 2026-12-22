//! Mounts for the whole machine, by the kernel. Needs root and the package cifs-utils.

use crate::{
    drive::Drive,
    error::{Error, Result},
    mounts::Record,
    wait::{Running, within},
};
use nix::{
    errno::Errno,
    mount::{MntFlags, umount2},
    sys::statvfs::statvfs,
};
use std::{
    fs, io,
    io::Write,
    net::Ipv4Addr,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

/// Who may use the files of a mounted drive; the drive itself knows only the one login.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub uid: u32,
    pub gid: u32,
    /// For example `0o770` for a group; files get the same without the execute bits.
    pub mode: u32,
}

/// The name of a place below `root` that no other record has.
pub fn place(root: &Path, drive: &Drive, taken: &[Record]) -> Result<PathBuf> {
    let good = |c: char| c.is_alphanumeric() || " _-".contains(c);
    let site: String = drive
        .site_name
        .chars()
        .map(|c| if good(c) { c } else { '_' })
        .collect();
    let site: String = site.trim().chars().take(60).collect();
    let site = if site.is_empty() {
        "site".to_owned()
    } else {
        site
    };
    let named = |number: u32| match number {
        1 => root.join(&site).join(&drive.share),
        _ => root.join(format!("{site} {number}")).join(&drive.share),
    };
    let free = |path: &PathBuf| !taken.iter().any(|record| Path::new(&record.target) == path);
    (1..100)
        .map(named)
        .find(free)
        .ok_or(Error::Storage("too many sites have one name"))
}

pub fn mount(record: &Record, drive: &Drive, address: Ipv4Addr, access: Access) -> Result<()> {
    let target = Path::new(&record.target);
    let program = ["/usr/sbin/mount.cifs", "/sbin/mount.cifs"];
    let program = program.iter().find(|path| Path::new(path).exists());
    let program = program.ok_or(Error::NeedsPackage("cifs-utils"))?;
    make_place(target)?;
    let Access { uid, gid, mode } = access;
    let options = [
        // The login comes through a pipe that only this process and the program have.
        "credentials=/proc/self/fd/0".into(),
        // At least SMB 3.0, and every packet signed.
        "vers=3,sec=ntlmsspi".into(),
        // A drive that is gone gives errors after about three of these, instead of hanging.
        "soft,echo_interval=5".into(),
        "nosuid,nodev".into(),
        format!("uid={uid},gid={gid},forceuid,forcegid"),
        format!("dir_mode=0{mode:o},file_mode=0{:o}", mode & 0o666),
        format!("port={}", drive.port),
    ];
    let mut running = Running::start(
        Command::new(program)
            .arg(source(record, address))
            .arg(target)
            .args(["-o", &options.join(",")]),
        Duration::from_secs(20),
    )
    .map_err(|error| Error::System(error.kind().to_string()))?;
    if let Some(mut pipe) = running.child.stdin.take() {
        // A program that ended before reading says why itself.
        let _ = write!(
            pipe,
            "username={}\npassword={}\n",
            drive.user,
            drive.password.expose()
        );
    }
    let (status, text) = running.finish().ok_or(Error::TimedOut)?;
    if status.success() {
        Ok(())
    } else {
        Err(meaning(&text))
    }
}

/// The program's `mount error(13): ...`.
fn meaning(text: &str) -> Error {
    let number = text
        .split_once("mount error(")
        .and_then(|(_, rest)| rest.split_once(')'));
    let number = number.and_then(|(number, _)| number.parse().ok());
    match number.map(Errno::from_raw) {
        Some(Errno::EACCES | Errno::EPERM | Errno::EKEYREJECTED | Errno::EKEYEXPIRED) => {
            Error::Refused
        }
        Some(Errno::ENOENT | Errno::ENXIO) => Error::NoSuchFolder,
        Some(Errno::EHOSTDOWN | Errno::ETIMEDOUT | Errno::EAGAIN) => Error::TimedOut,
        Some(Errno::ENODEV) => Error::NeedsPackage("with the kernel's cifs module"),
        Some(other) => Error::System(format!("{other:?}")),
        None => Error::System("mount.cifs failed".into()),
    }
}

/// An empty folder that nobody can put anything into while the drive is not there.
fn make_place(target: &Path) -> Result<()> {
    let failed = |_: io::Error| Error::Storage("its folder cannot be made");
    if let Some(parent) = target.parent() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(parent)
            .map_err(failed)?;
    }
    match fs::DirBuilder::new().mode(0o500).create(target) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let taken = Error::PlaceTaken(target.into());
            let real = fs::symlink_metadata(target).is_ok_and(|there| there.is_dir());
            if !real || mounted_at(target)?.is_some() {
                return Err(taken);
            }
            let mut inside = fs::read_dir(target).map_err(failed)?;
            inside.next().map_or(Ok(()), |_| Err(taken))
        }
        other => other.map_err(failed),
    }
}

/// Removes the folders a mount needed as far as they are empty: its own, the site's and ours.
pub fn remove_place(target: &Path) {
    // `remove_dir` does nothing to a folder with something in it.
    for folder in target.ancestors().take(3) {
        if fs::remove_dir(folder).is_err() {
            break;
        }
    }
}

fn source(record: &Record, address: Ipv4Addr) -> String {
    format!("//{address}/{}", record.share)
}

/// Whether what is mounted at the record's place is what we mounted there.
pub fn is_present(record: &Record) -> Result<bool> {
    let found = mounted_at(Path::new(&record.target))?;
    Ok(found.is_some_and(|(kind, from)| {
        ["cifs", "smb3"].contains(&kind.as_str()) && from == source(record, record.address)
    }))
}

/// The type and the source of the mount on top at this place.
fn mounted_at(target: &Path) -> Result<Option<(String, String)>> {
    let table = fs::read_to_string("/proc/self/mountinfo");
    let table = table.map_err(|_| Error::Storage("the list of mounts cannot be read"))?;
    Ok(find_mount(&table, target))
}

fn find_mount(table: &str, target: &Path) -> Option<(String, String)> {
    let mut lines = table.lines().rev();
    lines.find_map(|line| {
        let (mount, from) = line.split_once(" - ")?;
        let place = mount.split(' ').nth(4)?;
        let mut from = from.split(' ');
        (Path::new(&plain(place)) == target)
            .then(|| Some((from.next()?.to_owned(), plain(from.next()?))))?
    })
}

/// The kernel writes spaces and a few others as `\040`.
fn plain(text: &str) -> String {
    let mut parts = text.split('\\');
    let mut bytes = parts.next().unwrap_or_default().as_bytes().to_vec();
    for part in parts {
        let code = part
            .get(..3)
            .and_then(|code| u8::from_str_radix(code, 8).ok());
        bytes.extend(code.or(Some(b'\\')));
        bytes.extend(part[if code.is_some() { 3 } else { 0 }..].bytes());
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Whether the drive answers now.
pub fn answers(record: &Record, limit: Duration) -> bool {
    let target = record.target.clone();
    within(limit, move || statvfs(target.as_str()).is_ok()).unwrap_or(false)
}

/// Unmounts after everything is written. With `anyway` the place is free afterwards in any case:
/// programs that still have files open keep them until they close them.
pub fn unmount(record: &Record, anyway: bool) -> Result<()> {
    let take = |flags, limit| {
        let target = record.target.clone();
        within(limit, move || {
            umount2(target.as_str(), flags | MntFlags::UMOUNT_NOFOLLOW)
        })
    };
    let done = match take(MntFlags::empty(), Duration::from_secs(10)) {
        Some(Ok(()) | Err(Errno::EINVAL | Errno::ENOENT)) => Ok(()),
        _ if anyway => {
            // First makes requests that wait for the drive fail, which some kernels refuse.
            let _ = take(MntFlags::MNT_FORCE, Duration::from_secs(5));
            match take(MntFlags::MNT_DETACH, Duration::from_secs(5)) {
                Some(Ok(()) | Err(Errno::EINVAL | Errno::ENOENT)) => Ok(()),
                Some(Err(error)) => Err(Error::System(format!("{error:?}"))),
                None => Err(Error::TimedOut),
            }
        }
        Some(Err(Errno::EBUSY)) => Err(Error::Busy),
        Some(Err(error)) => Err(Error::System(format!("{error:?}"))),
        None => Err(Error::TimedOut),
    };
    if done.is_ok() {
        remove_place(Path::new(&record.target));
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mounts_are_found_by_their_place() {
        let table = "36 35 98:0 / /mnt/unifi/Main/Pat rw - ext4 /dev/sda1 rw\n\
            37 35 0:44 / /mnt/unifi/Main/Pat rw,nosuid shared:1 - cifs //10.0.0.1/Pat rw,vers=3\n\
            38 35 0:45 / /mnt/unifi/Main/Shared\\040Docs rw - cifs //10.0.0.1/Shared\\040Docs rw\n";
        let at = |path| find_mount(table, Path::new(path));
        let cifs = |from: &str| Some(("cifs".to_owned(), from.to_owned()));
        assert_eq!(
            at("/mnt/unifi/Main/Pat"),
            cifs("//10.0.0.1/Pat"),
            "the one on top"
        );
        assert_eq!(
            at("/mnt/unifi/Main/Shared Docs"),
            cifs("//10.0.0.1/Shared Docs")
        );
        assert_eq!(at("/mnt/unifi/Main"), None);
        assert_eq!(plain("a\\134b\\9"), "a\\b\\9");
    }

    #[test]
    fn the_programs_errors_have_a_meaning() {
        let said = |text| meaning(text);
        assert_eq!(said("mount error(13): Permission denied\n"), Error::Refused);
        assert_eq!(said("mount error(2): No such file"), Error::NoSuchFolder);
        assert_eq!(
            said("mount error(22): Invalid"),
            Error::System("EINVAL".into())
        );
        assert_eq!(said("?"), Error::System("mount.cifs failed".into()));
    }
}
