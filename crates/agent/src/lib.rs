//! A UniFi Remote Desktop agent for Linux: opens this computer in Site Manager, as its desktop or
//! as a text console. Not made or supported by Ubiquiti.
//!
//! It is one program. What the settings window shares with it is public here.

mod remote;
use remote::{
    backend, codec, link, network, peer, rate, service, session, shortcut, store, tls, video,
};

mod channel;
mod cli;
mod control;
mod lock;
mod logging;
mod logind;
mod machine;
mod pam;
mod screen;
pub mod setup;
mod sharing;
pub mod words;

pub use cli::{Client, connect_patiently, monitor_words, source_words};
pub use control::{Answer, Request};
pub use service::{Connection, SessionStatus, Status, now};
pub use store::{Priority, Settings, SourceChoice};

use backend::Backend;
use clap::{Parser, Subcommand, ValueEnum};
pub use codec::CodecChoice;
use logind::Logind;
use screen::Sources;
use service::{Order, Service};
use source::View;
use std::{
    io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
};
use store::Store;
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::oneshot,
};

#[derive(Parser)]
#[command(
    name = "unifi-remote",
    version,
    about = "UniFi Remote Desktop agent for Linux (unofficial)"
)]
struct Arguments {
    /// Where the service listens for these commands
    #[arg(long, global = true, default_value = "/run/unifi-remote-agent/control")]
    control: PathBuf,
    #[command(flatten)]
    connect: connect::cli::Place,
    #[command(subcommand)]
    command: Task,
}

#[derive(Subcommand)]
enum Task {
    /// Set this computer up, step by step, or change how it is set up
    Setup(setup::Options),
    /// Show whether the computer is paired and who is connected
    Status {
        /// Keep showing changes
        #[arg(long)]
        follow: bool,
        /// One JSON object a line, for programs
        #[arg(long)]
        json: bool,
    },
    /// Pair with a setup code or link from Site Manager
    Pair {
        /// Asked for, or read from standard input, when it is not given here
        code: Option<String>,
    },
    /// Forget the pairing. Remove the computer in Site Manager as well
    Unpair,
    /// The connection password a viewer has to know
    Password {
        #[command(subcommand)]
        change: PasswordChange,
    },
    /// Choose what a viewer sees
    Source { source: Shown },
    /// Choose the monitor a desktop session starts with. Ctrl+Alt+Shift+D in the viewer's window goes on to
    /// the next
    Monitor {
        /// "primary", "all" for every monitor in one picture, or a monitor's connector, such as DP-1.
        /// "unifi-remote-agent-desktop --list-monitors", run on the desktop, names them
        monitor: View,
    },
    /// Choose whether a viewer controls this computer or only watches. Counts at once
    Mode { mode: Mode },
    /// Set the most video to send, for a slow or metered network. Counts at once
    MaxBitrate {
        /// Megabits a second, such as 2.5, or "none"
        #[arg(value_parser = megabits)]
        most: Limit,
    },
    /// Set the streaming priority and advanced connection settings
    Tune {
        /// Trade response time against picture detail
        #[arg(long, value_enum)]
        priority: Option<Priority>,
        /// The codec to offer beside plain H.264
        #[arg(long)]
        codec: Option<CodecChoice>,
        /// Describe H.264 in the offer; "off" sends it as UniFi's own agents do
        #[arg(long, value_name = "on|off", value_parser = switch)]
        format_line: Option<bool>,
        /// Force video pacing even on a fast local link (off lets the agent decide)
        #[arg(long, value_name = "on|off", value_parser = switch)]
        pacing: Option<bool>,
        /// Ask the browser to show frames without delay
        #[arg(long, value_name = "on|off", value_parser = switch)]
        playout_delay: Option<bool>,
        /// Follow the bandwidth that packet arrival times show
        #[arg(long, value_name = "on|off", value_parser = switch)]
        arrival_estimate: Option<bool>,
        /// Seconds a session goes on when only UniFi's relay is lost
        #[arg(long)]
        relay_grace: Option<u32>,
    },
    /// End the session and let nobody connect for five minutes
    Stop,
    /// End the session and let nobody connect until "open"
    Close,
    /// Let viewers connect again
    Open,
    /// Start the service, or have it start with the computer. The settings window runs this through
    /// pkexec
    #[command(hide = true)]
    Service {
        #[arg(long)]
        start: bool,
        #[arg(long, value_name = "on|off", value_parser = switch)]
        at_boot: Option<bool>,
    },
    /// Run the service. systemd does this
    Run(Run),
    /// Ask for the password of a locked desktop. The service starts this
    #[command(hide = true)]
    LockPage { user: String },
    #[command(flatten)]
    Connect(connect::cli::Task),
}

