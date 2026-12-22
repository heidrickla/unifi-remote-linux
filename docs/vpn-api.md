# How the service uses the VPN library

`crates/vpn` connects the machine to one VPN of a workspace: kernel WireGuard, routes, DNS, sessions with MFA, and coming back after an outage. It follows the specification and takes everything it needs from the [account library](account-api.md). It has to run as root, or with `CAP_NET_ADMIN`.

## One VPN, one thread

```rust
let linux = Arc::new(Linux::new());
let accounts = Accounts::new(folder, linux.clone());   // instead of `Machine`
let vpn = Vpn::new(linux)?;                            // removes what a crash left behind
let changes = Changes::new()?;
loop {
    vpn.run_due();
    for event in vpn.take_events() { act(event); }
    let left = vpn.next_due().unwrap_or(LONG);
    if changes.wait(left) { vpn.network_changed(); }
}
```

Give the same `Linux` to the account library: while the tunnel is down and holds traffic back, the hub is asked past it. Without that a changed server address never arrives.

`run_due` blocks for as long as servers take, up to some 30 s; other calls work meanwhile. Run the account's `run_due` on another thread, as its document says. `Changes` is a file descriptor (`AsFd`), so it can also go into the service's own poll. After `connect`, `answer`, `renew` and `disconnect` run `run_due` at once instead of waiting out `next_due`.

| Call | |
|---|---|
| `connect(&account, owner, request)` | Checks what can be checked at once and starts. The same owner replaces their VPN; another gets `InUse`. |
| `disconnect(caller)` | For the owner and administrators. Everything of ours is gone when it returns. |
| `answer(caller, link)` | The link a browser came back with (`Link::VpnSession`). After an error the sign-in still waits. |
| `renew(caller)` | Asks for another sign-in before a session ends. The tunnel stays up. |
| `status()` | Serializes to JSON, without secrets. |
| `clean_up()` | Removes whatever is left, without a `Vpn`. |

`Request` serializes, so the service can keep it to connect again at the next start. `traffic` is `None` for what the administrator set, `Site` for the site only (single consoles; an organization decides itself), or `Only(networks)`. Replacing a VPN disconnects the old one first, so for a moment traffic goes the usual way.

## Events and phases

| Event | Do |
|---|---|
| `Changed { status }` | show it |
| `SignIn { owner, url }` | open the address as the owner, or print it; give the link to `answer` within 15 minutes |
| `SessionEndsSoon { owner, ends_at }` | notify, and offer `renew` |

`status.phase` is `off`, `sign_in`, `connecting`, `connected` or `reconnecting`; `status.reason` is a fixed name and `status.message` says the same in sentences, along with anything else a person should know (IPv6 held back, names looked up as before, split VPN not used).

- A person's first try ends with `no_answer` when no address of the server answers. Until the first answer no traffic is diverted, so a VPN that does not work cuts nobody off.
- Once connected, traffic is held: during an outage nothing goes around the tunnel until it is back or somebody disconnects. Tries come after 5 s, doubling to 5 minutes, and at once on another network or after sleep.
- It ends by itself, and is not tried again, when the sign-in or session ends, another person signs in, or the administrator pauses, removes or withdraws the VPN. Do not call `connect` in a loop on `off`: call it again when the account's `Changed` event names the VPN, or when the person asks.

## Unattended

`unattended: true` is for a start without a person: it waits for the network, keeps trying from the first moment, and never asks for a sign-in. A VPN with MFA cannot run that way: `connect` refuses, or it ends, with `mfa_unattended` for the machine's account and `sign_in_to_connect` for a person's. Show that and stop. A session that is still good is used.

The unit needs one line, since a killed process cannot clean up:

```ini
[Service]
ExecStopPost=/usr/lib/unifi-remote-linux/service clean-up
```

where `clean-up` calls `vpn::clean_up()`. Nothing is written to disk, so a restart of the machine leaves nothing either.

## What it adds to the machine

| | Ours, and how it is marked |
|---|---|
| Interface | `uur-vpn`, group 0x75750075. One with that name and another group is never touched (`name_taken`). |
| Routes | tables 75750 (the site) and 75751 (everything else), protocol 117 |
| Rules | priorities 20100 to 20110, protocol 117 |
| DNS | servers and domains for our interface in systemd-resolved, which forgets them with it |
| Marks | 0x75750075 on WireGuard's packets and on our own connections that go past the tunnel |

Whatever somebody else deletes of it comes back at the next notice from the kernel. Each route into the tunnel has another behind it that leads nowhere, so nothing goes out in the clear when the interface disappears.

What does not go through the tunnel on purpose:

- networks the machine is directly part of, except DNS;
- replies of TCP servers on this machine, on every port something listens on, so that SSH connections survive, old and new. Published ports of containers, UDP servers and ping from outside are not covered;
- while the tunnel is down: the hub, and lookups of the hub's and the VPN server's names, from ports 20100 to 20163;
- narrower routes somebody set on the machine, longer than /7: they win, as with other VPN programs, also when the local network's DHCP handed them out;
- names under a domain that another interface has for itself in systemd-resolved, such as a home network's search domain;
- programs that bind to another interface themselves. systemd-resolved does so when our interface is gone, so names can get out if somebody deletes the interface while the service hangs.

Without systemd-resolved the tunnel works, names are looked up as before, and `status.dns` and the message say so.

## Split VPN

[The split VPN library](split-api.md) sends only what the administrator names through the VPN, to several sites. This one takes all traffic, or only the networks in `Traffic::Only(networks)`; `status.message` says so when the organization has split VPN set up.

## Trying it

`cargo run --example vpn` is a small program on top of it. `crates/vpn/vm/run.sh` boots a virtual machine that tests it against a real WireGuard server, with every network inside that machine.
