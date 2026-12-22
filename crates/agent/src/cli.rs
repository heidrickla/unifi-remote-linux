//! The commands a person types. All of them talk to the running service.

use crate::{
    control::{Answer, Request},
    service::{Connection, Status, now},
    store::SourceChoice,
    words,
};
use connect::ask::secret;
pub use connect::ask::{choice, line, yes};
use proto::{Secret, strict};
use source::View;
use std::{
    io::{self, BufRead, BufReader, IsTerminal, Write},
    os::unix::net::UnixStream,
    path::Path,
};

const UNIT: &str = "unifi-remote-agent.service";

pub struct Client {
    from: BufReader<UnixStream>,
}

impl Client {
    pub fn connect(path: &Path) -> Result<Self, String> {
        let stream = UnixStream::connect(path).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
                format!("The service is not running. Start it with: sudo systemctl start {UNIT}")
            }
            _ => format!(
                "The service cannot be reached at {}: {error}.",
                path.display()
            ),
        })?;
        Ok(Self {
            from: BufReader::new(stream),
        })
    }

    pub fn ask(&mut self, request: &Request) -> Result<Answer, String> {
        let mut line = serde_json::to_string(request).map_err(|error| error.to_string())?;
        line.push('\n');
        let mut to = self.from.get_ref();
        to.write_all(line.as_bytes())
            .map_err(|error| format!("The service stopped listening: {error}."))?;
        self.answer()
    }

    /// The next status after a `Watch` or `Status`.
    pub fn answer(&mut self) -> Result<Answer, String> {
        let mut line = String::new();
        match self.from.read_line(&mut line) {
            Ok(n) if n > 0 => strict::parse(&line).map_err(|error| error.to_string()),
            Ok(_) => Err("The service ended the conversation.".into()),
            Err(error) => Err(format!("The service stopped answering: {error}.")),
        }
    }

    /// Asks for something that must succeed.
    pub fn have(&mut self, request: &Request) -> Result<Answer, String> {
        let answer = self.ask(request)?;
        if answer.ok {
            return Ok(answer);
        }
        Err(answer
            .message
            .unwrap_or_else(|| "The service refused.".into()))
    }

    pub fn status(&mut self) -> Result<Status, String> {
        let answer = self.have(&Request::Status)?;
        answer
            .status
            .ok_or_else(|| "The service gave no status.".into())
    }
}

pub fn simple(client: &mut Client, request: &Request, done: &str) -> Result<(), String> {
    client.have(request)?;
    println!("{done}");
    Ok(())
}

pub fn status(client: &mut Client, follow: bool, json: bool) -> Result<(), String> {
    let mut answer = client.have(if follow {
        &Request::Watch
    } else {
        &Request::Status
    })?;
    loop {
        let status = answer.status.ok_or("The service gave no status.")?;
        if json {
            let text = serde_json::to_string(&status).map_err(|error| error.to_string())?;
            println!("{text}");
        } else {
            println!("{}", describe(&status));
        }
        if !follow {
            return Ok(());
        }
        answer = client.answer()?;
    }
}

pub fn describe(status: &Status) -> String {
    let mut lines = vec![match status.connection {
        Connection::Unpaired => "Not paired. Run: sudo unifi-remote setup".to_owned(),
        Connection::Connecting => "Paired, connecting to UniFi.".into(),
        Connection::Online => "Paired and connected to UniFi.".into(),
        Connection::Offline => "Paired, but not connected to UniFi.".into(),
    }];
    lines.extend(status.problem.clone());
    lines.push(match &status.session {
        Some(session) => format!(
            "{} is connected{} and sees the {}, for {} minutes now.",
            session.viewer,
            session
                .address
                .as_ref()
                .map(|address| format!(" from {address}"))
                .unwrap_or_default(),
            session.source,
            now().saturating_sub(session.since) / 60
        ),
        None => "Nobody is connected.".into(),
    });
    if status.settings.closed {
        lines.push("Closed: nobody can connect until you run: unifi-remote open".into());
    } else if let Some(until) = status.stopped_until {
        lines.push(format!(
            "Stopped: nobody can connect for another {} seconds.",
            until.saturating_sub(now())
        ));
    }
    let password = if status.password { "on" } else { "off" };
    lines.push(format!("Connection password: {password}."));
    lines.push(format!("Shows: {}.", source_words(status.settings.source)));
    if status.settings.source != SourceChoice::Console {
        lines.push(format!(
            "The desktop starts with {}.",
            monitor_words(&status.settings.monitor)
        ));
    }
    lines.push(format!(
        "Viewers: {}.",
        mode_words(status.settings.view_only)
    ));
    if let Some(most) = status.settings.max_bitrate {
        lines.push(format!("Video: at most {} Mb/s.", f64::from(most) / 1e6));
    }
    lines.join("\n")
}

