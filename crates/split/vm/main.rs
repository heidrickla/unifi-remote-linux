//! Runs inside the virtual machine that ../vpn/vm/run.sh boots, twice: the second time after a
//! restart. The machine is the client; the rest are network namespaces in it:
//!
//!     client  192.0.2.10, 2001:db8:1::10
//!     isp     192.0.2.1 with its DNS server; the internet's 203.0.113.x and 2001:db8:80::80
//!     gwa     198.51.100.5, WireGuard for 10.9.0.2;   lana  10.20.0.10, DNS server 10.20.0.53
//!     gwb     198.51.101.5, WireGuard for 10.9.0.2;   lanb  10.20.0.10, DNS server 10.20.0.53
//!
//! Both sites have the same networks and gave this machine the same address, so only the choice of
//! the tunnel tells them apart. The provider counts packets of the client to where only a tunnel may
//! lead, and each gateway counts packets out of its tunnel that do not belong there.

#[path = "../../vpn/vm/common.rs"]
mod common;

use common::*;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{IpAddr, TcpListener, TcpStream, UdpSocket},
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

const WEB6: &str = "2001:db8:80::80";
/// Where somebody works on this machine from.
const FAR: &str = "203.0.113.22";
/// What servers see of the client: directly, and through the sites.
const DIRECT: &str = "192.0.2.10";
const DIRECT6: &str = "2001:db8:1::10";
const VIA_A: &str = "198.51.100.5";
const VIA_B: &str = "198.51.101.5";

// ---- Small servers, run in the namespaces ----

/// Says who it is and whom it sees, once for each line.
fn serve_lines(name: &str) {
    for stream in TcpListener::bind(("0.0.0.0", 7))
        .unwrap()
        .incoming()
        .flatten()
    {
        let name = name.to_owned();
        thread::spawn(move || {
            let from = stream.peer_addr().unwrap().ip();
            let mut into = stream.try_clone().unwrap();
            for _ in BufReader::new(stream).lines().map_while(Result::ok) {
                if writeln!(into, "{name} {from}").is_err() {
                    break;
                }
            }
        });
    }
}

fn wire(host: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for label in host.split('.') {
        out.push(label.len() as u8);
        out.extend(label.bytes());
    }
    out.push(0);
    out
}

/// Answers from `hosts-<name>`, lines of name, type, seconds and value, and notes every question.
fn serve_dns(address: &str, name: &str) {
    fs::write(format!("{T}/dns-{name}"), "").unwrap();
    let (long, own) = (TcpListener::bind((address, 53)).unwrap(), name.to_owned());
    thread::spawn(move || {
        for mut stream in long.incoming().flatten() {
            let mut length = [0; 2];
            stream.read_exact(&mut length).unwrap();
            let mut question = vec![0; usize::from(u16::from_be_bytes(length))];
            stream.read_exact(&mut question).unwrap();
            let (said, _) = answer(&question, stream.peer_addr().unwrap().ip(), &own);
            let length = (said.len() as u16).to_be_bytes();
            let _ = stream.write_all(&[&length[..], &said].concat());
        }
    });
    let socket = UdpSocket::bind((address, 53)).unwrap();
    let mut buffer = [0; 1500];
    while let Ok((length, from)) = socket.recv_from(&mut buffer) {
        let (mut said, guess) = answer(&buffer[..length], from.ip(), name);
        if guess {
            let mut wrong = said.clone();
            wrong[0] ^= 0xff;
            let end = wrong.len();
            wrong[end - 4..].copy_from_slice(&[203, 0, 113, 80]);
            let _ = socket.send_to(&wrong, from);
            let _ = socket.send_to(&wrong[..end - 9], from);
        }
        if said.len() > 512 {
            said[2] |= 2;
            said.truncate(512);
        }
        let _ = socket.send_to(&said, from);
    }
}

/// One answer, and whether somebody guesses at it first.
fn answer(question: &[u8], from: IpAddr, name: &str) -> (Vec<u8>, bool) {
    let (mut at, mut labels) = (12, Vec::new());
    while question[at] != 0 {
        let end = at + 1 + usize::from(question[at]);
        labels.push(String::from_utf8_lossy(&question[at + 1..end]).to_lowercase());
        at = end;
    }
    let (host, kind) = (labels.join("."), question[at + 2]);
    let log = fs::File::options()
        .append(true)
        .open(format!("{T}/dns-{name}"));
    writeln!(log.unwrap(), "{host} {from}").unwrap();
    let text = fs::read_to_string(format!("{T}/hosts-{name}")).unwrap_or_default();
    let lines: Vec<Vec<&str>> = text.lines().map(|l| l.split(' ').collect()).collect();
    let known = lines.iter().any(|line| line[0] == host);
    let mut answer = question[..2].to_vec();
    answer.extend([0x81, if known { 0x80 } else { 0x83 }]);
    answer.extend([0, 1, 0, 0, 0, 0, 0, 0]);
    answer.extend(&question[12..at + 5]);
    let mut add = |owner: &str, kind: u8, ttl: &str, data: &[u8]| {
        answer[7] += 1;
        answer.extend(wire(owner));
        answer.extend([0, kind, 0, 1]);
        answer.extend(ttl.parse::<u32>().unwrap().to_be_bytes());
        answer.extend([0, data.len() as u8]);
        answer.extend(data);
    };
    let v4 = |ip: &str| ip.parse::<std::net::Ipv4Addr>().unwrap().octets();
    let mut owner = host.clone();
    // An alias to a name it has not is left to whoever asks.
    for _ in 0..8 {
        let mut next = None;
        for line in lines.iter().filter(|line| line[0] == owner) {
            match (line[1], kind) {
                ("cname", _) => {
                    add(&owner, 5, line[2], &wire(line[3]));
                    next = Some(line[3].to_owned());
                }
                ("a", 1) => add(&owner, 1, line[2], &v4(line[3])),
                ("aaaa", 28) => {
                    let ip: std::net::Ipv6Addr = line[3].parse().unwrap();
                    add(&owner, 28, line[2], &ip.octets());
                }
                ("slow", 1) => thread::sleep(Duration::from_secs(1)),
                // An address for a name that nobody asked about.
                ("lie", 1) => add(line[3], 1, "60", &v4(WEB)),
                _ => {}
            }
        }
        match next {
            Some(next) => owner = next,
            None => break,
        }
    }
    let guess = lines.iter().any(|line| line[0] == host && line[1] == "id");
    (answer, guess)
}