#[derive(Subcommand)]
enum PasswordChange {
    /// Type a password, or give it on standard input
    Set,
    /// Have a strong one made
    Generate,
    /// Connect without one
    Remove,
}

#[derive(Clone, Copy, ValueEnum)]
enum Shown {
    /// The desktop when someone is signed in to it, a console otherwise
    Auto,
    Desktop,
    Console,
}

#[derive(Clone, Copy, ValueEnum)]
enum Mode {
    /// The viewer controls the pointer, the keyboard and the clipboard
    Full,
    /// The viewer sees the screen and can do nothing to it
    View,
}

/// Bits per second, or no limit.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Limit(Option<u32>);

#[derive(clap::Args)]
struct Run {
    #[arg(long, default_value = setup::STATE_DIR)]
    state_dir: PathBuf,
    #[arg(long, default_value = backend::PRODUCTION)]
    backend: String,
    /// The desktop helper, by default the one beside this program
    #[arg(long)]
    helper: Option<PathBuf>,
    /// Stands in for loginctl, for tests
    #[arg(long, default_value = "loginctl", hide = true)]
    loginctl: PathBuf,
    /// Trust this certificate authority as well, for tests
    #[arg(long, hide = true)]
    trust: Option<PathBuf>,
    /// Run this in the console instead of a login, for tests
    #[arg(long, num_args = 1.., allow_hyphen_values = true, hide = true)]
    console_command: Option<Vec<String>>,
}

fn switch(text: &str) -> Result<bool, &'static str> {
    match text {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err("on or off"),
    }
}

fn megabits(text: &str) -> Result<Limit, &'static str> {
    if text == "none" {
        return Ok(Limit(None));
    }
    match text.parse::<f64>() {
        Ok(most) if (0.1..=1000.0).contains(&most) => Ok(Limit(Some((most * 1e6) as u32))),
        _ => Err("a number from 0.1 to 1000, or none"),
    }
}

pub fn main() -> ExitCode {
    let arguments = Arguments::parse();
    if let Task::LockPage { user } = &arguments.command {
        return lock::page(user);
    }
    let done = match arguments.command {
        Task::Connect(task) => {
            if task.is_service() {
                logging::start();
            }
            connect::cli::perform(task, &arguments.connect, channel::make, sharing::run)
        }
        task => perform(task, &arguments.control),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            eprintln!("{problem}");
            ExitCode::FAILURE
        }
    }
}

