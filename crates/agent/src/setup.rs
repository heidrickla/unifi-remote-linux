//! `unifi-remote setup`: asks, shows everything it will change, and changes nothing before the
//! person agrees. With `--answers` the answers come from a file and nobody is asked.

mod sharing;

use crate::{
    cli::{self, Client},
    control::Request,
    service::{Connection, Status},
    store::{SourceChoice, Store},
    words,
};
use nix::unistd::Uid;
use proto::{Secret, setup::setup_code};
use sharing::Sharing;
use source::View;
use std::{
    fmt, fs,
    io::{IsTerminal, Read, Write, stdin},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Command,
};

pub const STATE_DIR: &str = "/var/lib/unifi-remote-agent";
const UNIT: &str = "unifi-remote-agent.service";

#[derive(clap::Args)]
pub struct Options {
    /// Take the answers from this file and ask nothing. The setup code comes from standard input,
    /// or from a file that only root can read
    #[arg(long, value_name = "FILE")]
    answers: Option<PathBuf>,
    /// Show what would change and stop
    #[arg(long)]
    dry_run: bool,
}

/// How the computer is set up now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Current {
    pub running: bool,
    pub paired: bool,
    pub password: bool,
    pub source: SourceChoice,
    pub monitor: View,
    pub view_only: bool,
    /// Whether systemd starts the service with the computer. `None` without systemd.
    pub at_boot: Option<bool>,
}

impl Current {
    pub fn of(status: &Status, at_boot: Option<bool>) -> Self {
        Self {
            running: true,
            paired: status.connection != Connection::Unpaired,
            password: status.password,
            source: status.settings.source,
            monitor: status.settings.monitor.clone(),
            view_only: status.settings.view_only,
            at_boot,
        }
    }
}

#[derive(Debug)]
pub enum Password {
    Keep,
    Remove,
    /// The key goes to a new file that only root can read, or to the terminal.
    Generate(Option<PathBuf>),
    Own(Secret),
}

/// How it should be.
#[derive(Debug)]
pub struct Wanted {
    /// Pairs, after forgetting the pairing there is. A code of `None` goes on with the one that
    /// waits for a password.
    pub pair: Option<Option<Secret>>,
    pub source: SourceChoice,
    pub monitor: View,
    pub view_only: bool,
    pub password: Password,
    pub at_boot: bool,
    /// `None` leaves it as it is.
    pub sharing: Option<Sharing>,
}

#[derive(Debug)]
pub enum Step {
    Start,
    Source(SourceChoice),
    Monitor(View),
    ViewOnly(bool),
    RemovePassword,
    GeneratePassword(Option<PathBuf>),
    Unpair,
    Pair(Option<Secret>),
    OwnPassword(Secret),
    AtBoot(bool),
    Sharing(Sharing),
}

impl Step {
    /// What to ask the service for, where that is all there is to a step.
    pub fn request(&self) -> Option<Request> {
        Some(match self {
            Self::Source(source) => Request::Source { source: *source },
            Self::Monitor(monitor) => Request::Monitor {
                monitor: monitor.clone(),
            },
            Self::ViewOnly(on) => Request::ViewOnly { on: *on },
            Self::RemovePassword => Request::PasswordRemove,
            Self::Unpair => Request::Unpair,
            _ => return None,
        })
    }
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Start => write!(f, "Start the service ({UNIT})."),
            Self::Source(source) => {
                write!(f, "A viewer sees {}.", cli::source_words(*source))
            }
            Self::Monitor(monitor) => write!(
                f,
                "A desktop session starts with {}.",
                cli::monitor_words(monitor)
            ),
            Self::ViewOnly(on) => write!(f, "Viewers {}.", cli::mode_words(*on)),
            Self::RemovePassword => f.write_str("Turn the connection password off."),
            Self::GeneratePassword(None) => {
                f.write_str("Make a connection password and show it here, once.")
            }
            Self::GeneratePassword(Some(file)) => {
                write!(
                    f,
                    "Make a connection password and put it in {}, readable by root only.",
                    file.display()
                )
            }
            Self::Unpair => f.write_str("Forget the pairing there is now."),
            Self::Pair(_) => write!(
                f,
                "Pair this computer with UniFi. What UniFi gives it is kept in {STATE_DIR}, readable by root only."
            ),
            Self::OwnPassword(_) => {
                f.write_str("Turn the connection password on, with the one you gave.")
            }
            Self::AtBoot(true) => f.write_str("Start the service whenever this computer starts."),
            Self::AtBoot(false) => {
                f.write_str("Do not start the service when this computer starts.")
            }
            Self::Sharing(sharing) => sharing.fmt(f),
        }
    }
}