// ---- Helpers ----

fn up(more: &[&str]) -> Program {
    Program::up("split", more)
}

/// Whether both sites are connected and traffic has its ways.
fn both(status: &Value) -> bool {
    let sites = status["sites"].as_array().into_iter().flatten();
    let up = sites.filter(|site| site["phase"] == "connected").count();
    status["phase"] == "connected" && up == 2
}

/// What the client gets for a name, the usual way.
fn lookup(name: &str) -> String {
    out(&format!(
        "timeout 10 getent ahosts {name} | cut -d' ' -f1 | sort -u"
    ))
}

/// Whom the server behind this name sees.
fn by_name(name: &str) -> String {
    let ip = lookup(name);
    match ip.parse::<IpAddr>() {
        Ok(_) => seen_as(&ip, 80).unwrap_or_else(|| format!("{ip} is not reached")),
        Err(_) => format!("addresses: {ip:?}"),
    }
}

/// A connection that stays open.
struct Line(io::Result<TcpStream>);

impl Line {
    fn open(ip: &str) -> Self {
        let to = format!("{ip}:7").parse().map_err(io::Error::other);
        Self(to.and_then(|to| {
            let stream = TcpStream::connect_timeout(&to, Duration::from_secs(3))?;
            stream.set_read_timeout(Some(Duration::from_secs(5)))?;
            Ok(stream)
        }))
    }

    /// Who is at the other end, and whom it sees.
    fn says(&mut self) -> String {
        let ask = |mut stream: &TcpStream| {
            let mut said = String::new();
            writeln!(stream, "x")?;
            BufReader::new(stream).read_line(&mut said)?;
            Ok::<_, io::Error>(said.trim().to_owned())
        };
        match &self.0 {
            Ok(stream) => ask(stream).unwrap_or_else(|error| error.to_string()),
            Err(error) => error.to_string(),
        }
    }
}

/// Names that the provider's DNS server was asked for by the client itself.
fn asked_outside() -> String {
    let text = fs::read_to_string(format!("{T}/dns-isp")).unwrap_or_default();
    let direct = text.lines().filter(|line| line.ends_with(DIRECT));
    let mut names: Vec<_> = direct.filter_map(|line| line.split(' ').next()).collect();
    names.sort();
    names.dedup();
    names.join(" ")
}

/// Names of the rules that got out, and names and packets that went where they do not belong.
fn leaks() -> String {
    let outside = asked_outside();
    let secret = |name: &&str| {
        // The servers of the VPN are found without it.
        let open = name.ends_with("public.corp.example") || name.starts_with("vpn-");
        (name.ends_with("corp.example") && !open)
            || name.ends_with("b.example")
            || ["one.example", "fast.example", "nas.internal", "files"].contains(name)
    };
    let mut found: Vec<_> = outside
        .split(' ')
        .filter(secret)
        .map(str::to_owned)
        .collect();
    for site in ["a", "b"] {
        let asked = fs::read_to_string(format!("{T}/dns-{site}")).unwrap_or_default();
        let other = |line: &&str| line.contains("other.example") || line.contains("public.");
        found.extend(
            asked
                .lines()
                .filter(other)
                .map(|l| format!("site {site}: {l}")),
        );
    }
    for space in ["isp", "gwa", "gwb"] {
        let counted = out(&format!("ip netns exec {space} nft list table inet watch"));
        if !counted.contains("packets 0 ") {
            found.push(format!("{space}: {counted}"));
        }
    }
    found.join("\n")
}

fn network() -> String {
    out(
        "ip -d link | grep -v ' state \\|link/' ; ip addr | grep 'inet'; ip rule; ip -6 rule
        ip route show table all | sort; ip -6 route show table all | sed 's/ expires [^ ]*//' | sort
        resolvectl dns; resolvectl domain; cat /etc/resolv.conf; nft list ruleset",
    )
}

fn ours() -> String {
    out(
        "ip link | grep uur-; ip rule | grep 'proto 117'; ip -6 rule | grep 'proto 117'; nft list tables | grep uur
        ip route show table all proto 117; ip -6 route show table all proto 117",
    )
}

// ---- The networks ----

fn configure_client() {
    let text = "[Match]\nName=lan0\n[Network]\nAddress=192.0.2.10/24\nAddress=2001:db8:1::10/64\nDNS=192.0.2.1\n\
        IPv6AcceptRA=no\nLinkLocalAddressing=no\n\
        [Route]\nGateway=192.0.2.1\n[Route]\nGateway=2001:db8:1::1\n";
    fs::write("/etc/systemd/network/lan0.network", text).unwrap();
}

