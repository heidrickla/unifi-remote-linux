//! WireGuard, routes and rules in the kernel, over netlink.
//!
//! What is ours: the interface with our name and our group number, and routes and rules with our
//! protocol number in our tables and priorities. Nothing else is ever changed or removed.

use crate::{
    plan::{Act, Device, Net, OUTSIDE, Route, Rule, SPACE, Space, TCP, Tunnel, Way, is_unicast},
    reason::Reason,
};
use netlink_packet_core::{
    NLM_F_ACK, NLM_F_CREATE, NLM_F_DUMP, NLM_F_EXCL, NLM_F_REPLACE, NLM_F_REQUEST,
    NetlinkDeserializable, NetlinkHeader, NetlinkMessage, NetlinkPayload, NetlinkSerializable,
};
use netlink_packet_generic::{
    GenlFamily, GenlMessage,
    ctrl::{GenlCtrl, GenlCtrlCmd, nlas::GenlCtrlAttrs},
};
use netlink_packet_route::{
    AddressFamily, IpProtocol, RouteNetlinkMessage,
    address::{AddressAttribute, AddressMessage},
    link::{InfoKind, LinkAttribute, LinkFlags, LinkInfo, LinkMessage},
    route::{RouteAddress, RouteAttribute, RouteMessage, RouteProtocol, RouteScope, RouteType},
    rule::{RuleAction, RuleAttribute, RuleMessage, RulePortRange},
};
use netlink_packet_wireguard::{
    WireguardAddressFamily, WireguardAllowedIp, WireguardAllowedIpAttr, WireguardAttribute,
    WireguardCmd, WireguardDeviceFlags, WireguardMessage, WireguardPeer, WireguardPeerAttribute,
};
use netlink_sys::{Socket, SocketAddr as Port, protocols};
use nix::{
    errno::Errno,
    libc::{
        RTNLGRP_IPV4_IFADDR, RTNLGRP_IPV4_ROUTE, RTNLGRP_IPV4_RULE, RTNLGRP_IPV6_IFADDR,
        RTNLGRP_IPV6_ROUTE, RTNLGRP_IPV6_RULE, RTNLGRP_LINK,
    },
    poll::{PollFd, PollFlags, PollTimeout, poll},
    sys::socket::{
        AddressFamily as Family, SockFlag, SockType, SockaddrStorage, bind, setsockopt, socket,
        sockopt,
    },
};
use std::{
    collections::BTreeSet,
    fs,
    hash::{BuildHasher, Hasher, RandomState},
    io::{self, BufRead, BufReader},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
    path::Path,
    time::Duration,
};

/// On the packets of WireGuard and on our own connections that must not go through the tunnel.
/// The bits other well-known programs look at (0x4000, 0x8000, 0x0f00, 0xff0000) do not match.
pub const MARK: u32 = 0x7575_0075;
/// The number `ip route` and `ip rule` show behind `proto`.
const PROTOCOL: RouteProtocol = RouteProtocol::Other(117);
const GROUP: u32 = MARK;
const MAIN: u32 = 254;

type Rtnl = RouteNetlinkMessage;

fn errno(error: &io::Error) -> Option<Errno> {
    error.raw_os_error().map(Errno::from_raw)
}

fn refused(what: &'static str) -> impl Fn(io::Error) -> Reason {
    move |error| match errno(&error) {
        Some(Errno::EPERM) => Reason::NotRoot,
        _ => Reason::Kernel(what, error.to_string()),
    }
}

