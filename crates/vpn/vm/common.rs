//! What the virtual machine tests of the VPN and of the split VPN share.

use serde_json::Value;
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{Receiver, channel},
    thread,
    time::{Duration, Instant},
};

pub const T: &str = "/var/lib/vm-test";
pub const ACCOUNTS: &str = "/var/lib/vm-test/accounts";
pub const HUB: &str = "203.0.113.90";
pub const WEB: &str = "203.0.113.80";
pub const KEYS: &str = "/var/lib/vm-test/wg";

/// Tells whoever connects which address they come from.
pub fn serve_web(port: u16) {
    let listener = TcpListener::bind(("::", port)).unwrap();
    for mut stream in listener.incoming().flatten() {
        let from = stream
            .peer_addr()
            .map(|a| a.ip().to_canonical().to_string());
        let _ = stream.write_all(from.unwrap_or_default().as_bytes());
    }
}

/// The invented hub listens on the loopback only.
pub fn serve_hub(to: String) {
    for client in TcpListener::bind((HUB, 443)).unwrap().incoming().flatten() {
        let Ok(server) = TcpStream::connect(&to) else {
            continue;
        };
        let pairs = [
            (client.try_clone().unwrap(), server.try_clone().unwrap()),
            (server, client),
        ];
        for (mut from, mut into) in pairs {
            thread::spawn(move || {
                let _ = io::copy(&mut from, &mut into);
                let _ = into.shutdown(Shutdown::Write);
            });
        }
    }
}

// ---- Helpers ----

pub fn sh(script: &str) -> (bool, String) {
    let script = format!("{{ {script}\n}} 2>&1");
    let out = Command::new("sh").args(["-c", &script]).output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).trim().to_owned(),
    )
}

pub fn out(script: &str) -> String {
    sh(script).1
}

pub fn must(script: &str) {
    let (fine, said) = sh(script);
    assert!(fine, "{script}\n{said}");
}

pub fn start(space: &str, args: &[&str]) {
    let me = env::current_exe().unwrap();
    let mut command = Command::new("ip");
    command.args(["netns", "exec", space]).arg(me).args(args);
    command.stdin(Stdio::null());
    thread::spawn(move || command.status());
}

pub fn until(limit: u64, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(limit);
    while !done() {
        if Instant::now() > end {
            return false;
        }
        thread::sleep(Duration::from_millis(100));
    }
    true
}

/// What the server at that address sees as ours, `None` when it cannot be reached.
pub fn seen_as(address: &str, port: u16) -> Option<String> {
    let address = (address.parse::<std::net::IpAddr>().unwrap(), port).into();
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    let mut said = String::new();
    stream.read_to_string(&mut said).ok()?;
    Some(said)
}

pub struct Results {
    pub failed: usize,
    pub start: Instant,
}

impl Results {
    pub fn check(&mut self, what: &str, fine: bool, detail: impl std::fmt::Display) {
        let at = self.start.elapsed().as_secs();
        if fine {
            println!("ok   {what} ({at} s)");
        } else {
            self.failed += 1;
            println!("FAIL {what} ({at} s)");
            for line in detail.to_string().lines() {
                println!("     {line}");
            }
        }
    }
}

/// A test program with a VPN in it, which takes commands and says what happens as JSON.
pub struct Program {
    pub child: Child,
    pub input: ChildStdin,
    pub lines: Receiver<Value>,
    pub last: Value,
    pub since: Instant,
    /// What it said, for a look after a failure.
    pub log: Vec<String>,
}

impl Program {
    pub fn up(program: &str, more: &[&str]) -> Self {
        let mut command = Command::new(format!("/opt/bin/{program}"));
        command.args(["--root", ACCOUNTS, "--mock", &format!("{T}/servers.json")]);
        command
            .args(["up"])
            .args(more)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn().unwrap();
        let (send, lines) = channel();
        let output = BufReader::new(child.stdout.take().unwrap());
        thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                let _ = send.send(serde_json::from_str(&line).unwrap_or(Value::Null));
            }
        });
        Self {
            input: child.stdin.take().unwrap(),
            child,
            lines,
            last: Value::Null,
            since: Instant::now(),
            log: Vec::new(),
        }
    }

    pub fn say(&mut self, line: &str) {
        let _ = writeln!(self.input, "{line}");
    }

    /// Waits for an event that has this in it.
    pub fn event(&mut self, limit: u64, mut wanted: impl FnMut(&Value) -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(limit);
        while let Ok(line) = self
            .lines
            .recv_timeout(end.saturating_duration_since(Instant::now()))
        {
            self.last = line;
            let (at, status) = (self.since.elapsed().as_secs(), &self.last["status"]);
            let line = format!(
                "{at} s: {} {} {}",
                status["phase"], status["reason"], status["server"]
            );
            self.log.push(line);
            if wanted(&self.last) {
                return true;
            }
        }
        false
    }

    pub fn phase(&mut self, limit: u64, phase: &str) -> bool {
        self.event(limit, |line| line["status"]["phase"] == phase)
    }

    pub fn status(&mut self) -> Value {
        self.say("status");
        self.event(20, |line| line["phase"].is_string());
        self.last.clone()
    }

    pub fn told(&mut self) -> String {
        format!("{}\n{}", self.status(), self.log.join("\n"))
    }

    pub fn down(mut self) -> bool {
        self.say("down");
        self.phase(20, "off") && self.child.wait().is_ok_and(|code| code.success())
    }

    pub fn kill(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}