fn make_networks() {
    must("for n in isp gwa gwb lana lanb; do ip netns add $n; ip -n $n link set lo up; done
        ip link add lan0 type veth peer name c0 netns isp
        for n in isp gwa gwb; do ip netns exec $n sysctl -qw net.ipv4.ip_forward=1 net.ipv6.conf.all.forwarding=1; done
        ip -n isp link add net type dummy; ip -n isp link set net up; ip -n isp link set c0 up
        for a in 192.0.2.1/24 2001:db8:1::1/64; do ip -n isp addr add $a dev c0 nodad; done
        for a in 22 60 70 71 72 80 81 90; do ip -n isp addr add 203.0.113.$a/24 dev net; done
        ip -n isp addr add 2001:db8:80::80/64 dev net nodad
        for s in a:100 b:101; do n=${s%:*}; net=198.51.${s#*:}
            ip -n isp link add g$n type veth peer name i0 netns gw$n
            ip -n gw$n link add l0 type veth peer name g0 netns lan$n
            ip -n isp addr add $net.1/24 dev g$n; ip -n isp link set g$n up
            ip -n gw$n addr add $net.5/24 dev i0; ip -n gw$n link set i0 up; ip -n gw$n route add default via $net.1
            ip -n gw$n addr add 10.20.0.1/24 dev l0; ip -n gw$n link set l0 up
            for a in 10 11 53; do ip -n lan$n addr add 10.20.0.$a/24 dev g0; done; ip -n lan$n link set g0 up
            ip -n lan$n route add default via 10.20.0.1
        done
        ip link set lan0 up");
    // 203.0.113.70 to .72 belong to names of the rules, .80 and .81 to nobody here.
    let watch = |space: &str, what: &str| {
        let text = format!(
            "table inet watch {{ set what {{ type ipv4_addr . inet_service; flags dynamic; }}
            chain in {{ type filter hook prerouting priority -300;\n{what} add @what {{ ip daddr . th dport }} counter\n}}\n}}\n"
        );
        fs::write(format!("{T}/watch-{space}.nft"), text).unwrap();
        must(&format!(
            "ip netns exec {space} nft -f {T}/watch-{space}.nft"
        ));
    };
    watch(
        "isp",
        "iifname \"c0\" ip daddr { 10.0.0.0/8, 203.0.113.70-203.0.113.72 }",
    );
    for space in ["gwa", "gwb"] {
        watch(
            space,
            "iifname \"wg0\" ip daddr != { 10.0.0.0/8, 203.0.113.0-203.0.113.79 }",
        );
        must(&format!(
            "ip netns exec {space} nft 'table inet nat {{ chain out {{ type nat hook postrouting priority 100; iifname \"wg0\" oifname \"i0\" masquerade; }}; chain pass {{ type filter hook forward priority 0; }}; }}'"
        ));
    }
    for (space, name) in [("isp", "net"), ("lana", "a"), ("lanb", "b")] {
        start(space, &["web", "80"]);
        start(space, &["lines", name]);
    }
    start("isp", &["dns", "192.0.2.1", "isp"]);
    start("lana", &["dns", "10.20.0.53", "a"]);
    start("lanb", &["dns", "10.20.0.53", "b"]);
}

fn make_servers() {
    must(&format!(
        "mkdir -p {KEYS}; cd {KEYS}; umask 077
        [ -e a ] || for k in a b client-a client-b; do wg genkey > $k; wg pubkey < $k > $k.pub; done
        [ -e psk ] || wg genpsk > psk
        for n in a b; do
            ip -n gw$n link add wg0 type wireguard
            ip netns exec gw$n wg set wg0 listen-port 51820 private-key $n peer $(cat client-$n.pub) allowed-ips 10.9.0.2/32
            ip -n gw$n addr add 10.9.0.1/24 dev wg0; ip -n gw$n link set wg0 up mtu 1280
        done"
    ));
}

fn rule(kind: &str, value: &str, how: &str, vpns: &[&str]) -> Value {
    json!({"type": kind, "value": value, "match_type": how, "vpn_ids": vpns})
}

/// The rules at the start.
fn splitting() -> Value {
    let network = |vpn: &str| json!({"vpn_id": vpn, "subnets": ["10.20.0.0/24"]});
    let mut fast = rule("domain", "fast.example", "suffix", &["v1", "v2"]);
    fast["shortest_path"] = true.into();
    json!({
        "enabled": true, "type": "tunnel", "revision": "1",
        "tunnel": [
            rule("domain", "corp.example", "suffix", &["v1"]),
            rule("domain", "b.example", "suffix", &["v2"]),
            rule("domain", "one.example", "full", &["v1"]),
            fast,
            rule("app", "/usr/bin/firefox", "", &["v1"]),
        ],
        "bypass": [rule("domain", "public.corp.example", "suffix", &[])],
        "site_networks": [network("v1"), network("v2")],
        "test_url": "http://test.example/",
    })
}

