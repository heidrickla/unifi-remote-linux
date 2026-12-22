# How the service uses the account library

`crates/account` signs in to UniFi workspaces and keeps the sign-ins. It follows the specification. The service owns the socket, polkit, notifications and everything that is connected with a credential; the library owns links, requests to servers, certificates, encryption, files and the times at which things are due. It starts no thread that outlives a call and holds no timer.

## Owners and keys

One `Accounts` for the whole service, on a folder only root can enter, for example `/var/lib/unifi-remote-linux/accounts`. Each owner has a folder in it and a key of their own.

```rust
let accounts = Accounts::new(folder, Arc::new(Machine));
let caller = Caller { uid, administrator };
let account = accounts.get(caller, Owner::User(uid))?;
```

`Caller` comes from the socket's peer credentials and, for the machine's account, from polkit. Never fill it from what a request says. Every way to an account checks it: a user reaches only their own, nobody else's, not even as root; the machine's account needs an administrator. `Accounts::all_open` has no caller and is for the service's own timers only.

| Owner | Key | Who fetches it |
|---|---|---|
| `Machine` | `machine_key(folder, in_use)`: systemd's `$CREDENTIALS_DIRECTORY`, else a credential sealed with `systemd-creds`, else a file only root can read | the service at start |
| `User(uid)` | `desktop_key(in_use)`: the user's Secret Service | the per-user process, which sends the 32 bytes of `MasterKey::expose` to the service over its socket |

1. Ask `accounts.in_use(caller, owner)`. It says whether there are files under an earlier key. Pass it on: with files and no key the functions refuse instead of making a new key that would lose them.
2. `accounts.unlock(caller, owner, &key)`. A wrong key is an error and changes nothing.
3. `accounts.lock(owner)` when a user's last session ends, unless something of theirs has to stay connected. It stops requests and forgets the key and the credentials.

`machine_key` also says where the key is kept (`KeptIn`), for the one sentence setup shows. Keep its folder outside the accounts' folder. A user without a Secret Service gets an error that points to the machine's account; there is no fallback in the clear.

The per-user process may also use the library by itself, as the test program does, with a folder in the user's home.

## Signing in

`sign_in` and `answer` give the next `Step`. One sign-in waits at a time; starting another replaces one that only waits.

| Call | When |
|---|---|
| `sign_in(Start::Link(text))` | a link was opened or pasted; also one that comes back from the browser |
| `sign_in(Start::Organization(name))` | the person typed a name |
| `sign_in(Start::Again(site))` | "Sign in again"; a single console needs a new invitation and says so |
| `answer(Answer::Code / Password / ReturnLink)` | the step asked for it |
| `cancel_sign_in()` | the person closed the window |

| Step | Do |
|---|---|
| `Code` | ask for four digits |
| `Password { organization }` | ask for the directory's user name and password |
| `Browser { organization, url }` | open the address as the user, or print it |
| `Done { site }` | finished |

After an error the same step still waits, for 15 minutes in all, so a mistyped code can be corrected. Links, codes and passwords are secrets: read them from the input or the socket, never from arguments. A `Link::VpnSession` is not a sign-in; look with `Link::parse` first and give it to the VPN.

## Time and events

Run one thread for each open account:

```rust
loop {
    account.run_due();
    for event in account.take_events() { act(event); }
    wait_until(account.next_due(), or something_changed);
}
```

`run_due` refreshes each site every 300 s (sooner after an outage, from 20 s doubling to 240 s), ends sign-ins, warns, tells hubs about capabilities and repeats sign-outs. It blocks for as long as the servers take. Other calls work meanwhile. Wake the thread when a sign-in finished, after `network_changed` and after a resume. Events also come from other calls, so take them after each.

| Event | Act |
|---|---|
| `SignedIn { other_person }` | when true, first remove what the person before had connected |
| `Changed { changes }` | `Lost`: disconnect; `Changed`: apply; `Gained`: offer |
| `ExpiresSoon { minutes }` | notify and offer to sign in again |
| `ExpiredButWorks` | notify only |
| `Ended { why }` | disconnect VPN, WiFi, drives, wired and sharing; keep the site; show "Sign in again" |
| `SignedOut` | remove every profile, mount and password of the site; ask about its CA |
| `CertificateChanged` | show both fingerprints; on yes `trust_certificate(console, address, &offered)` with the one shown |

Also call:

- `refresh(site)` when the window opens or the person asks. `TooSoon` is not an error: the next one is planned.
- `network_changed()` when the network is another one or back.
- `set_capabilities(["screenshare"])` only while screen sharing is set up on this machine.
- `listen_to_console(site)` on a thread of its own while the site's console is on the network. It returns when the connection is lost: start it again at most three times in a row, then 5 s after a network change and when the session is unlocked. `NotOffered` means never.

## For VPN, WiFi, files and the rest

- `credential(site)?.services()` gives what the person may use, in one form for both kinds of workspace, with groups already applied. `credential_to_connect` is the same and waits up to 1.5 s for a refresh that is running. Both refuse once the sign-in has ended. Ask each time instead of keeping a copy.
- `Services::inspection` is `None` while the state is unknown: then install nothing and remove nothing.
- `call_hub(site, method, path, body)` signs a request to the hub, for VPN sessions.
- `vpn_sign_in_address`, `is_hub_of`, `vpn_session` and `set_vpn_session` are for `crates/vpn` alone, which [vpn-api.md](vpn-api.md) describes. The session is kept encrypted with the site and goes with it.
- `call_console(site, method, path, body)` sends one to the site's console on the network with the person's session, after checking the console.
- `check_console(site, address, console, public_proxy)` checks any address, for example of a drive, and remembers its certificate. Send no password to an address that fails it.

## Errors

`Error` prints as a sentence for the person, without a secret in it. Some deserve their own treatment:

| Error | Meaning |
|---|---|
| `AppRefused` | the server turned this app away, not the person. Stop and report it; never send another name |
| `Server { code }` | `code.as_str()` is the server's code; the sentence is ours |
| `Unreachable`, `TryLater(seconds)` | try again later; the sign-in is not affected |
| `JoinNetwork(name)` | the invitation works only on that network |
| `CertificateChanged` | also comes as an event, once |
| `SignInAgain`, `NeedsNewInvitation`, `MovedToOrganization` | the person has to sign in differently |
| `Key`, `Storage` | the files or their key cannot be used; nothing was replaced |

Nothing is logged above debug level except stored files that cannot be read or written, and no log line names a path, a header or a value. `SiteStatus`, `Event`, `Step`, `Refreshed` and `SignedOut` serialize to JSON for the socket. `Credential` does not, on purpose.

## The machine's unit

For a key that is bound to the machine and never in a folder of ours:

```ini
[Service]
LoadCredentialEncrypted=unifi-remote-linux-account:/etc/credstore.encrypted/unifi-remote-linux-account
```

with a credential made by `systemd-creds encrypt --name=unifi-remote-linux-account - <file>` from 32 random bytes in base64. Without it `machine_key` makes one itself.

## Trying it

`cargo run --example account` in `crates/account` has `login`, `logout`, `status` and `refresh`. `mock-console <folder>` runs the invented servers and writes `servers.json`, which `--mock` takes; without `--mock` the program talks to real servers. `tests/two-users.sh` runs both for two users in a container.
