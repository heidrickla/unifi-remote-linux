//! Runs inside the virtual machine that run.sh boots, twice: the second time after a restart.
//!
//! The machine is the client. Its network, the internet and the gateway with its LAN are network
//! namespaces in it:
//!
//!     client  192.0.2.10, 2001:db8:1::10     (and 192.0.3.10 as another network)
//!     isp     192.0.2.1 with its DNS server; the internet's 203.0.113.x and 2001:db8:80::80
//!     gw      198.51.100.5 (.13 later, .9 is dead), WireGuard 10.9.0.1
//!     lan     10.20.0.10, DNS server 10.20.0.53
//!
//! A firewall in `isp` counts every packet of the client that is not WireGuard or allowed by name;
//! a test of leaks tries hard to send some and looks at that count.

mod common;

use common::*;
use serde_json::Value;
use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    net::UdpSocket,
    process::{Command, Stdio},
    sync::mpsc::channel,
    thread,
    time::Duration,
};

const WEB6: &str = "2001:db8:80::80";

// ---- Small servers, run in the namespaces ----

/// Answers from `hosts-<name>`, which the test can change, and notes every question.
fn serve_dns(address: &str, name: &str) {
    let socket = UdpSocket::bind((address, 53)).unwrap();
    let mut log = fs::File::create(format!("{T}/dns-{name}")).unwrap();
    let mut buffer = [0; 1500];
    while let Ok((length, from)) = socket.recv_from(&mut buffer) {
        let question = &buffer[..length];
        let (mut at, mut labels) = (12, Vec::new());
        while question[at] != 0 {
            let end = at + 1 + usize::from(question[at]);
            labels.push(String::from_utf8_lossy(&question[at + 1..end]).to_lowercase());
            at = end;
        }
        let (host, kind) = (labels.join("."), question[at + 2]);
        writeln!(log, "{host} {}", from.ip()).unwrap();
        let hosts = fs::read_to_string(format!("{T}/hosts-{name}")).unwrap_or_default();
        let mut found: Vec<_> = hosts
            .lines()
            .filter_map(|line| line.split_once(' '))
            .filter(|(known, _)| *known == host)
            .map(|(_, ip)| ip.to_owned())
            .collect();
        if found.is_empty() && host.ends_with(".example") {
            found = vec![WEB.into()];
        }
        let v4: Vec<std::net::Ipv4Addr> = found.iter().filter_map(|ip| ip.parse().ok()).collect();
        let count = if kind == 1 { v4.len() as u8 } else { 0 };
        let code = if found.is_empty() { 3 } else { 0 };
        let mut answer = question[..2].to_vec();
        answer.extend([0x81, 0x80 | code, 0, 1, 0, count, 0, 0, 0, 0]);
        answer.extend(&question[12..at + 5]);
        for ip in v4.iter().take(count.into()) {
            answer.extend([0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 1, 0, 4]);
            answer.extend(ip.octets());
        }
        let _ = socket.send_to(&answer, from);
    }
}

fn lookup(name: &str) -> String {
    out(&format!(
        "timeout 8 getent ahostsv4 {name} | cut -d' ' -f1 | sort -u"
    ))
}

/// Everything about the network that could have changed, ours and not ours.
fn network() -> String {
    out(
        "ip -d link | grep -v ' state \\|link/' ; ip addr | grep 'inet'; ip rule; ip -6 rule
        ip route show table all | sort; ip -6 route show table all | sed 's/ expires [^ ]*//' | sort
        resolvectl dns; resolvectl domain; readlink /etc/resolv.conf; cat /etc/resolv.conf",
    )
}

