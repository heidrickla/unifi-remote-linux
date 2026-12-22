# How the service uses WiFi, wired sign-in and drives

`crates/nm` signs in to WiFi and wired networks through NetworkManager, and `crates/files` mounts UniFi drives. They follow the specification and take what they need from `crates/account` ([account-api.md](account-api.md)). Both only do what they are told: no thread outlives a call for long, and no timer runs. All calls block, so make them on a thread of their own. The service checks who may ask before it calls; neither crate does.

## Networks

One `Nm` for the whole service, as root. `Nm::new(Path::new(nm::CERTIFICATES))` fails with `NoNetworkManager` when it is not running, and never starts it.

`Who { owner, site }` says whose sign-in it is. `Owner::Machine` makes a profile that works before anyone signs in and for everyone. `Owner::User(uid)` makes one that only that user can see and that is up only while they have a session.

| Call | When |
|---|---|
| `clean_up(&signed_in)` | at the start, with every sign-in that is still good: removes attempts a killed run left and profiles without a sign-in |
| `join(&who, access, interrupt)` | the person chose WiFi; `choose(&services.wifi)` gives the network to offer first |
| `wired(&who, access, &Ports::All, interrupt)` | wired sign-in is on; call it again after a change of adapters |
| `update(&who, &services)` | after `Changed { changes }` with `Wifi` or `Wired` |
| `leave(&who, Kind::Wifi)` | the person turned it off |
| `sign_out(&who)` | `Ended` and `SignedOut` |
| `profiles()` | for showing |
| `wait_for_change(limit)` | on a thread of its own, to know when to call `wired` again |

- `Interrupt::No` never cuts a connection that is not of the same sign-in: `join` answers `InUse` with the interface and the connection's name. Ask the person, say that remote sessions over it will drop, and only on yes repeat with `Interrupt::Yes`. When the new network does not work, the earlier connection is brought back.
- A new profile is tried in memory first and saved when it has worked. A profile with a changed password takes the place of the old one only then. `leave` and `sign_out` end an attempt that is running, which gives `Cancelled`. When a connection of ours goes, NetworkManager connects what the person has there by itself again.
- After joining, NetworkManager reconnects by itself, also after a restart. The service needs no retries.
- `wired` answers for each port: `SignedIn`, `Waiting` (the profile is in place and used when the cable is connected the next time) or an error. A port in use is `Waiting` with `Interrupt::No`. On a port that does not ask for 802.1X the person's own profile follows after about 15 seconds, once for each time the cable is connected.
- One sign-in has the wired profiles at a time; another gets `OtherWorkspace`. Ask which one it should be.
- A profile is ours when it has our mark as its `connection.stable-id` and that mark names the profile's own UUID. Everything else, a copy of ours among it, is never changed.

The password goes over the system bus into NetworkManager's own file, which only root reads. The certificate for checking the server goes to `/etc/pki/unifi-remote-linux/<uuid>.pem`. Without that certificate there is no profile. The server's name is taken from the server certificate in the credential, else from the entry's `domain`. When neither names it, only the certificate is checked, and a public authority is refused.

`ServerNotTrusted` deserves a warning of its own: another machine answered as the network, and the password was not sent. `Refused` means the right server did not accept the login.

## Drives

`drives(&credential)` lists every folder, those that cannot be connected with the reason in `unavailable`. A `Drive` serializes for the window without its login. Remember the person's choice by its `id`.

| | Whole machine | Desktop |
|---|---|---|
| Made with | `Mounts::for_machine(root, list, access)` | `Mounts::for_desktop(list)` |
| Runs in | the root service | the per-user process |
| `root` | `/mnt/unifi`; drives are at `<root>/<site>/<share>` | none; `Mounted::target` is an address for `xdg-open` |
| `list` | `/var/lib/unifi-remote-linux/drives.json` | `$XDG_RUNTIME_DIR/unifi-remote-linux/drives.json` |
| Needs | cifs-utils | gvfs-backends, `gio` |

`Access { uid, gid, mode }` says who may use the files, since the drive knows only one login. Setup asks for it; the default should be root alone.

Every call that may connect takes a check, and there is no way to mount without one:

```rust
let public_proxy = credential.has_feature("ucore_public_proxy");
let check = |address, console: &str| {
    account.check_console(&site, address, console, public_proxy).map(drop)
};
let place = mounts.mount(&site, &drive, &check)?.target;
```

| Call | When |
|---|---|
| `clean_up(&signed_in)` | at the start; then `mount` what was chosen |
| `mount(&site, &drive, &check)` | the person switched a drive on, or the machine started |
| `update(&site, &drives, &check)` | after a change of the credential, `network_changed`, a resume, and every minute while something is mounted |
| `unmount(&site, id)` | the person switched it off; `Busy` while programs use it |
| `sign_out(&site)` | `Ended` and `SignedOut`; also takes drives in use |
| `mounted()` | for showing |

- `update` gives the drives with trouble and why. `Unreachable` is no reason to unmount: programs get errors after about half a minute instead of hanging, and the drive works again when it is back. A sign-out while the drive is away took 10 seconds for the whole machine and 22 on a desktop.
- The password goes through a pipe to `mount.cifs` or `gio` and is not stored. For the whole machine SMB 3 and signing are required.
- A drive the person opened in the file manager stays theirs, also after a sign-out.

The unit must not have a mount namespace of its own (`PrivateMounts`, `PrivateTmp`, `ProtectSystem` and similar), or nobody else sees the mounts. Keep systemd's default `KillMode`, so that a mounting program ends with the service.

## The machine account

A server uses `Owner::Machine` for both. At its start the service unlocks the machine's account, calls both `clean_up`, then `wired` and `mount` for what setup chose. WiFi and wired profiles come up earlier, by NetworkManager itself.

## Trying it

The examples `nm` and `files` do each call from the command line. `tests/net-files-vm/run.sh` runs the tests that need NetworkManager, radios, Samba and GVFS in a virtual machine; everywhere else these tests do nothing. The script's head says how to build what it needs.