/// Sends one request and gives everything the kernel answers.
fn ask<T>(protocol: isize, message: T, flags: u16) -> io::Result<Vec<T>>
where
    T: NetlinkSerializable + NetlinkDeserializable + std::fmt::Debug,
{
    let mut socket = Socket::new(protocol)?;
    socket.bind_auto()?;
    socket.connect(&Port::new(0, 0))?;
    if flags & NLM_F_DUMP == NLM_F_DUMP && protocol == protocols::NETLINK_ROUTE {
        // Lets the kernel pick out one table instead of sending all of them.
        let _ = socket.set_netlink_get_strict_chk(true);
    }
    let mut header = NetlinkHeader::default();
    header.flags = NLM_F_REQUEST | NLM_F_ACK | flags;
    let mut message = NetlinkMessage::new(header, NetlinkPayload::InnerMessage(message));
    message.finalize();
    let mut bytes = vec![0; message.buffer_len()];
    message.serialize(&mut bytes);
    socket.send(&bytes, 0)?;
    let mut found = Vec::new();
    loop {
        let (data, _) = socket.recv_from_full()?;
        let mut rest = data.as_slice();
        while let Some(length) = rest.first_chunk().map(|bytes| u32::from_ne_bytes(*bytes)) {
            let length = usize::try_from(length).unwrap_or(usize::MAX);
            let one = rest.get(..length).filter(|one| one.len() >= 16);
            let one = one.ok_or(io::ErrorKind::InvalidData)?;
            rest = rest.get(length.next_multiple_of(4)..).unwrap_or_default();
            match NetlinkMessage::<T>::deserialize(one).map(|reply| reply.payload) {
                Ok(NetlinkPayload::Done(_)) => return Ok(found),
                Ok(NetlinkPayload::Error(error)) if error.code.is_none() => return Ok(found),
                Ok(NetlinkPayload::Error(error)) => return Err(error.to_io()),
                Ok(NetlinkPayload::InnerMessage(reply)) => found.push(reply),
                Ok(_) => {}
                // Something newer than this program, and so not something it made.
                Err(error) => log::debug!("a netlink answer was not understood: {error}"),
            }
        }
    }
}

/// Notices of the kernel about interfaces, addresses, routes and rules, ours and others'. With them
/// the VPN reacts at once instead of within a few seconds.
pub struct Changes(Socket);

impl Changes {
    pub fn new() -> io::Result<Self> {
        let mut socket = Socket::new(protocols::NETLINK_ROUTE)?;
        socket.bind_auto()?;
        for group in [
            RTNLGRP_LINK,
            RTNLGRP_IPV4_IFADDR,
            RTNLGRP_IPV4_ROUTE,
            RTNLGRP_IPV4_RULE,
            RTNLGRP_IPV6_IFADDR,
            RTNLGRP_IPV6_ROUTE,
            RTNLGRP_IPV6_RULE,
        ] {
            socket.add_membership(group)?;
        }
        socket.set_non_blocking(true)?;
        Ok(Self(socket))
    }

    /// Whether something changed within this time. What came at once counts as one change.
    pub fn wait(&self, limit: Duration) -> bool {
        let time = PollTimeout::try_from(limit).unwrap_or(PollTimeout::MAX);
        let ready = poll(&mut [PollFd::new(self.as_fd(), PollFlags::POLLIN)], time);
        if !ready.is_ok_and(|ready| ready > 0) {
            return false;
        }
        // An error other than "nothing left" means that notices were lost, which is a change too.
        while self.0.recv_from_full().is_ok() {}
        true
    }
}