pub fn source_words(source: SourceChoice) -> &'static str {
    match source {
        SourceChoice::Auto => {
            "the desktop when someone is signed in to it, a text console otherwise"
        }
        SourceChoice::Desktop => "the desktop",
        SourceChoice::Console => "a text console",
    }
}

pub fn monitor_words(monitor: &View) -> String {
    match monitor {
        View::Primary => "the main monitor".into(),
        View::All => "all monitors in one picture".into(),
        View::Monitor(connector) => format!("the monitor on {connector}"),
    }
}

pub fn mode_words(view_only: bool) -> &'static str {
    if view_only {
        "only watch"
    } else {
        "control this computer"
    }
}

/// Without a code it is read from the terminal or from standard input.
pub fn pair(client: &mut Client, code: Option<String>) -> Result<(), String> {
    let code = match code {
        Some(code) => code,
        None if io::stdin().is_terminal() => line("Setup code: ")?,
        None => line("")?,
    };
    let answer = client.ask(&Request::Pair {
        code: Some(Secret(code)),
    })?;
    if answer.error.as_deref() == Some("passwordRequired") {
        println!("{}", words::PASSWORD_ASKED);
        choose_password(client)?;
        return simple(
            client,
            &Request::Pair { code: None },
            "This computer is paired.",
        );
    }
    if answer.ok {
        println!("This computer is paired.");
        return Ok(());
    }
    Err(answer.message.unwrap_or_else(|| "Pairing failed.".into()))
}

/// Asks for a new password, twice in a terminal.
pub fn new_password() -> Result<String, String> {
    if io::stdin().is_terminal() {
        println!("{}", words::PASSWORD_RULE);
    }
    let password = secret("New connection password: ")?;
    if io::stdin().is_terminal() && secret("The same again: ")? != password {
        return Err(format!("{} Nothing was changed.", words::PASSWORDS_DIFFER));
    }
    Ok(password)
}

pub fn set_password(client: &mut Client) -> Result<(), String> {
    let password = new_password()?;
    let answer = client.have(&Request::PasswordSet {
        password: Secret(password),
    })?;
    println!("{}", words::PASSWORD_ON);
    if let Some(key) = &answer.access_key {
        println!("{}", words::KEY_TOO);
        println!();
        println!("    {}", key.0);
    }
    Ok(())
}

pub fn generate_password(client: &mut Client) -> Result<(), String> {
    let answer = client.have(&Request::PasswordGenerate)?;
    show_key(&answer)
}

fn show_key(answer: &Answer) -> Result<(), String> {
    let key = answer
        .access_key
        .as_ref()
        .ok_or("The service gave no key.")?;
    println!("{}", words::KEY_ON);
    println!();
    println!("    {}", key.0);
    println!();
    println!("{}", words::KEY_ONCE);
    Ok(())
}

/// Whether the person wants to type a password instead of having one made.
pub fn types_own() -> Result<bool, String> {
    for (i, text) in words::PASSWORDS.iter().enumerate() {
        println!("  {}  {text}", i + 1);
    }
    Ok(choice("Your choice", 2, 1)? == 2)
}

pub fn choose_password(client: &mut Client) -> Result<(), String> {
    if !types_own()? {
        return generate_password(client);
    }
    loop {
        match set_password(client) {
            Err(problem) if io::stdin().is_terminal() => println!("{problem}"),
            done => return done,
        }
    }
}

/// The service needs a moment to make its socket after it is started, and a small computer with a
/// slow disk needs several seconds.
pub fn connect_patiently(path: &Path) -> Result<Client, String> {
    for _ in 0..200 {
        if let Ok(client) = Client::connect(path) {
            return Ok(client);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Client::connect(path)
}