/// What has to change, in order. What a viewer may do is settled before one can come, except that a
/// password of one's own can only be set once UniFi has named the computer.
pub fn plan(current: &Current, wanted: Wanted) -> Vec<Step> {
    let mut steps = Vec::new();
    if !current.running {
        steps.push(Step::Start);
    }
    if wanted.source != current.source {
        steps.push(Step::Source(wanted.source));
    }
    if wanted.monitor != current.monitor {
        steps.push(Step::Monitor(wanted.monitor));
    }
    if wanted.view_only != current.view_only {
        steps.push(Step::ViewOnly(wanted.view_only));
    }
    let mut own = None;
    match wanted.password {
        Password::Keep => {}
        Password::Remove if !current.password => {}
        Password::Remove => steps.push(Step::RemovePassword),
        Password::Generate(file) => steps.push(Step::GeneratePassword(file)),
        Password::Own(password) => own = Some(password),
    }
    if let Some(code) = wanted.pair {
        if current.paired {
            steps.push(Step::Unpair);
        }
        steps.push(Step::Pair(code));
    }
    steps.extend(own.map(Step::OwnPassword));
    if current.at_boot.is_some_and(|now| now != wanted.at_boot) {
        steps.push(Step::AtBoot(wanted.at_boot));
    }
    steps.extend(wanted.sharing.map(Step::Sharing));
    steps
}

pub fn run(options: &Options, control: &Path) -> Result<(), String> {
    let systemd = Path::new("/run/systemd/system").is_dir();
    if systemd && !Uid::effective().is_root() {
        return Err("Setup changes this computer. Run it with: sudo unifi-remote setup".into());
    }
    let current = look(control, systemd)?;
    let wanted = match &options.answers {
        Some(file) => {
            let text = fs::read_to_string(file)
                .map_err(|error| format!("{} cannot be read: {error}.", file.display()))?;
            Answers::parse(&text)?.wanted(&current)?
        }
        None => ask(&current)?,
    };
    let steps = plan(&current, wanted);
    println!();
    if steps.is_empty() {
        println!("Everything is as you want it. Nothing was changed.");
        return Ok(());
    }
    println!("This will be done:");
    for step in &steps {
        println!("  - {step}");
    }
    println!();
    if options.dry_run {
        println!("Nothing was changed.");
        return Ok(());
    }
    if options.answers.is_none() && !cli::yes("Go ahead?", true)? {
        println!("Nothing was changed.");
        return Ok(());
    }
    let mut waiting = false;
    let done = carry_out(steps, control, options.answers.is_none(), &mut waiting);
    if done.is_err() && !current.running && !waiting && systemd {
        withdraw(control);
    }
    done?;
    println!();
    println!("Done. This is how things are:");
    println!("{}", cli::describe(&Client::connect(control)?.status()?));
    println!();
    println!("Look again at any time with: unifi-remote status");
    Ok(())
}

fn look(control: &Path, systemd: bool) -> Result<Current, String> {
    let at_boot = systemd.then(starts_at_boot);
    if let Ok(mut client) = Client::connect(control) {
        return Ok(Current::of(&client.status()?, at_boot));
    }
    if !systemd {
        return Err("The service is not running, and there is no systemd to start it.".into());
    }
    let unreadable = |error| format!("The settings in {STATE_DIR} cannot be read: {error}.");
    // Looking must not make the folder.
    if !Path::new(STATE_DIR).exists() {
        return Ok(Current {
            at_boot,
            ..Current::default()
        });
    }
    let store = Store::open(Path::new(STATE_DIR)).map_err(unreadable)?;
    let settings = store.settings().map_err(unreadable)?;
    Ok(Current {
        running: false,
        paired: store.pairing().map_err(unreadable)?.is_some(),
        password: store.password().map_err(unreadable)?.is_some(),
        source: settings.source,
        monitor: settings.monitor,
        view_only: settings.view_only,
        at_boot,
    })
}