impl AsFd for Changes {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

fn route(message: Rtnl, flags: u16) -> io::Result<Vec<Rtnl>> {
    ask(protocols::NETLINK_ROUTE, message, flags)
}

const NEW: u16 = NLM_F_CREATE | NLM_F_EXCL;

/// Success when it was there already.
fn there(result: io::Result<Vec<Rtnl>>) -> io::Result<()> {
    match result {
        Err(error) if errno(&error) != Some(Errno::EEXIST) => Err(error),
        _ => Ok(()),
    }
}

/// Success when it was gone already.
fn gone(result: io::Result<Vec<Rtnl>>) -> io::Result<()> {
    match result {
        Err(error)
            if !matches!(
                errno(&error),
                Some(Errno::ENOENT | Errno::ESRCH | Errno::ENODEV | Errno::EADDRNOTAVAIL)
            ) =>
        {
            Err(error)
        }
        _ => Ok(()),
    }
}

fn family(v6: bool) -> AddressFamily {
    if v6 {
        AddressFamily::Inet6
    } else {
        AddressFamily::Inet
    }
}

/// A kernel without IPv6 has nothing to leak there, and refuses rules for it.
fn has_ipv6() -> bool {
    Path::new("/proc/net/if_inet6").exists()
}

// ---- The interface ----

/// The index of this interface of ours, `None` when there is none.
pub fn interface(device: Device) -> Result<Option<u32>, Reason> {
    let mut message = LinkMessage::default();
    message.attributes = vec![LinkAttribute::IfName(device.name())];
    let found = match route(Rtnl::GetLink(message), 0) {
        Err(error) if errno(&error) == Some(Errno::ENODEV) => return Ok(None),
        found => found.map_err(refused("a look at its interfaces"))?,
    };
    let Some(Rtnl::NewLink(link)) = found.into_iter().next() else {
        return Ok(None);
    };
    if link.attributes.contains(&LinkAttribute::Group(GROUP)) {
        Ok(Some(link.header.index))
    } else {
        Err(Reason::NameTaken)
    }
}

/// All interfaces of ours with their indexes.
pub fn interfaces() -> Result<Vec<(u32, Device)>, Reason> {
    let all = route(Rtnl::GetLink(LinkMessage::default()), NLM_F_DUMP)
        .map_err(refused("a look at its interfaces"))?;
    let ours = |answer| {
        let Rtnl::NewLink(link) = answer else {
            return None;
        };
        let device = link
            .attributes
            .iter()
            .find_map(|attribute| match attribute {
                LinkAttribute::IfName(name) => Device::of(name),
                _ => None,
            })?;
        let ours = link.attributes.contains(&LinkAttribute::Group(GROUP));
        ours.then_some((link.header.index, device))
    };
    Ok(all.into_iter().filter_map(ours).collect())
}

/// Makes the interface or takes the one there is.
fn make(device: Device, kind: InfoKind) -> Result<u32, Reason> {
    if let Some(index) = interface(device)? {
        return Ok(index);
    }
    let mut message = LinkMessage::default();
    message.attributes = vec![
        LinkAttribute::IfName(device.name()),
        // Set in the same step, so that there is never an interface of ours without it.
        LinkAttribute::Group(GROUP),
        LinkAttribute::LinkInfo(vec![LinkInfo::Kind(kind)]),
    ];
    route(Rtnl::NewLink(message), NEW).map_err(|error| match errno(&error) {
        Some(Errno::EOPNOTSUPP) => Reason::NoWireguard,
        _ => refused("a network interface")(error),
    })?;
    interface(device)?.ok_or(Reason::NameTaken)
}

fn start(index: u32, mtu: Option<u32>) -> Result<(), Reason> {
    let mut message = LinkMessage::default();
    message.header.index = index;
    message.header.flags = LinkFlags::Up;
    message.header.change_mask = LinkFlags::Up;
    message.attributes = mtu.map(LinkAttribute::Mtu).into_iter().collect();
    route(Rtnl::SetLink(message), 0).map_err(refused("starting the interface"))?;
    Ok(())
}

/// An interface that leads nowhere and has this address, and its index.
pub fn plain(device: Device, address: IpAddr) -> Result<u32, Reason> {
    let index = make(device, InfoKind::Dummy)?;
    addresses(index, &[address]).map_err(refused("an address of its own"))?;
    start(index, None)?;
    Ok(index)
}

/// Makes the interface or takes the one there is, and points it at the server. The peer starts
/// afresh, so that any handshake it shows from now on is a new one.
pub fn configure(device: Device, tunnel: &Tunnel, server: SocketAddr) -> Result<(), Reason> {
    let index = make(device, InfoKind::Wireguard)?;
    let mut peer = vec![
        WireguardPeerAttribute::PublicKey(tunnel.server_key.bytes()),
        WireguardPeerAttribute::Endpoint(server),
        WireguardPeerAttribute::PersistentKeepalive(25),
        WireguardPeerAttribute::AllowedIps(tunnel.allowed().iter().map(allowed).collect()),
    ];
    if let Some(key) = &tunnel.preshared {
        peer.push(WireguardPeerAttribute::PresharedKey(key.bytes()));
    }
    wireguard(
        WireguardCmd::SetDevice,
        vec![
            WireguardAttribute::IfIndex(index),
            WireguardAttribute::PrivateKey(tunnel.key.bytes()),
            WireguardAttribute::Fwmark(MARK),
            WireguardAttribute::Flags(WireguardDeviceFlags::ReplacePeers),
            WireguardAttribute::Peers(vec![WireguardPeer(peer)]),
        ],
    )
    .map_err(refused("the WireGuard settings"))?;
    addresses(index, &tunnel.addresses).map_err(refused("the VPN's address"))?;
    start(index, Some(tunnel.mtu))
}

fn allowed(net: &Net) -> WireguardAllowedIp {
    let family = if net.is_v6() {
        WireguardAddressFamily::Ipv6
    } else {
        WireguardAddressFamily::Ipv4
    };
    WireguardAllowedIp(vec![
        WireguardAllowedIpAttr::Family(family),
        WireguardAllowedIpAttr::IpAddr(net.address()),
        WireguardAllowedIpAttr::Cidr(net.length()),
    ])
}

/// Gives the interface these addresses and no others. New ones come first: with its last address an
/// interface loses its routes.
fn addresses(index: u32, wanted: &[IpAddr]) -> io::Result<()> {
    let message = |address: IpAddr| {
        let mut message = AddressMessage::default();
        message.header.family = family(address.is_ipv6());
        message.header.prefix_len = Net::host(address).length();
        message.header.index = index;
        message.attributes = vec![
            AddressAttribute::Local(address),
            AddressAttribute::Address(address),
        ];
        message
    };
    for address in wanted {
        let added = there(route(Rtnl::NewAddress(message(*address)), NEW));
        match added {
            // IPv6 is switched off here. The routes see to it that nothing goes around the VPN.
            Err(error) if address.is_ipv6() => log::debug!("no IPv6 address: {error}"),
            other => other?,
        }
    }
    let mut all = AddressMessage::default();
    all.header.index = index;
    for answer in route(Rtnl::GetAddress(all), NLM_F_DUMP)? {
        let Rtnl::NewAddress(known) = answer else {
            continue;
        };
        let address = known.attributes.iter().find_map(|a| match a {
            AddressAttribute::Address(address) => Some(*address),
            _ => None,
        });
        if let Some(address) =
            address.filter(|a| known.header.index == index && !wanted.contains(a))
        {
            gone(route(Rtnl::DelAddress(message(address)), 0))?;
        }
    }
    Ok(())
}

fn wireguard(
    cmd: WireguardCmd,
    attributes: Vec<WireguardAttribute>,
) -> io::Result<Vec<WireguardMessage>> {
    let dump = match cmd {
        WireguardCmd::GetDevice => NLM_F_DUMP,
        _ => 0,
    };
    let lookup = GenlMessage::from_payload(GenlCtrl {
        cmd: GenlCtrlCmd::GetFamily,
        nlas: vec![GenlCtrlAttrs::FamilyName(
            WireguardMessage::family_name().into(),
        )],
    });
    let id = ask(protocols::NETLINK_GENERIC, lookup, 0)?
        .into_iter()
        .flat_map(|answer| answer.into_parts().1.nlas)
        .find_map(|attribute| match attribute {
            GenlCtrlAttrs::FamilyId(id) => Some(id),
            _ => None,
        })
        .ok_or(io::ErrorKind::NotFound)?;
    let mut message = GenlMessage::from_payload(WireguardMessage { cmd, attributes });
    message.set_resolved_family_id(id);
    let answers = ask(protocols::NETLINK_GENERIC, message, dump)?;
    Ok(answers.into_iter().map(|a| a.into_parts().1).collect())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Peer {
    /// When the last handshake was, as the kernel writes it. Only good for comparing.
    pub handshake: Option<(i64, i64)>,
    pub received: u64,
    pub sent: u64,
    /// The port our side sends from.
    pub port: u16,
}

/// How the server is doing, `None` when our interface is gone.
pub fn peer(device: Device) -> Result<Option<Peer>, Reason> {
    let Some(index) = interface(device)? else {
        return Ok(None);
    };
    let answers = wireguard(
        WireguardCmd::GetDevice,
        vec![WireguardAttribute::IfIndex(index)],
    )
    .map_err(refused("a look at the tunnel"))?;
    let mut found = Peer::default();
    for attribute in answers.into_iter().flat_map(|answer| answer.attributes) {
        match attribute {
            WireguardAttribute::ListenPort(port) => found.port = port,
            WireguardAttribute::Peers(peers) => {
                for attribute in peers.iter().flat_map(|peer| peer.0.iter()) {
                    match attribute {
                        WireguardPeerAttribute::LastHandshake(at) if at.seconds > 0 => {
                            found.handshake = Some((at.seconds, at.nano_seconds));
                        }
                        WireguardPeerAttribute::RxBytes(bytes) => found.received = *bytes,
                        WireguardPeerAttribute::TxBytes(bytes) => found.sent = *bytes,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    Ok(Some(found))
}

// ---- Routes ----

fn route_attributes(message: &RouteMessage) -> (u32, Option<Net>, Option<u32>, u32, bool) {
    let mut table = u32::from(message.header.table);
    let v6 = message.header.address_family == AddressFamily::Inet6;
    let mut address = if v6 { Net::ALL_V6 } else { Net::ALL_V4 }.address();
    let (mut out, mut metric, mut direct) = (None, 0, true);
    for attribute in &message.attributes {
        match attribute {
            RouteAttribute::Table(number) => table = *number,
            RouteAttribute::Destination(RouteAddress::Inet(v4)) => address = (*v4).into(),
            RouteAttribute::Destination(RouteAddress::Inet6(v6)) => address = (*v6).into(),
            RouteAttribute::Oif(index) => out = Some(*index),
            RouteAttribute::Priority(number) => metric = *number,
            RouteAttribute::Gateway(_) | RouteAttribute::Via(_) | RouteAttribute::MultiPath(_) => {
                direct = false;
            }
            _ => {}
        }
    }
    let net = Net::new(address, message.header.destination_prefix_length);
    (table, net, out, metric, direct)
}

fn table(number: u32) -> io::Result<Vec<RouteMessage>> {
    let mut found = Vec::new();
    for v6 in [false, true] {
        if v6 && !has_ipv6() {
            continue;
        }
        let mut message = RouteMessage::default();
        message.header.address_family = family(v6);
        message.attributes = vec![RouteAttribute::Table(number)];
        match route(Rtnl::GetRoute(message), NLM_F_DUMP) {
            // The table does not exist yet.
            Err(error) if errno(&error) == Some(Errno::ENOENT) => {}
            answers => found.extend(answers?.into_iter().filter_map(|answer| match answer {
                Rtnl::NewRoute(route) if route_attributes(&route).0 == number => Some(route),
                _ => None,
            })),
        }
    }
    Ok(found)
}

fn route_message(entry: &Route, ours: &[(u32, Device)]) -> RouteMessage {
    let mut message = RouteMessage::default();
    message.header.address_family = family(entry.net.is_v6());
    message.header.destination_prefix_length = entry.net.length();
    message.header.protocol = PROTOCOL;
    message.header.kind = match entry.way {
        Way::Tunnel(_) => RouteType::Unicast,
        Way::Local => RouteType::Throw,
        Way::Nowhere => RouteType::Unreachable,
    };
    message.attributes = vec![
        RouteAttribute::Table(entry.table),
        RouteAttribute::Priority(entry.metric),
    ];
    if entry.net.length() > 0 {
        let to = RouteAddress::from(entry.net.address());
        message.attributes.push(RouteAttribute::Destination(to));
    }
    if let Way::Tunnel(device) = entry.way {
        message.header.scope = RouteScope::Link;
        let index = ours.iter().find(|(_, known)| *known == device);
        message
            .attributes
            .extend(index.map(|(index, _)| RouteAttribute::Oif(*index)));
    }
    message
}

/// Our routes in these tables become these.
pub fn set_routes(space: &Space, wanted: &[Route]) -> Result<(), Reason> {
    let failed = refused("the VPN's routes");
    let ours = interfaces()?;
    let mut known = BTreeSet::new();
    for number in space.tables.0..=space.tables.1 {
        for message in table(number).map_err(&failed)? {
            let (table, Some(net), out, metric, _) = route_attributes(&message) else {
                continue;
            };
            let device = ours.iter().find(|(index, _)| Some(*index) == out);
            let way = match (message.header.kind, device) {
                (RouteType::Unicast, Some((_, device))) => Way::Tunnel(*device),
                (RouteType::Throw, _) => Way::Local,
                (RouteType::Unreachable, _) => Way::Nowhere,
                _ => continue,
            };
            if message.header.protocol == PROTOCOL {
                known.insert(Route {
                    table,
                    net,
                    way,
                    metric,
                });
            }
        }
    }
    let place = |entry: &Route| (entry.table, entry.net, entry.metric);
    let held: BTreeSet<_> = known.iter().map(place).collect();
    let mut trouble = Ok(());
    // Those that lead nowhere first: until the others are there, nothing slips past.
    let wanted: BTreeSet<_> = wanted.iter().copied().collect();
    let mut missing: Vec<_> = wanted.difference(&known).collect();
    missing.sort_by_key(|entry| entry.way != Way::Nowhere);
    for entry in missing {
        if entry.net.is_v6() && !has_ipv6() {
            continue;
        }
        // One of ours that led elsewhere is replaced in one step.
        let how = match held.contains(&place(entry)) {
            true => NLM_F_CREATE | NLM_F_REPLACE,
            false => NEW,
        };
        let added = route(Rtnl::NewRoute(route_message(entry, &ours)), how);
        match there(added) {
            // IPv6 is switched off on the interface; its twin leads nowhere, as it should.
            Err(error) if entry.net.is_v6() && matches!(entry.way, Way::Tunnel(_)) => {
                log::debug!("no IPv6 route: {error}");
            }
            Err(error) => trouble = Err(failed(error)),
            Ok(()) => {}
        }
    }
    let taken: BTreeSet<_> = wanted.iter().map(place).collect();
    for entry in known.difference(&wanted) {
        if taken.contains(&place(entry)) {
            continue;
        }
        let message = route_message(entry, &ours);
        if let Err(error) = gone(route(Rtnl::DelRoute(message), 0)) {
            trouble = Err(failed(error));
        }
    }
    trouble
}

/// The addresses of this machine that are not from a VPN of ours.
pub fn addresses_outside() -> Result<Vec<IpAddr>, Reason> {
    let ours = interfaces()?;
    let all = route(Rtnl::GetAddress(AddressMessage::default()), NLM_F_DUMP)
        .map_err(refused("a look at its addresses"))?;
    let mut found: Vec<_> = all
        .iter()
        .filter_map(|answer| match answer {
            Rtnl::NewAddress(known) => Some(known),
            _ => None,
        })
        .filter(|known| !ours.iter().any(|(index, _)| *index == known.header.index))
        .filter_map(own_address)
        .filter(|address| is_unicast(*address))
        .collect();
    found.sort();
    found.dedup();
    Ok(found)
}

/// With a peer at the other end `Address` is the peer's, and `Local` this machine's.
fn own_address(message: &AddressMessage) -> Option<IpAddr> {
    let find = |wanted: fn(&AddressAttribute) -> Option<IpAddr>| {
        message.attributes.iter().find_map(wanted)
    };
    find(|a| match a {
        AddressAttribute::Local(address) => Some(*address),
        _ => None,
    })
    .or_else(|| {
        find(|a| match a {
            AddressAttribute::Address(address) => Some(*address),
            _ => None,
        })
    })
}

/// The networks this machine is itself part of.
pub fn direct() -> Result<Vec<Net>, Reason> {
    let ours = interfaces()?;
    let mut found = Vec::new();
    for message in table(MAIN).map_err(refused("a look at its routes"))? {
        let (_, Some(net), out, _, direct) = route_attributes(&message) else {
            continue;
        };
        let by_address = matches!(
            message.header.protocol,
            RouteProtocol::Kernel | RouteProtocol::Ra
        );
        let real = message.header.kind == RouteType::Unicast && direct && by_address;
        let link_local = match net.address() {
            IpAddr::V4(v4) => v4.is_link_local(),
            IpAddr::V6(v6) => v6.is_unicast_link_local() || v6.is_multicast(),
        };
        let foreign = !ours.iter().any(|(index, _)| Some(*index) == out);
        if real && net.length() > 0 && !link_local && foreign {
            found.push(net);
        }
    }
    found.sort();
    found.dedup();
    Ok(found)
}

/// The machine's ways out, to notice another network. Empty means that there is none.
pub fn network() -> Vec<String> {
    let mut found: Vec<_> = table(MAIN)
        .unwrap_or_default()
        .iter()
        .filter(|message| message.header.destination_prefix_length == 0)
        .map(|message| {
            // Only what tells one network from another; IPv6 routes also count down their time.
            let telling = message.attributes.iter().filter(|a| {
                matches!(
                    a,
                    RouteAttribute::Gateway(_)
                        | RouteAttribute::Oif(_)
                        | RouteAttribute::PrefSource(_)
                        | RouteAttribute::MultiPath(_)
                )
            });
            format!("{:?}", telling.collect::<Vec<_>>())
        })
        .collect();
    if found.is_empty() {
        let direct = direct().unwrap_or_default();
        found = direct.iter().map(Net::to_string).collect();
    }
    found.sort();
    found
}

// ---- Rules ----

fn rule_message(space: &Space, rule: &Rule) -> RuleMessage {
    let mut message = RuleMessage::default();
    message.header.family = family(rule.v6);
    message.attributes = vec![
        RuleAttribute::Priority(rule.priority),
        RuleAttribute::Protocol(PROTOCOL),
    ];
    let more = &mut message.attributes;
    message.header.action = match rule.act {
        Act::Skip => {
            more.push(RuleAttribute::Goto(space.last));
            RuleAction::Goto
        }
        Act::Table(number) => {
            more.push(RuleAttribute::Table(number));
            RuleAction::ToTable
        }
        Act::MainWithoutDefault => {
            more.push(RuleAttribute::Table(MAIN));
            more.push(RuleAttribute::SuppressPrefixLen(7));
            RuleAction::ToTable
        }
        Act::Land => RuleAction::Nop,
    };
    more.extend(rule.mark.map(RuleAttribute::FwMark));
    if let Some(from) = rule.from {
        message.header.src_len = Net::host(from).length();
        more.push(RuleAttribute::Source(from));
    }
    if let Some(to) = rule.to {
        message.header.dst_len = Net::host(to).length();
        more.push(RuleAttribute::Destination(to));
    }
    if let Some(protocol) = rule.protocol {
        let protocol = if protocol == TCP {
            IpProtocol::Tcp
        } else {
            IpProtocol::Udp
        };
        more.push(RuleAttribute::IpProtocol(protocol));
    }
    let range = |(start, end)| RulePortRange { start, end };
    more.extend(
        rule.from_port
            .map(range)
            .map(RuleAttribute::SourcePortRange),
    );
    more.extend(
        rule.to_port
            .map(|port| range((port, port)))
            .map(RuleAttribute::DestinationPortRange),
    );
    message
}

/// `None` unless it is one of ours.
fn read_rule(space: &Space, message: &RuleMessage) -> Option<Rule> {
    let has = |attribute: &RuleAttribute| message.attributes.contains(attribute);
    if !has(&RuleAttribute::Protocol(PROTOCOL)) {
        return None;
    }
    let mut rule = Rule {
        v6: message.header.family == AddressFamily::Inet6,
        priority: 0,
        act: Act::Land,
        mark: None,
        from: None,
        protocol: None,
        from_port: None,
        to: None,
        to_port: None,
    };
    let mut table = u32::from(message.header.table);
    for attribute in &message.attributes {
        match attribute {
            RuleAttribute::Priority(number) => rule.priority = *number,
            RuleAttribute::Table(number) => table = *number,
            RuleAttribute::FwMark(mark) => rule.mark = Some(*mark),
            RuleAttribute::Source(from) => rule.from = Some(*from),
            RuleAttribute::Destination(to) => rule.to = Some(*to),
            RuleAttribute::IpProtocol(protocol) => {
                rule.protocol = u8::try_from(i32::from(*protocol)).ok();
            }
            RuleAttribute::SourcePortRange(range) => {
                rule.from_port = Some((range.start, range.end))
            }
            RuleAttribute::DestinationPortRange(range) => rule.to_port = Some(range.start),
            _ => {}
        }
    }
    rule.act = match message.header.action {
        RuleAction::Goto => Act::Skip,
        RuleAction::Nop => Act::Land,
        RuleAction::ToTable if table == MAIN => Act::MainWithoutDefault,
        RuleAction::ToTable => Act::Table(table),
        _ => return None,
    };
    (space.first..=space.last)
        .contains(&rule.priority)
        .then_some(rule)
}

/// A socket whose packets have this mark.
pub fn marked(to: IpAddr, kind: SockType, mark: u32) -> io::Result<OwnedFd> {
    let family = if to.is_ipv4() {
        Family::Inet
    } else {
        Family::Inet6
    };
    let made = socket(family, kind, SockFlag::SOCK_CLOEXEC, None)?;
    setsockopt(&made, sockopt::Mark, &mark)?;
    Ok(made)
}

/// A socket that the rules let past the tunnel, by its mark and its port.
pub fn outside(to: IpAddr, kind: SockType) -> io::Result<OwnedFd> {
    let any: IpAddr = if to.is_ipv4() {
        Ipv4Addr::UNSPECIFIED.into()
    } else {
        Ipv6Addr::UNSPECIFIED.into()
    };
    let made = marked(to, kind, MARK)?;
    if kind == SockType::Stream {
        // A connection that has just ended does not keep its port.
        setsockopt(&made, sockopt::ReuseAddr, &true)?;
    }
    let count = OUTSIDE.1 - OUTSIDE.0 + 1;
    let start = RandomState::new().build_hasher().finish() as u16 % count;
    for step in 0..count {
        let port = OUTSIDE.0 + (start + step) % count;
        match bind(
            made.as_raw_fd(),
            &SockaddrStorage::from(SocketAddr::new(any, port)),
        ) {
            Err(Errno::EADDRINUSE) => {}
            other => return Ok(other.map(|()| made)?),
        }
    }
    Err(io::ErrorKind::AddrInUse.into())
}

/// Our rules at these priorities become these. They are added in the order given and removed the
/// other way round.
pub fn set_rules(space: &Space, wanted: &[Rule]) -> Result<(), Reason> {
    let failed = refused("the VPN's routing rules");
    let mut known = Vec::new();
    for v6 in [false, true] {
        if v6 && !has_ipv6() {
            continue;
        }
        let mut message = RuleMessage::default();
        message.header.family = family(v6);
        let answers = route(Rtnl::GetRule(message), NLM_F_DUMP).map_err(&failed)?;
        known.extend(answers.iter().filter_map(|answer| match answer {
            Rtnl::NewRule(message) => read_rule(space, message),
            _ => None,
        }));
    }
    for rule in wanted {
        if !known.contains(rule) && (!rule.v6 || has_ipv6()) {
            there(route(Rtnl::NewRule(rule_message(space, rule)), NEW)).map_err(&failed)?;
        }
    }
    let mut trouble = Ok(());
    known.sort();
    // What leads into our tables goes first, then what leads past them, then where that lands.
    for table_rules in [true, false] {
        for rule in &known {
            let leads = !matches!(rule.act, Act::Skip | Act::Land);
            if leads == table_rules && !wanted.contains(rule) {
                let removed = gone(route(Rtnl::DelRule(rule_message(space, rule)), 0));
                trouble = trouble.and(removed.map_err(&failed));
            }
        }
    }
    trouble
}

/// Takes away all that is the full tunnel's, whoever left it.
pub fn remove() -> Result<(), Reason> {
    // Rules first: while they stand, the routes keep traffic from going out in the clear.
    let rules = set_rules(&SPACE, &[]);
    rules
        .and(remove_interface(Device::Vpn))
        .and(set_routes(&SPACE, &[]))
}

pub fn remove_interface(device: Device) -> Result<(), Reason> {
    match interface(device) {
        Ok(Some(index)) => {
            let mut message = LinkMessage::default();
            message.header.index = index;
            gone(route(Rtnl::DelLink(message), 0)).map_err(refused("removing the interface"))
        }
        // Somebody else's interface with our name stays.
        Ok(None) | Err(Reason::NameTaken) => Ok(()),
        Err(error) => Err(error),
    }
}

// ---- Who listens ----

/// The TCP ports with a server behind them that others can reach.
pub fn listening() -> BTreeSet<u16> {
    let mut found = BTreeSet::new();
    for file in ["/proc/self/net/tcp", "/proc/self/net/tcp6"] {
        let Ok(file) = fs::File::open(file) else {
            continue;
        };
        // Listening sockets come before all others, so a long list is not read to its end.
        found.extend(
            BufReader::new(file)
                .lines()
                .skip(1)
                .map_while(|line| listener(&line.ok()?))
                .flatten(),
        );
    }
    found
}

/// `None` for a socket that does not listen, `Some(None)` for one only this machine can reach.
fn listener(line: &str) -> Option<Option<u16>> {
    let mut fields = line.split_whitespace().skip(1);
    let (local, state) = (fields.next()?, fields.nth(1)?);
    if state != "0A" {
        return None;
    }
    let (address, port) = local.split_once(':')?;
    // The kernel prints addresses as numbers in this machine's byte order.
    let loopback = match address.len() {
        8 => u32::from_str_radix(address, 16)
            .is_ok_and(|bits| Ipv4Addr::from(bits.to_ne_bytes()).is_loopback()),
        _ => address == "00000000000000000000000001000000",
    };
    Some(u16::from_str_radix(port, 16).ok().filter(|_| !loopback))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::{self, Key};

    #[test]
    fn rules_survive_the_way_through_the_kernel_format() {
        let tunnel = plan::tests::tunnel(|_| {});
        let server = "198.51.100.5:51820".parse().unwrap();
        for rule in plan::rules(&tunnel, server, 40000, &[22, 443].into(), true) {
            assert_eq!(read_rule(&SPACE, &rule_message(&SPACE, &rule)), Some(rule));
        }
        let mut other = rule_message(
            &SPACE,
            &plan::rules(&tunnel, server, 1, &BTreeSet::new(), true)[0],
        );
        other.attributes[1] = RuleAttribute::Protocol(RouteProtocol::Static);
        assert_eq!(read_rule(&SPACE, &other), None, "somebody else's rule");
    }

    #[test]
    fn listeners_are_read_until_the_first_other_socket() {
        let line = |local: &str, state: &str| {
            format!("  0: {local} 00000000:0000 {state} 00000000:00000000 00:00000000 0 0 0 1")
        };
        assert_eq!(listener(&line("00000000:0016", "0A")), Some(Some(22)));
        assert_eq!(listener(&line("0100007F:0277", "0A")), Some(None));
        let v6 = "00000000000000000000000000000000:01BB";
        assert_eq!(listener(&line(v6, "0A")), Some(Some(443)));
        let own = "00000000000000000000000001000000:01BB";
        assert_eq!(listener(&line(own, "0A")), Some(None));
        assert_eq!(listener(&line("0A02000A:0016", "01")), None);
        assert_eq!(listener(""), None);
    }

    #[test]
    fn a_key_is_not_printed() {
        let key = Key::parse("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=").unwrap();
        assert_eq!(format!("{key:?}"), "<key>");
    }
}
