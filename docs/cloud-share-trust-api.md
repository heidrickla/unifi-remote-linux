# How the service uses cloud, share and trust

Three libraries beside `account` ([account-api.md](account-api.md)). They follow the specification and "Approval for screen sharing" and "Only watching" in [design.md](design.md). None has a window, and none talks to a person except through a trait.

| Crate | Does | Needs from the service |
|---|---|---|
| `cloud` | one broker connection for each site; one request to a console that is not on this network | a thread for each site, a WebRTC connection as `cloud::Peer` |
| `share` | decides who sees the screen and who controls it | `Clock`, `Person`, and someone who carries out its `Action`s |
| `trust` | checks, installs and removes a workspace's certificate authority; reads the managed setup | root, `Administrator` |

## cloud

```rust
let mut link = SiteLink::new(account, platform, site)?;
let waker = link.waker();      // ends a poll from another thread
loop {
    for event in link.poll(Duration::from_secs(60)) { act(event); }
}
```

`poll` waits and does whatever is due: it connects, renews the keys ten minutes before they expire with a new connection beside the old one, and tries again after 10 s, doubling up to 5 minutes. Call `try_now` after a network change, a resume or a new credential. After `Event::Stopped` nothing is tried until `try_now`; its error is for the person. Only organizations have these messages; a single console stops with `NotOffered`.

`ask_console(line, platform, who, peer, path, body)` sends one POST over a data channel, with `Account::line` as the line. It blocks for up to about two minutes and can be cancelled through the line. The peer makes the offer and the channel, passes events on and calls the waker whenever there is a new one.

## share

One `Share` for each person who is signed in to a site: the service for sign-ins has it (`crates/connect/src/sharing.rs`), and the person's desktop session does what it says (`crates/agent/src/sharing.rs`). See "Who holds a shared screen" in [design.md](design.md). After every call, and when `next_due` is over, call `run_due` and carry out `take_actions` in their order.

| Service | Share |
|---|---|
| a site is signed in, or removed | `set_site(id, name, device_id)`, `remove_site(id)` |
| `Event::Up`, `Event::Down` | `signal(site, up)` |
| `Event::Message` | `receive(site, peer, request, payload)` |
| nobody is at the desktop, or a program is missing; a viewer uses Remote Desktop | `set_able(No(reason))`, `set_able(Busy)` |
| the setting, or `Flag::RefuseUnansweredScreenSharing` | `set_silence` |
| one of our own windows asks for something | `set_dialog` |
| the Stop button; the button that takes control back | `stop`, `revoke_control` |
| what the picture and its connection do | `media(Media)` |

### Asking the person

1. `Person::ask` begins to show a question with Allow, Refuse and the countdown, and returns at once. False means there is nowhere to show it, and the request is refused.
2. Call `shown(id)` when it is really in sight. On a locked screen, call it when the lock screen is up and the question would be in sight without it. The 30 seconds begin here. Without this call within 5 s the request is refused: a question nobody could see is not silence.
3. `answer(id, Allow | Refuse | Gone)`. `Gone` means the window went away without an answer, and refuses.
4. `withdraw(id)` says that the question is settled. An answer to it later is ignored, except that a refusal which arrives after the countdown ended still takes back what it allowed: the session, the control or the added time.

Pass `Refuse` on even when the countdown looks over; it wins. The countdown goes by `Clock::awake` (`CLOCK_MONOTONIC`), which stands still in sleep; everything else by `Clock::uptime` (`CLOCK_BOOTTIME`).

A session begins as view only. Control and more time are each a question of their own, with their own countdown. The names in a question are what the viewer calls itself; show them as a claim.

### Carrying out actions

- `Start` shows the whole screen, whoever allowed it: the primary monitor first, and Ctrl+Alt+Shift+D in the viewer's window goes on to the next. On a locked screen show the password page and say `Media::Page(true)`. Nothing here unlocks a screen.
- `Input` goes to the desktop. `PageInput` goes to the password page and nowhere else; it comes in view only as well. Send `Media::Page(false)` before the desktop is in the picture again.
- `Offer` asks for a new connection in place of the old one. `ReleaseAll` lets go of every key and button.
- `Record` is for the history the person can read. It says whether the person or the countdown allowed it.
- Quality, key frames and the viewer's feedback belong to the media side and do not pass through here.

## trust

```rust
let store = Store::find()?;
for found in offers(kind, services.inspection.as_deref()).into_iter().flatten() {
    let authority = found?;
    store.install(&authority, &mut administrator, |a| still_offered(a))?;
}
```

`offers` gives `None` while it is unknown what a workspace offers: then install nothing and remove nothing. An `Authority` exists only for a certificate that passed the checks. `Administrator::approves` shows its site, subject, SHA-256 fingerprint and dates with `Question::meaning` and `Question::limits`, has "No" as the default and lets polkit confirm an administrator, every time. `still_offered` looks at the credential again after the yes.

`installed` lists only ours, `remove` takes one out (when the workspace takes it back, or at sign-out, if no other site still offers it) and `remove_all` is for the package's removal. A file of ours that someone changed is reported and left alone.

Report with `Account::call_console` with `PATH` and `body(...)`, or with `ask_console`, when `Reporter::is_due`, and call `sent` when the console took it.

`Managed::read` reads `/etc/unifi-remote-linux/managed.toml`:

```toml
OrgDomain = "acme"
ConnectVpnOnStartup = true
RefuseUnansweredScreenSharing = true
enforce = ["OrgDomain", "RefuseUnansweredScreenSharing"]
```

The other keys are `CheckUpdate`, `LaunchAtStartup`, `ConnectWiFiOnStartup` and `AutoReconnectWiFi`; the last one cannot be enforced. The file and its folder must belong to root and be writable by nobody else. On an error show it and sign nobody in: the file may say who must not be. `flag` gives a setting's value and whether to lock it in the window; ask `allows` when a link is opened, after the lookup, before a sign-in is kept and at every start.

## Testing

`mock-console` has the token routes and a broker: `mock.viewer(peer, request)` plays a viewer, `mock.broker()` cuts, silences and refuses. `crates/trust/tests/families.sh` installs into a distribution's real store and runs only in a throwaway container.