/// Gives the console everything about both sites, with these rules.
fn publish(mock: &mut Mock, splitting: &Value, resources: &Value, mfa: bool) {
    let healthy = json!({"available": true, "running": true, "configured": true});
    let server = |id: &str, site: &str, name: &str| {
        json!({"id": id, "site_id": site, "name": format!("Site {name}"), "groups": [], "enable": true,
            "health": healthy, "server_endpoint": format!("vpn-{name}.corp.example:51820"),
            "server_public_key": key(&format!("{name}.pub")), "dns": ["10.20.0.53"], "gateway_ip": "10.20.0.1"})
    };
    let client = |id: &str, site: &str, name: &str| {
        json!({"id": id, "site_id": site, "private_key": key(&format!("client-{name}")),
            "address": "10.9.0.2/32", "is_by_user": true})
    };
    let own = |id: &str| json!({"id": id, "is_by_user": true, "status": "applied", "online": true});
    let change = json!({
        "global": {
            "/services/vpn/list": [server("v1", "site-1", "a"), server("v2", "site-2", "b")],
            "/services/vpn/mfa_enforced": mfa,
            "/services/vpn/splitting": splitting,
            "/services/vpn/resources": resources,
        },
        "user": {
            "/services/desktop_vpn/list": [client("u1", "site-1", "a"), client("u2", "site-2", "b")],
            "/services/resources": {"list": [own("r1"), own("r2")]},
        },
    });
    assert_eq!(mock.say(&format!("places {change}")), "changed");
}

/// The program fetches the credential, and has it.
fn renew_rules(split: &mut Program) -> bool {
    // The library asks its server at most every ten seconds.
    until(40, || {
        split.say("refresh");
        let answered = |line: &Value| line["refreshed"] == true || line["error"].is_string();
        split.event(20, answered) && split.last["refreshed"] == true
    })
}

fn start_mock() -> Mock {
    let (mock, names) = start_console();
    let usual = |line: &str| {
        let (name, ip) = line.split_once(' ').unwrap();
        format!("{name} a 60 {ip}\n")
    };
    let hub: String = names.lines().map(usual).collect();
    fs::write(
        format!("{T}/hosts-isp"),
        hub + "vpn-a.corp.example a 60 198.51.100.5\nvpn-b.corp.example a 60 198.51.101.5\n\
            www.public.corp.example a 60 203.0.113.81\nother.example a 60 203.0.113.80\n\
            slow.public.corp.example slow 0 x\nslow.public.corp.example a 60 203.0.113.81\nx.one.example a 60 203.0.113.81\n\
            other.example aaaa 60 2001:db8:80::80\n",
    )
    .unwrap();
    fs::write(
        format!("{T}/hosts-a"),
        "wiki.corp.example a 60 10.20.0.10\nwiki.corp.example aaaa 60 2001:db8:80::80\n\
        app.corp.example cname 60 x.cdn.example\nx.cdn.example cname 5 y.cdn.example\ny.cdn.example a 5 203.0.113.70\n\
        far.corp.example cname 60 gone.corp.example\n\
        moving.corp.example a 1 203.0.113.71\none.example a 60 203.0.113.72\n\
        fast.example a 60 10.20.0.11\ntest.example a 60 203.0.113.60\n\
        extra.corp.example a 60 10.20.0.10\nextra.corp.example lie 60 other.example\n\
        self.corp.example a 60 127.0.0.1\nself.corp.example a 60 169.254.169.254\n\
        guess.corp.example id 0 x\nguess.corp.example a 60 10.20.0.10\n\
        circle.corp.example cname 60 circle2.corp.example\ncircle2.corp.example cname 60 circle.corp.example\n\
        hidden.other.example a 60 10.20.0.10\n",
    )
    .unwrap();
    let mut hosts = fs::File::options()
        .append(true)
        .open(format!("{T}/hosts-a"))
        .unwrap();
    for n in 100..140 {
        writeln!(hosts, "big.corp.example a 60 10.20.0.{n}").unwrap();
    }
    fs::write(
        format!("{T}/hosts-b"),
        "wiki.b.example a 60 10.20.0.10\nfast.example a 60 10.20.0.11\ntest.example a 60 203.0.113.60\n\
        nas.internal a 60 10.20.0.11\nfiles a 60 10.20.0.11\n",
    )
    .unwrap();
    mock
}

/// Somebody works on this machine over SSH, from far away.
fn ssh(from: &str, to: &str, command: &str) -> Child {
    let ssh = "ip netns exec isp ssh -i /root/.ssh/id -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=5 -o ServerAliveInterval=5";
    let mut shell = Command::new("sh");
    shell.args(["-c", &format!("{ssh} -b {from} root@{to} {command}")]);
    let piped = shell.stdin(Stdio::piped()).stdout(Stdio::piped());
    piped.spawn().unwrap()
}

/// Whether a new SSH session from this address works.
fn new_ssh(from: &str, to: &str) -> bool {
    let said = ssh(from, to, "echo fine").wait_with_output().unwrap();
    said.stdout == b"fine\n"
}

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["web", port] => serve_web(port.parse().unwrap()),
        ["lines", name] => serve_lines(name),
        ["dns", address, name] => serve_dns(address, name),
        ["hub", to] => serve_hub(to.to_owned()),
        _ => run_twice(first, second),
    }
}