pub fn starts_at_boot() -> bool {
    let asked = Command::new("systemctl")
        .args(["--quiet", "is-enabled", UNIT])
        .status();
    asked.is_ok_and(|status| status.success())
}

/// For the settings window, which cannot do this itself: polkit let it run this as root.
pub fn switch(start: bool, at_boot: Option<bool>) -> Result<(), String> {
    if start {
        systemctl(&["start", UNIT])?;
    }
    at_boot.map_or(Ok(()), set_at_boot)
}

fn set_at_boot(on: bool) -> Result<(), String> {
    systemctl(&[if on { "enable" } else { "disable" }, UNIT])
}

/// Stops the service that a failed setup started, unless it has something to do.
fn withdraw(control: &Path) {
    let paired = Client::connect(control)
        .and_then(|mut client| client.status())
        .is_ok_and(|status| status.connection != Connection::Unpaired);
    if !paired && systemctl(&["stop", UNIT]).is_ok() {
        println!("The service was stopped again.");
    }
}

/// `waiting` becomes true when the code is used up and the service keeps what it got for it, until
/// setup comes back with a connection password.
fn carry_out(
    steps: Vec<Step>,
    control: &Path,
    interactive: bool,
    waiting: &mut bool,
) -> Result<(), String> {
    let mut steps = steps.into_iter().peekable();
    if steps.next_if(|step| matches!(step, Step::Start)).is_some() {
        systemctl(&["start", UNIT])?;
    }
    let client = &mut cli::connect_patiently(control)?;
    while let Some(step) = steps.next() {
        if let Some(request) = step.request() {
            client.have(&request)?;
            continue;
        }
        match step {
            Step::GeneratePassword(None) => cli::generate_password(client)?,
            Step::GeneratePassword(Some(file)) => generate_into(client, &file)?,
            Step::Pair(code) => {
                let own = steps.next_if(|step| matches!(step, Step::OwnPassword(_)));
                pair(client, code, own, interactive, waiting)?;
            }
            Step::OwnPassword(password) => set_own(client, password)?,
            Step::AtBoot(on) => set_at_boot(on)?,
            Step::Sharing(sharing) => sharing.carry_out()?,
            // The first step, or only a request.
            _ => {}
        }
    }
    Ok(())
}

fn pair(
    client: &mut Client,
    mut code: Option<Secret>,
    own: Option<Step>,
    interactive: bool,
    waiting: &mut bool,
) -> Result<(), String> {
    loop {
        let answer = client.ask(&Request::Pair { code: code.take() })?;
        let problem = answer
            .message
            .unwrap_or_else(|| "Pairing failed.".to_owned());
        match answer.error.as_deref() {
            None if answer.ok => {
                println!("This computer is paired.");
                break;
            }
            Some("passwordRequired") => {
                match own {
                    Some(Step::OwnPassword(password)) => set_own(client, password)?,
                    _ if interactive => {
                        println!("{}", words::PASSWORD_ASKED);
                        cli::choose_password(client)?;
                    }
                    _ => {
                        *waiting = true;
                        return Err(format!(
                            "{problem}\nThe code is used up, but the service keeps the pairing open for 14 minutes. Run setup again with a password and \"resume-pairing = yes\" in the answers."
                        ));
                    }
                }
                client.have(&Request::Pair { code: None })?;
                println!("This computer is paired.");
                return Ok(());
            }
            _ if interactive && stdin().is_terminal() => {
                println!("{problem}\n");
                code = Some(ask_code()?);
            }
            _ => return Err(problem),
        }
    }
    match own {
        Some(Step::OwnPassword(password)) => set_own(client, password),
        _ => Ok(()),
    }
}

fn set_own(client: &mut Client, password: Secret) -> Result<(), String> {
    client.have(&Request::PasswordSet { password })?;
    println!("{}", words::PASSWORD_ON);
    Ok(())
}

fn generate_into(client: &mut Client, path: &Path) -> Result<(), String> {
    let problem = |error| format!("{} cannot be written: {error}.", path.display());
    // Made before the password, so that a password nobody can read is never set.
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(problem)?;
    let written = client.have(&Request::PasswordGenerate).and_then(|answer| {
        let key = answer.access_key.ok_or("The service gave no key.")?;
        writeln!(file, "{}", key.0).map_err(problem)
    });
    if written.is_err() {
        let _ = fs::remove_file(path);
    } else {
        println!(
            "The connection password is on. It is in {}.",
            path.display()
        );
    }
    written
}

