# How the service uses the split VPN library

`crates/split` sends only what the administrator names through the VPN, by address and by domain, to several sites at once, and holds the list of private resources. It follows the specification and uses one `Vpn` of [the VPN library](vpn-api.md) for each site, so sessions, reconnection and unattended starts work as described there. It has to run as root, and needs the program `nft` (package nftables) and, for rules by domain, systemd-resolved.

## One object

```rust
impl Platform for Service { fn connect(..) { split::connect(..) } }   // for the account library
let split = Split::new()?;                       // removes what a crash left behind
split.connect(&account, owner, Request { site, mtu: None, unattended: false })?;
loop {
    for event in split.events(LONG) { act(event); }
}
```

It has its own threads; there is nothing to run. End a full tunnel (`Vpn::disconnect`) before `connect`, and this one before a full tunnel starts: the library does not check it.

| Call | |
|---|---|
| `connect(&account, owner, request)` | Checks what can be checked at once and starts. The same owner replaces theirs; another gets `InUse`. `NoSplit`: there is none for this person. |
| `disconnect(caller)` | For the owner and administrators. Everything of ours is gone when it returns. |
| `answer(caller, link)`, `renew(caller)` | As with `Vpn`. One sign-in is enough for all sites. |
| `status()` | Serializes to JSON, without secrets. |
| `events(limit)` | `changed`, `sign_in` and `session_ends_soon`, as with `Vpn`. Waits this long when there is none. |
| `clean_up()` | Removes whatever is left. Call it from the unit's `ExecStopPost`, next to `vpn::clean_up()`. |

`status.phase` is that of the whole: `connected` as soon as one site is. `status.sites` has each one's. `status.refused` lists the rules that are not followed and why; show them. The administrator's changes apply when the account library has a new credential, within seconds and without new tunnels.

Until the first site answers nothing changes on the machine. From then on every rule holds until somebody disconnects: what belongs to a site that is away waits, and does not go around it.

## Rules

- The most exact rule wins: the longer prefix, the whole name before an ending, the longer ending. Between equals: private resources, tunnel rules, bypass rules, networks of the sites.
- A rule with several sites goes to the fastest that is up, measured every three minutes by a connection to the host of `test_url`, or else by the site's DNS server. Connections that are open stay at the site where they began, also when a rule is taken back.
- With the type `tunnel` only the rules' traffic goes through. With any other type everything does, except for bypass rules and networks the machine is directly part of.
- A rule for a VPN that this person does not have is refused, and its traffic goes the usual way.

Names of tunnel rules and private resources are asked at our own small DNS server, which asks the site's servers through the tunnel. systemd-resolved sends it only those domains and goes on answering everything else. It takes at most 256 domains; when there are more, wider ones stand for them, and the other names in those are asked at the machine's usual DNS servers by ours. The addresses in its answers get a route into the site's tunnel before the program sees them, and keep it for five minutes longer than the record lasts.

## Private resources

`status.resources`, or `split::resources(&credential.services())` without a VPN. Show `name`, the real host name, under `title`. On a click ask `resource.click(&way)` what to do: nothing while the VPN connects, open the address, or ask first whether to connect or to switch. A resource that the administrator takes back disappears with the next credential: its name is not found any more and new connections have no way.

## What cannot be done

- Rules by program. No list of the console has any, and a rule of any kind other than address and domain is refused and shown. Linux could do it for programs started in a control group of their own, not reliably for those already running.
- Rules by domain see names, not connections. A program with its own encrypted DNS (DNS over HTTPS in a browser) goes around them. When two names share an address, as behind a CDN, both go where the last one asked for goes.
- A private resource or a whole name without a dot, such as `nas`: systemd-resolved never asks a DNS server for it. It is refused and shown.
- Names lead to IPv4 only, since the console's tunnels have no IPv6: names of tunnel rules answer that they have none. Networks with IPv6 in a rule are held back.
- A program that binds to an interface or to an IPv4 address of the machine itself is not diverted. That is also what keeps connections alive that began before a rule, SSH before all. With IPv6 only connections to servers on this machine are kept.
- A name under a tunnel rule that has a bypass rule, and the VPN servers' own names, are asked at the machine's usual DNS servers without encryption, also when systemd-resolved is set to encrypt.

## What it adds to the machine

| | Ours, and how it is marked |
|---|---|
| Interfaces | `uur-site1` to `uur-site16`, and `uur-split`, which holds 169.254.75.53 and the settings in systemd-resolved; group 0x75750075 |
| Routes | tables 75760 (the rules) and 75761 to 75776 (each site), protocol 117 |
| Rules | priorities 20120 to 20130, protocol 117 |
| nftables | the table `inet uur_split`, which remembers the site of each connection |
| Marks | 0x75750086 to 0x75750095, one for each site |

Whatever somebody deletes of it comes back within five seconds. Nothing is on disk, so a restart leaves nothing.

## Trying it

`cargo run --example split` is a small program on top of it. `crates/vpn/vm/run.sh <binaries> <work folder> split-vm` boots a virtual machine that tests it with two sites, every network inside that machine. `cargo fuzz run dns` in `crates/split` fuzzes the DNS parser and forwarder.