fn first(r: &mut Results) {
    fs::create_dir_all(KEYS).unwrap();
    configure_client();
    // Strict, the hardest case for replies that leave another way than the routes say.
    must(
        "sysctl -qw net.ipv4.conf.all.rp_filter=1 net.ipv4.conf.default.rp_filter=1; systemctl restart systemd-networkd",
    );
    make_networks();
    make_servers();
    let mut mock = start_mock();
    publish(&mut mock, &splitting(), &json!([]), false);
    must("systemctl restart systemd-networkd");
    let works = until(20, || seen_as(WEB, 80).as_deref() == Some(DIRECT));
    r.check("the networks work without the VPN", works, network());
    sign_in();

    // Things of others that look like ours.
    must("ip link add dummy0 type dummy; ip link set dummy0 up; ip addr add 198.18.0.1/32 dev dummy0
        ip rule add from 198.18.0.9 table 99 priority 20122; ip route add 198.18.5.0/24 dev dummy0 table 75760
        nft 'table inet other { chain out { type filter hook output priority mangle; ip daddr 198.18.0.9 meta mark set 5; }; }'");
    until(10, || !network().contains("tentative"));
    let before = network();
    must(
        "mkdir -p -m700 /root/.ssh; ssh-keygen -q -t ed25519 -N '' -f /root/.ssh/id; cat /root/.ssh/id.pub > /root/.ssh/authorized_keys",
    );
    let mut session = ssh(FAR, DIRECT, "cat");
    let mut typed = session.stdin.take().unwrap();
    let mut echoed = BufReader::new(session.stdout.take().unwrap());
    let mut types = move |text: &str| {
        let mut line = String::new();
        writeln!(typed, "{text}").is_ok()
            && echoed.read_line(&mut line).is_ok()
            && line.trim() == text
    };
    r.check("SSH works before", types("one"), "");
    // Opened before, to an address that a name of the rules will lead to.
    let mut early = Line::open("203.0.113.70");
    r.check(
        "a direct connection works before",
        early.says() == format!("net {DIRECT}"),
        "",
    );
    must("ip netns exec isp nft delete table inet watch");

    let mut split = up(&[]);
    let connected = split.event(40, |line| both(&line["status"]));
    r.check("it connects both sites", connected, split.told());
    let status = split.status();
    let refused = status["refused"].to_string();
    let honest = refused.contains("app /usr/bin/firefox")
        && status["message"].to_string().contains("not followed");
    r.check("a rule by program is refused and said", honest, &refused);
    r.check("names are set", status["dns"] == "set", &status);

    // By address, by name, and both sites with the same addresses.
    let seen = seen_as("10.20.0.10", 80);
    r.check(
        "a network goes to its site",
        seen.as_deref() == Some("10.9.0.2"),
        ours(),
    );
    let ip = lookup("wiki.corp.example");
    r.check(
        "a name of a site is found, without IPv6",
        ip == "10.20.0.10",
        &ip,
    );
    let mut to_a = Line::open(&ip);
    let said = to_a.says();
    r.check("it leads to the first site", said == "a 10.9.0.2", &said);
    let ip = lookup("wiki.b.example");
    let mut to_b = Line::open("10.20.0.10");
    let said = to_b.says();
    r.check(
        "the same address leads to the second site by its name there",
        ip == "10.20.0.10" && said == "b 10.9.0.2",
        &said,
    );
    let said = to_a.says();
    r.check(
        "the connection to the first one stays there",
        said == "a 10.9.0.2",
        &said,
    );

    let said = by_name("app.corp.example");
    r.check(
        "a chain of aliases leads through the site",
        said == VIA_A,
        &said,
    );
    let said = early.says();
    r.check(
        "a direct connection to that address goes on",
        said == format!("net {DIRECT}"),
        &said,
    );
    drop(early);
    // From here on any packet to those addresses outside a tunnel is a leak.
    thread::sleep(Duration::from_secs(1));
    must(&format!("ip netns exec isp nft -f {T}/watch-isp.nft"));

    let mut old = Line::open(&lookup("moving.corp.example"));
    let said = old.says();
    r.check(
        "a name with a short time",
        said == format!("net {VIA_A}"),
        &said,
    );
    let hosts = fs::read_to_string(format!("{T}/hosts-a")).unwrap();
    fs::write(
        format!("{T}/hosts-a"),
        hosts.replace("1 203.0.113.71", "1 203.0.113.72"),
    )
    .unwrap();
    let moved = until(10, || lookup("moving.corp.example") == "203.0.113.72");
    let said = by_name("moving.corp.example");
    r.check(
        "its new address leads through the site",
        moved && said == VIA_A,
        &said,
    );
    let said = old.says();
    r.check(
        "a connection to the old one goes on",
        said == format!("net {VIA_A}"),
        &said,
    );

    let said = (by_name("one.example"), by_name("x.one.example"));
    r.check(
        "a whole name is not its ending",
        said == (VIA_A.into(), DIRECT.into()),
        format!("{said:?}"),
    );
    let said = by_name("www.public.corp.example");
    r.check("a bypass rule inside a rule", said == DIRECT, &said);
    let direct = seen_as(WEB, 80).as_deref() == Some(DIRECT)
        && seen_as(WEB6, 80).as_deref() == Some(DIRECT6);
    r.check("everything else goes out directly", direct, ours());
    let ip = lookup("other.example");
    r.check(
        "other names have their usual answers",
        ip == format!("{WEB6}\n{WEB}") || ip == format!("{WEB}\n{WEB6}"),
        &ip,
    );

    let many = lookup("big.corp.example").lines().count();
    r.check("a long answer comes whole", many == 40, many);

    // A DNS server that lies.
    let ip = lookup("extra.corp.example");
    r.check(
        "an address for another name is not taken",
        ip == "10.20.0.10" && seen_as(WEB, 80).as_deref() == Some(DIRECT),
        &ip,
    );
    for (name, wanted) in [
        ("self", ""),
        ("circle", ""),
        ("far", ""),
        ("guess", "10.20.0.10"),
    ] {
        let ip = lookup(&format!("{name}.corp.example"));
        r.check(&format!("a lie: {name}"), ip == wanted, &ip);
    }
    let leaked = leaks();
    r.check(
        "nothing goes where it does not belong",
        leaked.is_empty(),
        leaked,
    );

    // The fastest site.
    let on = |name: &str| Line::open(&lookup(name)).says();
    let mut kept = Line::open(&lookup("fast.example"));
    let first_site = kept.says();
    let now = &first_site[..1];
    let other = if now == "a" { "b" } else { "a" };
    must(&format!(
        "ip netns exec gw{now} nft insert rule inet nat pass ip daddr 203.0.113.60 drop"
    ));

    // New rules, while connections are open: a range with the other end of the SSH session in it, one
    // rule less, and a private resource.
    let links = "ip -o link | grep uur- | cut -d: -f1,2; ip netns exec gwa wg show wg0 endpoints; ip netns exec gwb wg show wg0 endpoints";
    let tunnels = out(links);
    let mut changed = splitting();
    changed["revision"] = "2".into();
    changed["tunnel"][2] = rule("ip_cidr", "203.0.113.16/28", "", &["v2"]);
    changed["tunnel"][4] = rule("ip_cidr", "2001:db8:80::/64", "", &["v2"]);
    let nas = json!([{"id": "r2", "name": "files", "vpn_ids": ["v2"]}, {"id": "r1", "name": "nas.internal", "display_name": "Files", "vpn_ids": ["v2"],
        "launch": {"scheme": "http", "port": 80}}]);
    publish(&mut mock, &changed, &nas, false);
    r.check("new rules arrive", renew_rules(&mut split), &split.last);
    let new = until(10, || seen_as("203.0.113.22", 80).as_deref() == Some(VIA_B));
    r.check("a new rule applies", new, ours());
    let held = seen_as(WEB6, 80).is_none();
    r.check("IPv6 that a rule names is held back", held, ours());
    r.check(
        "the SSH session from inside that range goes on",
        types("two"),
        "",
    );
    r.check(
        "a new SSH session starts",
        new_ssh(FAR, DIRECT) && new_ssh(WEB6, DIRECT6),
        "",
    );
    let said = [to_a.says(), to_b.says(), old.says(), kept.says()];
    r.check(
        "connections go on",
        said == [
            "a 10.9.0.2",
            "b 10.9.0.2",
            &format!("net {VIA_A}"),
            &first_site,
        ],
        format!("{said:?}"),
    );
    r.check(
        "the tunnels are the same ones",
        out(links) == tunnels,
        format!("{tunnels}\n{}", out(links)),
    );
    let said = on("nas.internal");
    r.check(
        "a private resource leads to its site",
        said == "b 10.9.0.2",
        &said,
    );
    let refused = split.status()["refused"].to_string();
    let honest = refused.contains("resource files") && lookup("files").is_empty();
    r.check("one without a dot is refused and said", honest, &refused);
    split.say("open nas.internal");
    split.event(5, |line| line.get("click").is_some());
    let click = split.last["click"].clone();
    r.check(
        "and opens",
        click == json!({"do": "open", "address": "http://nas.internal:80/"}),
        &click,
    );

    let slower = until(200, || {
        thread::sleep(Duration::from_secs(1));
        on("fast.example").starts_with(other)
    });
    r.check(
        "a site whose way is blocked is not the fastest any more",
        slower,
        split.status(),
    );
    let said = kept.says();
    r.check(
        "a connection stays where it began",
        said == first_site,
        &said,
    );

    // The resource and a rule end.
    changed["tunnel"].as_array_mut().unwrap().remove(1);
    publish(&mut mock, &changed, &json!([]), false);
    renew_rules(&mut split);
    let gone = until(10, || lookup("nas.internal").is_empty());
    split.say("open nas.internal");
    split.event(5, |line| line.get("click").is_some());
    r.check(
        "a resource that was taken back is gone",
        gone && split.last["click"].is_null(),
        &split.last,
    );
    let said = to_b.says();
    r.check(
        "a connection outlives the rule that led it",
        said == "b 10.9.0.2",
        &said,
    );
    let leaked = leaks().replace("nas.internal", "");
    r.check("nothing leaked meanwhile", leaked.trim().is_empty(), leaked);

    // Others clear everything away.
    must(
        "nft delete table inet uur_split; ip rule flush; ip rule add priority 32766 table main protocol kernel; ip rule add priority 32767 table default protocol kernel",
    );
    let back = until(8, || {
        sh("nft list table inet uur_split").0 && by_name("app.corp.example") == VIA_A
    });
    r.check("what somebody removes comes back", back, ours());
    // systemd-networkd removes everybody's rules when it starts.
    must(
        "systemctl restart systemd-networkd systemd-resolved; sleep 6
        ip rule add from 198.18.0.9 table 99 priority 20122",
    );
    let said = by_name("app.corp.example");
    r.check(
        "restarting systemd-networkd and systemd-resolved leaves it working",
        said == VIA_A,
        &said,
    );

    // A site goes away.
    must("ip -n gwa link set i0 down");
    // The gateway is asked on port 443 there and is silent, so the handshake decides.
    let noticed = until(260, || {
        thread::sleep(Duration::from_secs(5));
        split.status()["sites"][0]["phase"] == "reconnecting"
    });
    r.check("a dead site is noticed", noticed, split.told());
    let nothing = lookup("wiki.corp.example").is_empty() && seen_as("10.20.0.11", 80).is_none();
    r.check("its names and networks wait", nothing, "");
    let said = on("fast.example");
    r.check(
        "the other site takes what both may",
        said == "b 10.9.0.2",
        &said,
    );
    let leaked = leaks().replace("nas.internal", "");
    r.check(
        "nothing leaks while a site is away",
        leaked.trim().is_empty(),
        leaked,
    );
    must("ip -n gwa link set i0 up; ip -n gwa route add default via 198.51.100.1");
    let back = until(330, || by_name("app.corp.example") == VIA_A);
    r.check("the site comes back", back, split.told());

    r.check("the SSH session goes on", types("three"), "");
    r.check("disconnecting works", split.down(), "");
    let tidy = |r: &mut Results, when: &str| {
        let same = until(5, || network() == before);
        fs::write("/tmp/before", &before).unwrap();
        fs::write("/tmp/after", network()).unwrap();
        r.check(
            &format!("the machine is as it was after {when}"),
            same,
            out("diff /tmp/before /tmp/after"),
        );
    };
    tidy(r, "disconnecting");
    lookup("wiki.corp.example");
    r.check(
        "names are asked as before",
        asked_outside().contains("wiki.corp.example"),
        asked_outside(),
    );
    r.check("the SSH session goes on afterwards", types("four"), "");
    let _ = session.kill();
    let _ = session.wait();

    // Everything but the bypass rules.
    must(
        "ip netns exec isp nft flush ruleset; for n in gwa gwb; do ip netns exec $n nft delete table inet watch; done",
    );
    let mut everything = splitting();
    everything["type"] = "bypass".into();
    everything["bypass"]
        .as_array_mut()
        .unwrap()
        .push(rule("ip_cidr", "203.0.113.90/32", "", &[]));
    publish(&mut mock, &everything, &json!([]), false);
    thread::sleep(Duration::from_secs(10));
    refresh();
    let mut split = up(&[]);
    split.event(40, |line| both(&line["status"]));
    fs::write(
        format!("{T}/hosts-a"),
        hosts.clone() + "other.example a 60 203.0.113.80\n",
    )
    .unwrap();
    fs::copy(format!("{T}/hosts-a"), format!("{T}/hosts-b")).unwrap();
    let through = |seen: Option<String>| seen.is_some_and(|seen| seen == VIA_A || seen == VIA_B);
    r.check(
        "the other kind: everything goes through",
        until(10, || through(seen_as(WEB, 80))),
        split.told(),
    );
    r.check("IPv6 is held back", seen_as(WEB6, 80).is_none(), ours());
    r.check(
        "names too",
        lookup("hidden.other.example") == "10.20.0.10",
        out("resolvectl"),
    );
    let said = by_name("www.public.corp.example");
    r.check("except a name that is let out", said == DIRECT, &said);
    r.check(
        "and an address",
        seen_as(HUB, 80).as_deref() == Some(DIRECT),
        "",
    );
    r.check(
        "and the network next door",
        seen_as("192.0.2.1", 80).as_deref() == Some(DIRECT),
        "",
    );
    r.check(
        "SSH from outside is answered",
        new_ssh(FAR, DIRECT) && new_ssh(WEB6, DIRECT6),
        "",
    );
    // An answer that comes when nobody waits for it any more.
    let late = thread::spawn(|| lookup("slow.public.corp.example"));
    thread::sleep(Duration::from_millis(500));
    split.down();
    let _ = late.join();
    thread::sleep(Duration::from_secs(1));
    tidy(r, "everything");

    // Killed. What is left keeps traffic from leaking until it is cleaned up.
    fs::write(format!("{T}/hosts-a"), &hosts).unwrap();
    publish(&mut mock, &splitting(), &json!([]), false);
    refresh();
    let mut split = up(&[]);
    split.event(40, |line| both(&line["status"]));
    let asked = |name: &str| asked_outside().contains(name);
    split.kill();
    let held = lookup("late.corp.example").is_empty() && !asked("late.corp.example");
    r.check(
        "after kill -9 no name gets out",
        held && seen_as("10.20.0.10", 80).is_some(),
        asked_outside(),
    );
    r.check(
        "the clean-up of the unit works",
        sh("/opt/bin/split clean").0,
        "",
    );
    tidy(r, "kill -9 and the clean-up");
    let mut split = up(&[]);
    split.event(40, |line| both(&line["status"]));
    split.kill();
    let mut split = up(&[]);
    let again = split.event(40, |line| both(&line["status"]));
    r.check(
        "after kill -9 the next start works",
        again && by_name("app.corp.example") == VIA_A,
        split.told(),
    );
    split.down();
    tidy(r, "kill -9 and another start");

    // As many names as there can be.
    let mut many = splitting();
    let names = (0..960).map(|n| rule("domain", &format!("n{n}.many.example"), "suffix", &["v1"]));
    many["tunnel"].as_array_mut().unwrap().extend(names);
    publish(&mut mock, &many, &json!([]), false);
    refresh();
    let mut split = up(&[]);
    split.event(40, |line| both(&line["status"]));
    let known = out("resolvectl domain uur-split");
    lookup("x.n959.many.example");
    let status = split.status();
    let hidden = !asked("n959") && lookup("wiki.corp.example") == "10.20.0.10";
    let fine = known.contains("~many.example") && status["dns"] == "set" && hidden;
    r.check(
        "a thousand names do not get out",
        fine,
        format!("{known} {status}"),
    );
    split.down();
    publish(&mut mock, &splitting(), &json!([]), false);
    refresh();

    // Without what it needs.
    must("mv /usr/sbin/nft /usr/sbin/nft-away");
    let mut split = up(&[]);
    let told = split.phase(40, "off") && split.last["status"]["reason"] == "no_nftables";
    let _ = split.child.wait();
    must("mv /usr/sbin/nft-away /usr/sbin/nft");
    r.check("without nftables it says so and stops", told, &split.last);
    tidy(r, "that");
    must(
        "systemctl stop systemd-resolved; rm /etc/resolv.conf; echo nameserver 192.0.2.1 > /etc/resolv.conf",
    );
    let mut split = up(&[]);
    split.event(40, |line| both(&line["status"]));
    let status = split.status();
    let fine = status["dns"] == "no_resolved" && seen_as("10.20.0.10", 80).is_some();
    r.check(
        "without systemd-resolved networks work and it says what is missing",
        fine,
        &status,
    );
    split.down();
    must(
        "rm /etc/resolv.conf; ln -s /run/systemd/resolve/stub-resolv.conf /etc/resolv.conf; systemctl restart systemd-resolved",
    );

    // The machine's own service, for the restart.
    fs::write("/etc/systemd/system/split-test.service", format!(
        "[Unit]\nAfter=network.target\n[Service]\nExecStart=/opt/bin/split --root {ACCOUNTS} --mock {T}/servers.json up --unattended\n\
         ExecStopPost=/opt/bin/split clean\nStandardOutput=append:{T}/service\nStandardError=append:{T}/service\n[Install]\nWantedBy=multi-user.target\n"
    )).unwrap();
    must("systemctl daemon-reload; systemctl enable --now split-test");
    let connected = until(40, || seen_as("10.20.0.10", 80).is_some());
    r.check(
        "as a service it connects",
        connected,
        out(&format!("cat {T}/service")),
    );
    must("systemctl kill -s KILL split-test");
    until(10, || out("systemctl is-active split-test") == "failed");
    tidy(r, "kill -9 of the service");
    must("systemctl reset-failed split-test; systemctl start split-test");
    until(40, || seen_as("10.20.0.10", 80).is_some());
}

/// Nobody has signed in to this machine, and at first it has no network either.
fn second(r: &mut Results) {
    let held = out("ip rule | grep 'proto 117'; nft list tables | grep uur");
    r.check(
        "nothing of the last run is left after a restart",
        held.is_empty(),
        &held,
    );
    make_networks();
    make_servers();
    must("systemctl restart systemd-networkd");
    let connected = until(90, || by_name("app.corp.example") == VIA_A);
    r.check(
        "it connects by itself, with nobody signed in",
        connected,
        out(&format!("tail -5 {T}/service")),
    );
    must("systemctl stop split-test");
    r.check(
        "stopping the service removes everything",
        ours().is_empty(),
        ours(),
    );

    // MFA: one sign-in for both sites.
    let _ = fs::remove_dir_all(ACCOUNTS);
    let mut mock = start_mock();
    must(&format!(
        "cd {KEYS}; for n in a b; do ip netns exec gw$n wg set wg0 peer $(cat client-$n.pub) preshared-key psk; done"
    ));
    publish(&mut mock, &splitting(), &json!([]), true);
    mock.say(&format!(
        r#"vpn {{"seconds": 130, "preshared_key": "{}"}}"#,
        key("psk")
    ));
    until(10, || seen_as(HUB, 80).is_some());
    sign_in();
    must("systemctl start split-test; sleep 4");
    let said = fs::read_to_string(format!("{T}/service")).unwrap();
    let plain = said.lines().last().unwrap_or_default();
    r.check(
        "with MFA it says that it cannot run unattended",
        plain.contains("cannot run unattended"),
        plain,
    );
    let mut split = up(&[]);
    r.check(
        "with a person it asks for a sign-in",
        split.event(20, |line| line["event"] == "sign_in"),
        &split.last,
    );
    let link = mock.say("vpn-link");
    split.say(&link);
    let mut asked_again = false;
    let connected = split.event(60, |line| {
        asked_again |= line["event"] == "sign_in";
        both(&line["status"])
    });
    r.check(
        "one sign-in connects both sites",
        connected && !asked_again,
        split.told(),
    );
    let warned = split.event(90, |line| line["event"] == "session_ends_soon");
    r.check("it warns before the session ends", warned, &split.last);
    split.say("renew");
    split.event(20, |line| line["event"] == "sign_in");
    mock.say(r#"vpn {"seconds": 200}"#);
    let link = mock.say("vpn-link");
    split.say(&link);
    let end = split.status()["session_ends_at"]
        .as_i64()
        .unwrap_or_default();
    thread::sleep(Duration::from_secs(75));
    let status = split.status();
    r.check(
        "a renewed session goes on at both sites",
        both(&status) && end > 0,
        &status,
    );
    let ended = split.phase(200, "off") && split.last["status"]["reason"] == "session_ended";
    r.check("and everything ends with it", ended, &split.last);
    let _ = split.child.wait();
    r.check("nothing is left after that", ours().is_empty(), ours());
}