fn systemctl(arguments: &[&str]) -> Result<(), String> {
    let status = Command::new("systemctl")
        .arg("--quiet")
        .args(arguments)
        .status();
    match status {
        Ok(status) if status.success() => Ok(()),
        Ok(_) => Err(format!(
            "\"systemctl {}\" did not work.",
            arguments.join(" ")
        )),
        Err(error) => Err(format!("systemctl cannot be run: {error}.")),
    }
}

fn ask(current: &Current) -> Result<Wanted, String> {
    println!("This sets up UniFi Remote Desktop on this computer.");
    println!("{}", words::PURPOSE);
    println!("Nothing is changed until you have seen all of it and said yes.");
    println!();
    let mut wanted = Wanted {
        pair: None,
        source: current.source,
        monitor: current.monitor.clone(),
        view_only: current.view_only,
        password: Password::Keep,
        at_boot: current.at_boot.unwrap_or(false),
        sharing: None,
    };
    if current.paired {
        change_one(current, &mut wanted)?;
        return Ok(wanted);
    }
    let steps = if Sharing::is_for_here() { 6 } else { 5 };
    println!("Step 1 of {steps}: pair");
    wanted.pair = Some(Some(ask_code()?));
    println!();
    println!("Step 2 of {steps}: what a viewer sees");
    wanted.source = ask_source(current.source)?;
    if wanted.source != SourceChoice::Console {
        println!();
        println!("With several monitors, a session starts with:");
        wanted.monitor = ask_monitor(&current.monitor)?;
    }
    println!();
    println!("Step 3 of {steps}: what a viewer can do");
    wanted.view_only = ask_mode(current.view_only)?;
    println!();
    println!("Step 4 of {steps}: connection password");
    if current.password {
        println!("A connection password is set. It stays.");
    } else {
        println!("{}", words::PASSWORD_WHY);
        if cli::yes("Do you want one?", false)? {
            wanted.password = ask_password()?;
        }
    }
    println!();
    println!("Step 5 of {steps}: starting");
    if current.at_boot.is_some() {
        wanted.at_boot = cli::yes(words::AT_BOOT, true)?;
    } else {
        println!("The service was started without systemd, so starting it again is up to you.");
    }
    if Sharing::is_for_here() {
        println!();
        println!("Step 6 of 6: sharing your screen when somebody asks");
        wanted.sharing = Sharing::ask()?;
    }
    Ok(wanted)
}

/// The questions again, for a computer that has been set up: only what is picked changes.
fn change_one(current: &Current, wanted: &mut Wanted) -> Result<(), String> {
    println!("This computer is set up. What do you want to change?");
    println!("  1  Nothing");
    println!(
        "  2  What a viewer sees: {}",
        cli::source_words(current.source)
    );
    let password = if current.password { "on" } else { "off" };
    println!("  3  Viewers: {}", cli::mode_words(current.view_only));
    println!("  4  The connection password: {password}");
    println!("  5  Pair again with a new setup code");
    println!(
        "  6  The desktop starts with: {}",
        cli::monitor_words(&current.monitor)
    );
    if let Some(on) = current.at_boot {
        let state = if on { "yes" } else { "no" };
        println!("  7  Starting whenever this computer starts: {state}");
    }
    let mut most = if current.at_boot.is_some() { 7 } else { 6 };
    if most == 7 && Sharing::is_for_here() {
        println!("  8  Sharing your screen when somebody asks");
        most = 8;
    }
    match cli::choice("Your choice", most, 1)? {
        2 => wanted.source = ask_source(current.source)?,
        3 => wanted.view_only = ask_mode(current.view_only)?,
        4 if current.password && !cli::yes("Do you want a connection password?", true)? => {
            wanted.password = Password::Remove;
        }
        4 => wanted.password = ask_password()?,
        5 => wanted.pair = Some(Some(ask_code()?)),
        6 => wanted.monitor = ask_monitor(&current.monitor)?,
        7 => {
            let now = current.at_boot.unwrap_or(false);
            wanted.at_boot = cli::yes(words::AT_BOOT, now)?;
        }
        8 => wanted.sharing = Sharing::ask()?,
        _ => {}
    }
    Ok(())
}