pub struct Mock {
    pub child: Child,
    pub input: ChildStdin,
    pub output: BufReader<std::process::ChildStdout>,
}

impl Mock {
    pub fn say(&mut self, line: &str) -> String {
        writeln!(self.input, "{line}").unwrap();
        let mut answer = String::new();
        self.output.read_line(&mut answer).unwrap();
        answer.trim().to_owned()
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Starts the invented servers in the network of the provider. Gives the lines that lead their names
/// to one address there.
pub fn start_console() -> (Mock, String) {
    let mut child = Command::new("ip")
        .args(["netns", "exec", "isp", "/opt/bin/mock-console", T])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut mock = Mock {
        input: child.stdin.take().unwrap(),
        output: BufReader::new(child.stdout.take().unwrap()),
        child,
    };
    mock.output.read_line(&mut String::new()).unwrap();
    let path = format!("{T}/servers.json");
    let mut servers: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let hosts = servers["hosts"].as_object_mut().unwrap();
    let mut names = String::new();
    let mut real = String::new();
    for (name, address) in hosts {
        if let Some(name) = name
            .strip_suffix(":443")
            .filter(|n| n.parse::<std::net::IpAddr>().is_err())
        {
            real = address.as_str().unwrap().to_owned();
            names += &format!("{name} {HUB}\n");
            *address = format!("{HUB}:443").into();
        }
    }
    fs::write(&path, servers.to_string()).unwrap();
    start("isp", &["hub", &real]);
    (mock, names)
}

/// Signs this machine's own account in.
pub fn sign_in() {
    let login = out(&format!(
        "sed 's/.*\"organization\":\"\\(identity[^\"]*\\)\".*/\\1/' {T}/servers.json | /opt/bin/account --machine --root {ACCOUNTS} --mock {T}/servers.json login -"
    ));
    assert!(login.contains("signed in"), "{login}");
}

/// A WireGuard key that a test made.
pub fn key(name: &str) -> String {
    let text = fs::read_to_string(format!("{KEYS}/{name}")).unwrap();
    text.trim().to_owned()
}

/// Fetches the credential again.
pub fn refresh() {
    let account = format!("/opt/bin/account --machine --root {ACCOUNTS} --mock {T}/servers.json");
    let site = "sed -n 's/.*\"site\": \"\\(.*\\)\".*/\\1/p' | head -1";
    let command = format!("{account} refresh $({account} status 2>/dev/null | {site})");
    let mut said = String::new();
    let done = until(30, || {
        said = out(&command);
        said.contains("Updated")
    });
    assert!(done, "{said}");
}

/// Runs the test before the restart and the one after it, and starts the machine again or ends it.
pub fn run_twice(first: impl FnOnce(&mut Results), second: impl FnOnce(&mut Results)) {
    let mut results = Results {
        failed: 0,
        start: Instant::now(),
    };
    let again = Path::new(&format!("{T}/restarted")).exists();
    let run = std::panic::AssertUnwindSafe(|| {
        if again {
            println!("== after the restart");
            second(&mut results);
        } else {
            println!("== first start");
            first(&mut results);
        }
    });
    let finished = std::panic::catch_unwind(run).is_ok();
    if again && finished && results.failed == 0 && !Path::new(&format!("{T}/failed")).exists() {
        println!("ALL OK");
    }
    if !finished || results.failed > 0 {
        println!("== {} failed, finished: {finished}", results.failed);
        fs::write(format!("{T}/failed"), "").unwrap();
    }
    if again || !finished || results.failed > 0 {
        out("sync; systemctl --no-block poweroff");
    } else {
        fs::write(format!("{T}/restarted"), "").unwrap();
        out("sync; systemctl --no-block reboot");
    }
}
