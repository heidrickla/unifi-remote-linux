//! Lines for the journal, on standard error with the priority in front as journald reads it.

use log::{Level, LevelFilter, Log, Metadata, Record};

/// Set to `debug` to see more, for a support question, or to `trace` for all that the libraries say.
const VARIABLE: &str = "UNIFI_REMOTE_LOG";

const WAYS_TO_CONNECT: &str = "webrtc::peer_connection::transport";
const OURS: [&str; 11] = [
    "unifi_remote_agent",
    "console",
    "connect",
    "account",
    "vpn",
    "split",
    "nm",
    "files",
    "cloud",
    "trust",
    "share",
];

struct Journal;

impl Log for Journal {
    fn enabled(&self, metadata: &Metadata) -> bool {
        // Libraries warn about every oddity on the network, which tells a person nothing.
        let ours = OURS
            .iter()
            .any(|name| metadata.target().split("::").next() == Some(name));
        let libraries = match log::max_level() {
            LevelFilter::Trace => Level::Trace,
            LevelFilter::Debug => Level::Warn,
            // Every way to connect that fails is an error there, and some always do: a relay takes
            // no private addresses, and not every address of this computer reaches it.
            _ if metadata.target().starts_with(WAYS_TO_CONNECT) => return false,
            _ => Level::Error,
        };
        ours || metadata.level() <= libraries
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let priority = match record.level() {
            Level::Error => 3,
            Level::Warn => 4,
            Level::Info => 6,
            Level::Debug | Level::Trace => 7,
        };
        eprintln!("<{priority}>{}", record.args());
    }

    fn flush(&self) {}
}

pub fn start() {
    let level = match std::env::var(VARIABLE).as_deref() {
        Ok("trace") => LevelFilter::Trace,
        Ok("debug") => LevelFilter::Debug,
        _ => LevelFilter::Info,
    };
    if log::set_logger(&Journal).is_ok() {
        log::set_max_level(level);
    }
}