fn ask_code() -> Result<Secret, String> {
    println!("{}", words::CODE_FROM);
    loop {
        let code = cli::line("Setup code: ")?;
        match checked_code(code) {
            Err(problem) if stdin().is_terminal() => println!("{problem}"),
            code => return code,
        }
    }
}

/// A code or link as Site Manager gives it.
pub fn checked_code(code: String) -> Result<Secret, String> {
    setup_code(&code)
        .map(|_| Secret(code))
        .map_err(|_| "That is not a setup code or a setup link from Site Manager.".into())
}

fn ask_source(now: SourceChoice) -> Result<SourceChoice, String> {
    pick(&words::SOURCES, |source| *source == now)
}

/// Lists what there is to choose from, with what is chosen now as the usual answer.
fn pick<T: Clone>(from: &[(T, &str)], is_now: impl Fn(&T) -> bool) -> Result<T, String> {
    for (i, (_, text)) in from.iter().enumerate() {
        println!("  {}  {text}", i + 1);
    }
    let now = from.iter().position(|(one, _)| is_now(one)).unwrap_or(0);
    let chosen = cli::choice("Your choice", from.len() as u32, now as u32 + 1)?;
    Ok(from[chosen as usize - 1].0.clone())
}

fn ask_monitor(now: &View) -> Result<View, String> {
    for (i, (_, text)) in words::VIEWS.iter().enumerate() {
        println!("  {}  {text}", i + 1);
    }
    println!("  3  Another monitor, by its name");
    println!("{}", words::NEXT_MONITOR);
    let usual = match now {
        View::Primary => 1,
        View::All => 2,
        View::Monitor(_) => 3,
    };
    match cli::choice("Your choice", 3, usual)? {
        1 => return Ok(View::Primary),
        2 => return Ok(View::All),
        _ => {}
    }
    println!("In a terminal on the desktop, this shows the names:");
    println!("  unifi-remote-agent-desktop --list-monitors");
    loop {
        let name = match now {
            View::Monitor(connector) => cli::line(&format!("Name [{connector}]: "))?,
            _ => cli::line("Name, such as DP-1: ")?,
        };
        match (name.trim(), now) {
            ("", View::Monitor(_)) => return Ok(now.clone()),
            (name, _) => match name.parse() {
                Ok(monitor) => return Ok(monitor),
                Err(_) if stdin().is_terminal() => println!("That is not a monitor's name."),
                Err(_) => return Err("That is not a monitor's name.".into()),
            },
        }
    }
}

fn ask_mode(view_only: bool) -> Result<bool, String> {
    pick(&words::MODES, |mode| *mode == view_only)
}

fn ask_password() -> Result<Password, String> {
    if !cli::types_own()? {
        return Ok(Password::Generate(None));
    }
    loop {
        match cli::new_password().and_then(own_password) {
            Err(problem) if stdin().is_terminal() => println!("{problem}"),
            password => return password,
        }
    }
}

/// A password that a person typed, when it keeps to the rules.
pub fn own_password(password: String) -> Result<Password, String> {
    proto::access::Typed::read(&password)
        .map(|_| Password::Own(Secret(password)))
        .map_err(|problem| format!("This cannot be the password: {}.", problem.0))
}

/// The answers file: `name = value` lines and `#` comments.
#[derive(Debug, Default, PartialEq)]
struct Answers {
    values: Vec<(String, String)>,
}

/// The names in an answers file and what each takes.
const NAMES: [(&str, &str); 13] = [
    ("show", "auto, desktop or console"),
    (
        "monitor",
        "primary, all or a monitor's connector, such as DP-1",
    ),
    ("mode", "full or view"),
    ("password", "keep, none, generate or own"),
    ("password-file", "a file"),
    ("key-file", "a file"),
    ("code-file", "a file"),
    ("pair-again", "yes or no"),
    ("resume-pairing", "yes or no"),
    ("start-at-boot", "yes or no"),
    ("screen-sharing", "yes or no"),
    ("screen-sharing-silence", "allow or refuse"),
    ("screen-sharing-person", "a user name"),
];