fn ours() -> String {
    out("ip link show uur-vpn 2>/dev/null; ip rule | grep 'proto 117'; ip -6 rule | grep 'proto 117'
        ip route show table all proto 117; ip -6 route show table all proto 117")
}

/// Tries every way out that must be closed, and says what got out.
fn leaks(round: u32) -> String {
    must(
        "ip netns exec isp nft reset counter inet watch leaked >/dev/null; ip netns exec isp nft flush set inet watch what",
    );
    let before = asked().len();
    let mut open = Vec::new();
    for (address, port) in [(WEB, 80), (WEB6, 80), ("203.0.113.22", 80), (HUB, 80)] {
        match seen_as(address, port).as_deref() {
            None | Some("198.51.100.5") => {}
            Some(from) => open.push(format!("{address} saw {from}")),
        }
    }
    // Datagrams, pings, a DNS server chosen by a program, and lookups the usual way.
    out(&format!(
        "for to in {WEB} {WEB6}; do ping -c1 -W1 $to; done"
    ));
    // The machine next door may be reached directly, except for names.
    let ports: [&[u16]; 2] = [&[53, 123, 9999], &[53]];
    for (any, to, ports) in [
        ("0.0.0.0", WEB, ports[0]),
        ("::", WEB6, ports[0]),
        ("0.0.0.0", "192.0.2.1", ports[1]),
    ] {
        let socket = UdpSocket::bind((any, 0)).unwrap();
        for &port in ports {
            let mut question = vec![7, 7, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 6];
            question.extend(b"direct\x07example\x00\x00\x01\x00\x01");
            let _ = socket.send_to(&question, (to, port));
        }
    }
    lookup(&format!("secret{round}.example"));
    thread::sleep(Duration::from_millis(500));
    let counted = out("ip netns exec isp nft list counter inet watch leaked | grep packets");
    if !counted.contains("packets 0 ") {
        open.push(out("ip netns exec isp nft list set inet watch what"));
    }
    let known = known_hosts();
    let names = asked().split_off(before);
    open.extend(names.into_iter().filter(|name| !known.contains(name)));
    open.join("\n")
}

/// The names the local DNS server was asked for by this machine itself. Through the tunnel it is
/// asked by the gateway.
fn asked() -> Vec<String> {
    let text = fs::read_to_string(format!("{T}/dns-isp")).unwrap_or_default();
    let questions = text.lines().filter_map(|line| line.split_once(' '));
    let direct = questions.filter(|(_, from)| from.starts_with("192.0."));
    direct.map(|(name, _)| name.to_owned()).collect()
}

/// The servers of the VPN and of the account, which are looked up past a tunnel that is down.
fn known_hosts() -> Vec<String> {
    let text = fs::read_to_string(format!("{T}/hosts-isp")).unwrap_or_default();
    text.lines()
        .filter_map(|line| Some(line.split_once(' ')?.0.to_owned()))
        .collect()
}

/// The program of the VPN.
fn up(more: &[&str]) -> Program {
    Program::up("vpn", &[&["v1"], more].concat())
}

// ---- The networks ----

/// What systemd-networkd knows of the client. It has to be there before the restart as well.
fn configure_client() {
    for (name, net, v6) in [
        ("lan0", "192.0.2", "2001:db8:1"),
        ("lan1", "192.0.3", "2001:db8:3"),
    ] {
        let metric = if name == "lan0" { 100 } else { 200 };
        let text = format!(
            "[Match]\nName={name}\n[Network]\nAddress={net}.10/24\nAddress={v6}::10/64\nDNS=192.0.2.1\n\
             IPv6AcceptRA=no\nLinkLocalAddressing=no\n\
             [Route]\nGateway={net}.1\nMetric={metric}\n[Route]\nGateway={v6}::1\nMetric={metric}\n"
        );
        fs::write(format!("/etc/systemd/network/{name}.network"), text).unwrap();
    }
}

fn make_networks() {
    must("for n in isp gw lan; do ip netns add $n; ip -n $n link set lo up; done
        ip link add lan0 type veth peer name c0 netns isp
        ip link add lan1 type veth peer name c1 netns isp
        ip -n isp link add g0 type veth peer name i0 netns gw
        ip -n gw link add l0 type veth peer name g0 netns lan
        for n in isp gw; do ip netns exec $n sysctl -qw net.ipv4.ip_forward=1 net.ipv6.conf.all.forwarding=1; done
        ip -n isp link add net type dummy
        for a in 192.0.2.1/24 2001:db8:1::1/64; do ip -n isp addr add $a dev c0 nodad; done
        for a in 192.0.3.1/24 2001:db8:3::1/64; do ip -n isp addr add $a dev c1 nodad; done
        for a in 203.0.113.80/24 203.0.113.22/24 203.0.113.90/24 2001:db8:80::80/64; do ip -n isp addr add $a dev net nodad; done
        for a in 198.51.100.1/24 2001:db8:51::1/64; do ip -n isp addr add $a dev g0 nodad; done
        for a in 198.51.100.5/24 2001:db8:51::5/64; do ip -n gw addr add $a dev i0 nodad; done
        ip -n gw addr add 10.20.0.1/24 dev l0
        for a in 10.20.0.10/24 10.20.0.53/24; do ip -n lan addr add $a dev g0; done
        for i in c0 c1 net g0; do ip -n isp link set $i up; done
        for i in i0 l0; do ip -n gw link set $i up; done
        ip -n lan link set g0 up
        ip -n gw route add default via 198.51.100.1; ip -n gw -6 route add default via 2001:db8:51::1
        ip -n lan route add default via 10.20.0.1
        ip link set lan0 up; ip link set lan1 up");
    fs::write(
        format!("{T}/watch.nft"),
        "table inet watch {
            counter leaked { }
            set what { type ipv4_addr . inet_proto . inet_service; flags dynamic; }
            chain in {
                type filter hook prerouting priority -300;
                iifname != { \"c0\", \"c1\" } accept
                ip daddr { 198.51.100.5, 198.51.100.9, 198.51.100.13 } udp dport 51820 accept
                ip daddr 203.0.113.22 tcp sport 22 accept
                ip daddr 203.0.113.90 tcp dport 443 accept
                ip daddr 192.0.2.1 udp dport 53 accept
                ip daddr 192.0.2.1 tcp dport 80 accept
                ip6 daddr ff00::/8 accept
                ip daddr { 224.0.0.0/4 } accept
                icmpv6 type { nd-neighbor-solicit, nd-neighbor-advert, nd-router-solicit } accept
                add @what { ip daddr . meta l4proto . th dport }
                counter name leaked
            }
        }",
    )
    .unwrap();
    must(&format!("ip netns exec isp nft -f {T}/watch.nft"));
    must(
        "ip netns exec gw nft 'table inet nat { chain out { type nat hook postrouting priority 100; iifname \"wg0\" oifname \"i0\" masquerade; }; }'",
    );
    start("isp", &["web", "80"]);
    start("isp", &["dns", "192.0.2.1", "isp"]);
    start("lan", &["web", "80"]);
    start("lan", &["dns", "10.20.0.53", "lan"]);
    start("gw", &["web", "443"]);
}

fn make_server() {
    must(&format!(
        "mkdir -p {KEYS}; cd {KEYS}; umask 077
        [ -e server ] || for k in server client; do wg genkey > $k; wg pubkey < $k > $k.pub; done
        [ -e psk ] || wg genpsk > psk
        ip -n gw link add wg0 type wireguard
        ip netns exec gw wg set wg0 listen-port 51820 private-key server peer $(cat client.pub) allowed-ips 10.9.0.2/32,fd09::2/128
        ip -n gw addr add 10.9.0.1/24 dev wg0; ip -n gw addr add fd09::1/64 dev wg0 nodad; ip -n gw link set wg0 up mtu 1280"
    ));
}

fn start_mock() -> Mock {
    let (mut mock, names) = start_console();
    let server = |last: u8| format!("vpn.example 198.51.100.{last}\n");
    fs::write(
        format!("{T}/hosts-isp"),
        names.clone() + &server(9) + &server(5),
    )
    .unwrap();
    fs::write(
        format!("{T}/hosts-lan"),
        names + "inside.acme.lan 10.20.0.10\n",
    )
    .unwrap();
    let change = serde_json::json!({
        "server": {"server_endpoint": "vpn.example:51820", "server_public_key": key("server.pub"), "gateway_ip": "10.9.0.1",
            "dns": ["10.20.0.53"], "domain_suffix": ["acme.lan"], "subnets": ["10.20.0.0/24", "10.9.0.0/24"]},
        "client": {"private_key": key("client"), "address": "10.9.0.2/32"},
    });
    assert_eq!(mock.say(&format!("vpn {change}")), "changed");
    until(10, || seen_as("192.0.2.1", 80).is_some());
    sign_in();
    mock
}

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["web", port] => serve_web(port.parse().unwrap()),
        ["dns", address, name] => serve_dns(address, name),
        ["hub", to] => serve_hub(to.to_owned()),
        _ => run_twice(first, second),
    }
}