fn perform(task: Task, control: &Path) -> Result<(), String> {
    match task {
        Task::Setup(options) => return setup::run(&options, control),
        Task::Service { start, at_boot } => return setup::switch(start, at_boot),
        Task::Run(run) => return serve(run, control).map_err(|error| error.to_string()),
        _ => {}
    }
    let client = &mut Client::connect(control)?;
    match task {
        Task::Status { follow, json } => cli::status(client, follow, json),
        Task::Pair { code } => cli::pair(client, code),
        Task::Unpair => cli::simple(client, &Request::Unpair, words::UNPAIRED),
        Task::Password { change } => match change {
            PasswordChange::Set => cli::set_password(client),
            PasswordChange::Generate => cli::generate_password(client),
            PasswordChange::Remove => cli::simple(
                client,
                &Request::PasswordRemove,
                "The connection password is off.",
            ),
        },
        Task::Source { source } => {
            let source = match source {
                Shown::Auto => SourceChoice::Auto,
                Shown::Desktop => SourceChoice::Desktop,
                Shown::Console => SourceChoice::Console,
            };
            cli::simple(
                client,
                &Request::Source { source },
                "Saved. It counts from the next connection.",
            )
        }
        Task::Monitor { monitor } => cli::simple(
            client,
            &Request::Monitor { monitor },
            "Saved. It counts from the next connection.",
        ),
        Task::Mode { mode } => {
            let on = matches!(mode, Mode::View);
            let done = if on {
                "Viewers can only watch now."
            } else {
                "Viewers can control this computer. One that is watching now may have to connect again."
            };
            cli::simple(client, &Request::ViewOnly { on }, done)
        }
        Task::MaxBitrate { most } => {
            cli::simple(client, &Request::MaxBitrate { bits: most.0 }, "Saved.")
        }
        Task::Tune {
            priority,
            codec,
            format_line,
            pacing,
            playout_delay,
            arrival_estimate,
            relay_grace,
        } => cli::simple(
            client,
            &Request::Tune {
                priority,
                codec,
                format_line,
                pacing,
                playout_delay,
                arrival_estimate,
                relay_grace,
            },
            "Saved. It counts from the next connection.",
        ),
        Task::Stop => cli::simple(
            client,
            &Request::Stop,
            "Stopped. Nobody can connect for five minutes.",
        ),
        Task::Close => cli::simple(
            client,
            &Request::Close,
            "Closed. Nobody can connect until you run: unifi-remote open",
        ),
        Task::Open => cli::simple(client, &Request::Open, "Open. Viewers can connect."),
        // These were handled above.
        Task::Setup(_)
        | Task::Service { .. }
        | Task::Run(_)
        | Task::LockPage { .. }
        | Task::Connect(_) => Ok(()),
    }
}

fn serve(run: Run, control: &Path) -> io::Result<()> {
    logging::start();
    let invalid = |error: String| io::Error::new(io::ErrorKind::InvalidInput, error);
    let backend = Backend::new(&run.backend).map_err(invalid)?;
    let store = Store::open(&run.state_dir)?;
    let tls = tls::client(run.trust.as_deref())?;
    let helper = match run.helper {
        Some(helper) => helper,
        None => std::env::current_exe()?.with_file_name(screen::HELPER),
    };
    let console = run
        .console_command
        .map_or(console::Program::Login, console::Program::Other);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let listener = control::listen(control)?;
        let sources = Sources {
            console,
            helper,
            logind: Logind {
                program: run.loginctl,
            },
            guard: Arc::default(),
        };
        let (service, link) = Service::start(store, backend, sources, tls)?;
        let controls = tokio::spawn(control::run(Arc::clone(&service), listener));
        log::info!("unifi-remote-agent {} is running", machine::VERSION);

        let mut terminate = signal(SignalKind::terminate())?;
        let mut interrupt = signal(SignalKind::interrupt())?;
        tokio::pin!(link);
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
            _ = &mut link => return Err(io::Error::other("the relay task failed")),
        }
        log::info!("stopping");
        controls.abort();
        let _ = std::fs::remove_file(control);
        let (quit, done) = oneshot::channel();
        service.order(Order::Quit(quit)).await;
        let _ = done.await;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tune_accepts_a_streaming_priority() {
        for (name, expected) in [
            ("balanced", Priority::Balanced),
            ("latency", Priority::Latency),
            ("quality", Priority::Quality),
        ] {
            let args =
                Arguments::try_parse_from(["unifi-remote", "tune", "--priority", name]).unwrap();
            assert!(
                matches!(args.command, Task::Tune { priority, .. } if priority == Some(expected))
            );
        }
        let args = Arguments::try_parse_from(["unifi-remote", "tune", "--pacing", "on"]).unwrap();
        assert!(matches!(
            args.command,
            Task::Tune {
                priority: None,
                pacing: Some(true),
                ..
            }
        ));
        assert!(Arguments::try_parse_from(["unifi-remote", "tune", "--priority", "fast"]).is_err());
        let help = Arguments::try_parse_from(["unifi-remote", "tune", "--help"])
            .err()
            .unwrap()
            .to_string();
        assert!(help.contains("--priority") && help.contains("balanced, latency, quality"));
    }

    #[test]
    fn a_limit_is_given_in_megabits() {
        assert_eq!(megabits("2.5"), Ok(Limit(Some(2_500_000))));
        assert_eq!(megabits("none"), Ok(Limit(None)));
        for wrong in ["", "0", "-1", "2,5", "NaN", "1e9"] {
            assert!(megabits(wrong).is_err(), "{wrong}");
        }
    }
}