impl Answers {
    fn parse(text: &str) -> Result<Self, String> {
        let mut values: Vec<(String, String)> = Vec::new();
        for (i, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let at = format!("Line {} of the answers", i + 1);
            let (name, value) = line
                .split_once('=')
                .ok_or_else(|| format!("{at} is not \"name = value\"."))?;
            let (name, value) = (name.trim(), value.trim());
            if matches!(name, "code" | "setup-code") {
                return Err(format!(
                    "{at} holds the setup code. Give it on standard input or in a code-file, which only root can read."
                ));
            }
            // The value stays out of the message: it could be a password in the wrong place.
            if !NAMES.iter().any(|(known, _)| *known == name) {
                return Err(format!("{at} has a name that setup does not know."));
            }
            if values.iter().any(|(known, _)| known == name) {
                return Err(format!("{at} gives {name} a second time."));
            }
            values.push((name.into(), value.into()));
        }
        Ok(Self { values })
    }

    fn get(&self, name: &str) -> Option<&str> {
        let found = self.values.iter().find(|(known, _)| known == name);
        found.map(|(_, value)| value.as_str())
    }

    fn wrong<T>(name: &str) -> Result<T, String> {
        let takes = NAMES.iter().find(|(known, _)| *known == name);
        let takes = takes.map_or("something else", |(_, takes)| takes);
        Err(format!("In the answers, {name} takes {takes}."))
    }

    fn yes(&self, name: &str) -> Result<Option<bool>, String> {
        match self.get(name) {
            None => Ok(None),
            Some("yes") => Ok(Some(true)),
            Some("no") => Ok(Some(false)),
            Some(_) => Self::wrong(name),
        }
    }

    /// The secret in the file that this name gives, or the next line of standard input.
    fn secret(&self, name: &str, what: &str) -> Result<String, String> {
        match self.get(name) {
            Some(file) => root_only(Path::new(file)),
            None => cli::line("").map_err(|_| {
                format!("There is no {what}. Give it on standard input or name a {name}.")
            }),
        }
    }

    fn wanted(&self, current: &Current) -> Result<Wanted, String> {
        let source = match self.get("show") {
            None => current.source,
            Some("auto") => SourceChoice::Auto,
            Some("desktop") => SourceChoice::Desktop,
            Some("console") => SourceChoice::Console,
            Some(_) => return Self::wrong("show"),
        };
        let monitor = match self.get("monitor").map(str::parse) {
            None => current.monitor.clone(),
            Some(Ok(monitor)) => monitor,
            Some(Err(_)) => return Self::wrong("monitor"),
        };
        let view_only = match self.get("mode") {
            None => current.view_only,
            Some("full") => false,
            Some("view") => true,
            Some(_) => return Self::wrong("mode"),
        };
        let at_boot = self.yes("start-at-boot")?;
        let resume = self.yes("resume-pairing")?.unwrap_or(false);
        let again = self.yes("pair-again")?.unwrap_or(false);
        // The code comes first on standard input, then the password.
        let pair = if resume {
            Some(None)
        } else if again || !current.paired {
            let code = self.secret("code-file", "setup code")?;
            Some(Some(checked_code(code)?))
        } else {
            None
        };
        let password = match self.get("password") {
            None | Some("keep") => Password::Keep,
            Some("none") => Password::Remove,
            Some("own") => own_password(self.secret("password-file", "connection password")?)?,
            Some("generate") => match self.get("key-file") {
                Some(file) if Path::new(file).is_absolute() => {
                    Password::Generate(Some(file.into()))
                }
                _ => {
                    return Err(
                        "With password = generate, key-file names the new file that gets the password, with its whole path."
                            .into(),
                    );
                }
            },
            Some(_) => return Self::wrong("password"),
        };
        Ok(Wanted {
            pair,
            source,
            monitor,
            view_only,
            password,
            at_boot: at_boot
                .or(current.at_boot.filter(|_| current.paired))
                .unwrap_or(true),
            sharing: Sharing::read(self)?,
        })
    }
}