fn first(r: &mut Results) {
    fs::create_dir_all(T).unwrap();
    configure_client();
    // Strict, the hardest case for replies that leave another way than the routes say.
    must(
        "sysctl -qw net.ipv4.conf.all.rp_filter=1 net.ipv4.conf.default.rp_filter=1; systemctl restart systemd-networkd",
    );
    make_networks();
    fs::create_dir_all(KEYS).unwrap();
    must("systemctl restart systemd-networkd");
    r.check(
        "the networks work without the VPN",
        until(20, || seen_as(WEB, 80).as_deref() == Some("192.0.2.10")),
        network(),
    );

    // A kernel without WireGuard: the module exists and is not loaded yet.
    must(&format!("mkdir -p /run/modprobe.d; echo 'install wireguard /bin/false' > /run/modprobe.d/no.conf; cd {KEYS}; umask 077
        for k in server client; do wg genkey > $k; wg pubkey < $k > $k.pub; done"));
    let mut mock = start_mock();
    let mut vpn = up(&["--unattended"]);
    let told = vpn.phase(20, "off") && vpn.last["status"]["reason"] == "no_wireguard";
    r.check(
        "without WireGuard in the kernel it says so and stops",
        told && ours().is_empty(),
        &vpn.last,
    );
    let _ = vpn.child.wait();
    must("rm /run/modprobe.d/no.conf");
    make_server();

    // Things of others that look like ours.
    must("ip link add dummy0 type dummy; ip link set dummy0 up; ip addr add 198.18.0.1/32 dev dummy0
        ip rule add from 198.18.0.9 table 99 priority 20103; ip route add 198.18.5.0/24 dev dummy0 table 75751
        ip route add 198.18.6.0/24 dev dummy0 table 99");
    until(10, || !network().contains("tentative"));
    let before = network();

    // A person works on this machine over SSH, from far away.
    must(
        "mkdir -p -m700 /root/.ssh; ssh-keygen -q -t ed25519 -N '' -f /root/.ssh/id; cat /root/.ssh/id.pub > /root/.ssh/authorized_keys",
    );
    let ssh = "ip netns exec isp ssh -i /root/.ssh/id -b 203.0.113.22 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=5 root@192.0.2.10";
    let mut session = Command::new("sh")
        .args(["-c", &format!("{ssh} cat")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut typed = session.stdin.take().unwrap();
    let mut echoed = BufReader::new(session.stdout.take().unwrap());
    let (send, echo) = channel();
    thread::spawn(move || {
        let mut line = String::new();
        while echoed.read_line(&mut line).is_ok_and(|n| n > 0) {
            let _ = send.send(std::mem::take(&mut line));
        }
    });
    let mut types = move |text: &str| {
        let _ = writeln!(typed, "{text}");
        echo.recv_timeout(Duration::from_secs(10))
            .is_ok_and(|line| line.trim() == text)
    };
    r.check("SSH works before", types("one"), "");

    // Which address comes first changes with each lookup.
    let mut vpn = up(&[]);
    let mut connected = vpn.phase(40, "connected");
    for _ in 0..10 {
        if !out("ip -n isp neigh show 198.51.100.9").is_empty() {
            break;
        }
        vpn.down();
        vpn = up(&[]);
        connected = vpn.phase(40, "connected");
    }
    let status = vpn.status();
    let tried = out("ip -n isp neigh show 198.51.100.9");
    let past = connected && status["server"] == "198.51.100.5:51820" && !tried.is_empty();
    r.check(
        "it connects, past a dead address of the server",
        past,
        &status,
    );
    r.check(
        "the internet sees the gateway",
        seen_as(WEB, 80).as_deref() == Some("198.51.100.5"),
        ours(),
    );
    r.check(
        "a machine in the LAN is reached",
        seen_as("10.20.0.10", 80).as_deref() == Some("10.9.0.2"),
        ours(),
    );
    r.check(
        "names of the site work",
        lookup("inside.acme.lan") == "10.20.0.10",
        out("resolvectl"),
    );
    r.check(
        "the network next door is still reached directly",
        seen_as("192.0.2.1", 80).as_deref() == Some("192.0.2.10"),
        "",
    );
    let leaked = leaks(1);
    r.check("nothing leaks while connected", leaked.is_empty(), leaked);
    r.check(
        "IPv6 is held back and the status says so",
        seen_as(WEB6, 80).is_none() && status["message"].to_string().contains("IPv6"),
        &status,
    );
    r.check("the SSH session goes on", types("two"), "");
    r.check(
        "a new SSH session starts",
        out(&format!("{ssh} echo fine")) == "fine",
        out(&format!("{ssh} true")),
    );
    r.check("SSH through the tunnel is answered through the tunnel", out("ip netns exec lan ssh -i /root/.ssh/id -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=5 root@10.9.0.2 echo fine") == "fine", "");

    // Others clear the rules away: systemd-networkd does so when it starts.
    must("systemctl restart systemd-networkd; sleep 3");
    r.check(
        "restarting systemd-networkd leaves it working",
        until(1, || seen_as(WEB, 80).as_deref() == Some("198.51.100.5")),
        ours(),
    );
    must(
        "ip rule flush; ip rule add priority 32766 table main; ip rule add priority 32767 table default; ip rule add from 198.18.0.9 table 99 priority 20103",
    );
    r.check(
        "rules that somebody removes come back at once",
        until(1, || ours().contains("from all lookup 75751")),
        ours(),
    );
    let leaked = leaks(2);
    r.check("nothing leaks after that", leaked.is_empty(), leaked);

    // A network that hands out routes to pull traffic past a VPN.
    must("ip route add 0.0.0.0/1 via 192.0.2.1; ip route add 128.0.0.0/1 via 192.0.2.1");
    let leaked = leaks(5);
    r.check(
        "wide routes of the network do not pull traffic out",
        leaked.is_empty(),
        leaked,
    );
    must("ip route del 0.0.0.0/1; ip route del 128.0.0.0/1");

    // Somebody removes the interface while our program cannot react.
    let pid = vpn.child.id();
    must(&format!("kill -STOP {pid}; ip link del uur-vpn"));
    // systemd-resolved then binds its questions to another interface, which goes past any route.
    let leaked = leaks(6).replace("secret6.example", "");
    let leaked = leaked.trim();
    r.check(
        "nothing leaks when the interface is gone",
        leaked.is_empty(),
        leaked,
    );
    must(&format!("kill -CONT {pid}"));
    let back = until(30, || {
        vpn.status()["phase"] == "connected" && seen_as(WEB, 80).as_deref() == Some("198.51.100.5")
    });
    r.check("the interface comes back", back, vpn.status());

    // Another network.
    must("ip link set lan0 down");
    let moved = "ip netns exec gw wg show wg0 endpoints | grep -q 192.0.3.10:";
    let back = until(20, || {
        sh(moved).0
            && vpn.status()["phase"] == "connected"
            && seen_as(WEB, 80).as_deref() == Some("198.51.100.5")
    });
    r.check("it goes on in another network", back, vpn.told());
    let leaked = leaks(3);
    r.check("nothing leaks there", leaked.is_empty(), leaked);
    must("ip link set lan0 up");
    r.check(
        "and back in the first",
        until(30, || {
            seen_as("192.0.2.1", 80).as_deref() == Some("192.0.2.10")
                && seen_as(WEB, 80).as_deref() == Some("198.51.100.5")
        }),
        vpn.status(),
    );

    // Sleep, for real. The clock of the test stands still meanwhile.
    let last = || {
        out("ip netns exec gw wg show wg0 latest-handshakes | cut -f2")
            .parse::<u64>()
            .unwrap_or(0)
    };
    thread::sleep(Duration::from_secs(6));
    let shaken = last();
    let slept =
        out("cat /sys/power/state /sys/power/mem_sleep; timeout 60 rtcwake -v -m mem -s 12");
    r.check(
        "it connects again after sleep",
        until(10, || last() > shaken + 5) && until(20, || seen_as(WEB, 80).is_some()),
        format!("{slept}\n{shaken} {}", last()),
    );

    // The server goes away, and with it the only allowed way.
    thread::sleep(Duration::from_secs(65));
    vpn.status();
    must(
        "ip -n gw addr del 198.51.100.5/24 dev i0; ip -n gw addr add 198.51.100.13/24 dev i0; ip -n gw route replace default via 198.51.100.1",
    );
    let noticed = vpn.phase(60, "reconnecting");
    let status = vpn.status();
    r.check("a dead server is noticed within a minute", noticed, &status);
    r.check(
        "the status says that traffic is held back",
        status["message"]
            .to_string()
            .contains("does not go around it"),
        &status,
    );
    let leaked = leaks(4);
    r.check(
        "nothing leaks while the tunnel is down",
        leaked.is_empty(),
        leaked,
    );
    r.check(
        "the SSH session goes on while it is down",
        types("three"),
        "",
    );
    r.check(
        "the network next door too",
        seen_as("192.0.2.1", 80).is_some(),
        "",
    );
    vpn.say("refresh");
    let asked = vpn.event(60, |line| {
        line["refreshed"] == true || line["error"].is_string()
    });
    r.check(
        "the hub is reached past the dead tunnel",
        asked && vpn.last["refreshed"] == true,
        &vpn.last,
    );
    // Its name leads to another address now, and only a lookup past the tunnel can find that.
    let hosts = fs::read_to_string(format!("{T}/hosts-isp")).unwrap();
    fs::write(
        format!("{T}/hosts-isp"),
        hosts
            .replace("198.51.100.9", "198.51.100.13")
            .replace("vpn.example 198.51.100.5\n", ""),
    )
    .unwrap();
    let back = vpn.phase(120, "connected");
    r.check(
        "a server that moved is found again",
        back && seen_as(WEB, 80).as_deref() == Some("198.51.100.13"),
        vpn.status(),
    );
    must(
        "ip -n gw addr del 198.51.100.13/24 dev i0; ip -n gw addr add 198.51.100.5/24 dev i0; ip -n gw route replace default via 198.51.100.1",
    );
    fs::write(format!("{T}/hosts-isp"), hosts).unwrap();
    r.check("disconnecting works", vpn.down(), "");
    let tidy = |r: &mut Results, when: &str| {
        let same = until(5, || network() == before);
        fs::write("/tmp/before", &before).unwrap();
        fs::write("/tmp/after", network()).unwrap();
        r.check(
            &format!("the network is as it was after {when}"),
            same,
            out("diff /tmp/before /tmp/after"),
        );
        r.check(
            &format!("the internet is reached directly after {when}"),
            until(5, || seen_as(WEB, 80).as_deref() == Some("192.0.2.10")),
            "",
        );
    };
    tidy(r, "disconnecting");
    r.check("the SSH session goes on afterwards", types("four"), "");
    let _ = session.kill();
    let _ = session.wait();

    // IPv6 through the tunnel, and only some addresses.
    let v6 = |address: &str, net: &str| {
        format!(
            r#"vpn {{"client": {{"address": "{address}"}}, "server": {{"subnets": ["10.20.0.0/24"{net}]}}}}"#
        )
    };
    mock.say(&v6("10.9.0.2/32,fd09::2/128", r#", "::/0""#));
    refresh();
    let mut vpn = up(&[]);
    vpn.phase(40, "connected");
    r.check(
        "with an IPv6 address IPv6 goes through",
        until(5, || seen_as(WEB6, 80).as_deref() == Some("2001:db8:51::5")),
        vpn.status(),
    );
    vpn.down();
    let mut vpn = up(&["--only", "10.20.0.0/24"]);
    vpn.phase(40, "connected");
    let both =
        seen_as("10.20.0.10", 80).is_some() && seen_as(WEB, 80).as_deref() == Some("192.0.2.10");
    r.check(
        "with a list of addresses only those go through",
        both && lookup("inside.acme.lan") == "10.20.0.10",
        vpn.status(),
    );
    vpn.down();
    tidy(r, "a list of addresses");

    // Killed. What is left keeps traffic from leaking until it is cleaned up.
    let mut vpn = up(&[]);
    vpn.phase(40, "connected");
    vpn.kill();
    r.check(
        "after kill -9 the traffic stays in the tunnel",
        seen_as(WEB, 80).as_deref() == Some("198.51.100.5"),
        "",
    );
    r.check(
        "the clean-up of the unit works",
        sh("/opt/bin/vpn clean").0,
        "",
    );
    tidy(r, "kill -9 and the clean-up");
    let mut vpn = up(&[]);
    vpn.phase(40, "connected");
    vpn.kill();
    let mut vpn = up(&[]);
    r.check(
        "after kill -9 the next start works",
        vpn.phase(40, "connected"),
        &vpn.last,
    );
    vpn.down();
    tidy(r, "kill -9 and another start");

    // An interface of somebody else with our name.
    must("ip link add uur-vpn type dummy");
    let mut vpn = up(&[]);
    let told = vpn.phase(40, "off") && vpn.last["status"]["reason"] == "name_taken";
    let kept = out("ip -d link show uur-vpn").contains("dummy");
    r.check(
        "somebody else's interface with our name is left alone",
        told && kept,
        vpn.told(),
    );
    vpn.kill();
    must("ip link del uur-vpn");
    tidy(r, "that");

    // No systemd-resolved.
    must(
        "systemctl stop systemd-resolved; rm /etc/resolv.conf; echo nameserver 192.0.2.1 > /etc/resolv.conf",
    );
    let mut vpn = up(&[]);
    let up = vpn.phase(40, "connected");
    let status = vpn.status();
    let fine = status["dns"] == "no_resolved"
        && status["message"].to_string().contains("systemd-resolved")
        && seen_as(WEB, 80).as_deref() == Some("198.51.100.5");
    r.check(
        "without systemd-resolved the tunnel works and the status says what is missing",
        up && fine,
        &status,
    );
    r.check(
        "and names are looked up as before",
        lookup("web.example") == WEB,
        "",
    );
    vpn.down();
    must(
        "rm /etc/resolv.conf; ln -s /run/systemd/resolve/stub-resolv.conf /etc/resolv.conf; systemctl start systemd-resolved",
    );

    // The machine's own service, for the restart.
    fs::write("/etc/systemd/system/vpn-test.service", format!(
        "[Unit]\nAfter=network.target\n[Service]\nExecStart=/opt/bin/vpn --root {ACCOUNTS} --mock {T}/servers.json up v1 --unattended\n\
         ExecStopPost=/opt/bin/vpn clean\nStandardOutput=append:{T}/service\nStandardError=append:{T}/service\n[Install]\nWantedBy=multi-user.target\n"
    )).unwrap();
    must("systemctl daemon-reload; systemctl enable --now vpn-test");
    r.check(
        "as a service it connects",
        until(40, || seen_as(WEB, 80).as_deref() == Some("198.51.100.5")),
        out(&format!("cat {T}/service")),
    );
    must("systemctl kill -s KILL vpn-test");
    until(10, || out("systemctl is-active vpn-test") == "failed");
    tidy(r, "kill -9 of the service");
    must("systemctl reset-failed vpn-test; systemctl start vpn-test");
    until(40, || seen_as(WEB, 80).as_deref() == Some("198.51.100.5"));
}

/// Nobody has signed in to this machine, and at first it has no network either.
fn second(r: &mut Results) {
    let log = || fs::read_to_string(format!("{T}/service")).unwrap_or_default();
    let last = || {
        serde_json::from_str::<Value>(log().lines().last().unwrap_or_default()).unwrap_or_default()
    };
    let phase = |name: &str| last()["status"]["phase"] == name;
    r.check(
        "at start it waits for the network",
        until(20, || last()["status"]["reason"] == "no_network"),
        log(),
    );
    r.check(
        "nothing of the last run is left",
        !ours().contains("lookup"),
        ours(),
    );
    make_server_and_networks();
    let through = || seen_as(WEB, 80).as_deref() == Some("198.51.100.5");
    r.check(
        "with the network it connects by itself, with nobody signed in",
        until(60, || phase("connected") && through()),
        log(),
    );
    r.check(
        "nobody is signed in",
        out("who; ls /run/user 2>/dev/null").is_empty(),
        out("who; ls /run/user"),
    );
    must("systemctl stop vpn-test");
    r.check(
        "stopping the service removes everything",
        ours().is_empty(),
        ours(),
    );

    // MFA.
    let _ = fs::remove_dir_all(ACCOUNTS);
    let mut mock = start_mock();
    let psk = fs::read_to_string(format!("{KEYS}/psk")).unwrap();
    must(&format!(
        "cd {KEYS}; ip netns exec gw wg set wg0 peer $(cat client.pub) preshared-key psk"
    ));
    mock.say(&format!(
        r#"vpn {{"mfa": true, "seconds": 130, "preshared_key": "{}"}}"#,
        psk.trim()
    ));
    refresh();
    out("systemctl start vpn-test; sleep 3");
    let said = log();
    let plain = said.lines().last().unwrap_or_default().to_owned();
    r.check(
        "a VPN with MFA says that it cannot run unattended",
        plain.contains("cannot run unattended") && out("systemctl is-active vpn-test") == "failed",
        &plain,
    );
    let mut vpn = up(&[]);
    r.check(
        "with a person it asks for a sign-in",
        vpn.event(20, |line| line["event"] == "sign_in"),
        &vpn.last,
    );
    let link = mock.say("vpn-link");
    vpn.say(&link);
    r.check(
        "and connects with the session's key",
        vpn.phase(20, "connected") && through(),
        &vpn.last,
    );
    r.check(
        "it warns before the session ends",
        vpn.event(90, |line| line["event"] == "session_ends_soon"),
        &vpn.last,
    );
    r.check(
        "and ends with it",
        vpn.phase(90, "off") && vpn.last["status"]["reason"] == "session_ended",
        &vpn.last,
    );
    let _ = vpn.child.wait();
    r.check("nothing is left after that", ours().is_empty(), ours());
}

fn make_server_and_networks() {
    make_networks();
    make_server();
}