/// The first line of a file that nobody but root, or the caller, can read or replace.
fn root_only(path: &Path) -> Result<String, String> {
    let problem = |why: &dyn fmt::Display| format!("{}: {why}.", path.display());
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| problem(&error))?;
    let about = file.metadata().map_err(|error| problem(&error))?;
    if !about.is_file() || about.uid() != Uid::effective().as_raw() || about.mode() & 0o077 != 0 {
        return Err(problem(
            &"others can read this file. It must belong to root, with mode 600",
        ));
    }
    let mut text = String::new();
    file.take(64 * 1024)
        .read_to_string(&mut text)
        .map_err(|error| problem(&error))?;
    match text.lines().next() {
        Some(line) if !line.is_empty() => Ok(line.into()),
        _ => Err(problem(&"the file is empty")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fresh() -> Current {
        Current {
            at_boot: Some(false),
            ..Current::default()
        }
    }

    fn names(steps: &[Step]) -> Vec<String> {
        let name = |step| format!("{step:?}");
        let cut = |text: String| text.split(['(', ' ']).next().unwrap_or_default().to_owned();
        steps.iter().map(name).map(cut).collect()
    }

    /// A file of this process's own, which goes away with the value.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str, text: &str, mode: u32) -> Self {
            let path = std::env::temp_dir().join(format!("uur-{name}-{}", std::process::id()));
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    const CODE: &str = "a-code-for-the-tests-0001";

    #[test]
    fn a_new_computer_gets_every_step_in_a_safe_order() {
        let code = Scratch::new("code", &format!("{CODE}\n"), 0o600);
        let password = Scratch::new("password", "Correct horse 1 battery!\n", 0o400);
        let answers = Answers::parse(&format!(
            "# for the tests\nshow = console\npassword = own\ncode-file = {}\npassword-file={}\n",
            code.0.display(),
            password.0.display()
        ))
        .unwrap();
        let steps = plan(&fresh(), answers.wanted(&fresh()).unwrap());
        assert_eq!(
            names(&steps),
            ["Start", "Source", "Pair", "OwnPassword", "AtBoot"]
        );
        let shown: String = steps.iter().map(Step::to_string).collect();
        assert!(!shown.contains(CODE) && !shown.contains("horse"), "{shown}");
    }

    #[test]
    fn a_computer_that_is_set_up_changes_only_what_is_asked_for() {
        let done = Current {
            running: true,
            paired: true,
            password: true,
            source: SourceChoice::Console,
            monitor: View::Primary,
            view_only: false,
            at_boot: Some(true),
        };
        let steps = |text: &str| {
            let wanted = Answers::parse(text).unwrap().wanted(&done).unwrap();
            names(&plan(&done, wanted))
        };
        assert!(steps("").is_empty());
        assert!(steps("show = console\nstart-at-boot = yes").is_empty());
        assert_eq!(steps("show = auto"), ["Source"]);
        assert_eq!(steps("password = none"), ["RemovePassword"]);
        assert_eq!(steps("mode = view"), ["ViewOnly"]);
        assert!(steps("mode = full").is_empty());
        assert_eq!(steps("monitor = all"), ["Monitor"]);
        assert_eq!(steps("monitor = HDMI-1"), ["Monitor"]);
        assert!(steps("monitor = primary").is_empty());
        assert_eq!(steps("start-at-boot = no"), ["AtBoot"]);
        assert_eq!(
            steps("password = generate\nkey-file = /root/key"),
            ["GeneratePassword"]
        );
        let code = Scratch::new("again", CODE, 0o600);
        let text = format!("pair-again = yes\ncode-file = {}", code.0.display());
        assert_eq!(steps(&text), ["Unpair", "Pair"]);
    }

    #[test]
    fn answers_that_make_no_sense_are_refused() {
        for text in [
            "show",
            "show = tv",
            "mode = look",
            "monitor = the left one",
            "colour = red",
            "show = auto\nshow = auto",
            "start-at-boot = maybe",
            "password = generate",
            "password = hunter2",
            "code = abc",
        ] {
            let paired = Current {
                paired: true,
                ..fresh()
            };
            let refused = Answers::parse(text).and_then(|answers| answers.wanted(&paired));
            let words = refused.unwrap_err();
            assert!(
                !words.contains("hunter2") && !words.contains("abc"),
                "{words}"
            );
        }
    }

    #[test]
    fn a_secret_that_others_can_read_is_refused() {
        let open = Scratch::new("open", CODE, 0o644);
        assert!(root_only(&open.0).unwrap_err().contains("mode 600"));
        let empty = Scratch::new("empty", "", 0o600);
        assert!(root_only(&empty.0).is_err());
        let link = std::env::temp_dir().join(format!("uur-link-{}", std::process::id()));
        let shut = Scratch::new("shut", CODE, 0o600);
        std::os::unix::fs::symlink(&shut.0, &link).unwrap();
        assert!(root_only(&link).is_err());
        fs::remove_file(&link).unwrap();
        assert_eq!(root_only(&shut.0).unwrap(), CODE);
    }
}
