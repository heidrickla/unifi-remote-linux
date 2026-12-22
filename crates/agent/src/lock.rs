//! The page that opens a locked screen: this program again, on a console, asking the signed-in
//! person for their password. It only says yes or no, by its exit code. The service unlocks.

use crate::pam::{self, Prompt};
use connect::ask::hidden_line;
use nix::unistd::gethostname;
use std::{
    io::{self, Write},
    process::ExitCode,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

/// The PAM service, which the package installs as /etc/pam.d/unifi-remote-agent.
const SERVICE: &str = "unifi-remote-agent";
const TRIES: u32 = 3;
const SHUT_FOR: Duration = Duration::from_secs(300);

/// Keeps the page shut for a while after too many wrong passwords, whoever connects.
#[derive(Debug, Default)]
pub struct Guard(Mutex<Option<Instant>>);

impl Guard {
    /// Whether the page may be shown.
    pub fn open(&self) -> bool {
        let mut until = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        until.take_if(|until| *until <= Instant::now());
        until.is_none()
    }

    pub fn shut(&self) {
        let mut until = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        *until = Some(Instant::now() + SHUT_FOR);
    }
}

/// Runs the page. Success means that PAM accepted this user.
pub fn page(user: &str) -> ExitCode {
    let host = gethostname().ok().and_then(|name| name.into_string().ok());
    print!("\x1b[2J\x1b[H\r\n");
    println!("  {}", host.as_deref().unwrap_or("This computer"));
    println!();
    println!("  \x1b[1mThe screen is locked\x1b[0m");
    println!("  {user} is signed in. Enter the password of this account to open it.");
    println!("  What you type is not shown.");
    println!();
    for left in (0..TRIES).rev() {
        match pam::accepts(SERVICE, user, &mut answer) {
            Ok(true) => {
                println!("\r\n  Opening ...");
                return ExitCode::SUCCESS;
            }
            Ok(false) if left > 0 => println!("\r\n  That was not right. Try again.\r\n"),
            Ok(false) => println!("\r\n  Too many wrong passwords. Try again in five minutes."),
            Err(problem) => {
                eprintln!("\r\n  The password cannot be checked: {problem}");
                break;
            }
        }
    }
    // Long enough to read, since the session ends with the page.
    std::thread::sleep(Duration::from_secs(3));
    ExitCode::FAILURE
}

fn answer(prompt: Prompt) -> Option<String> {
    match prompt {
        Prompt::Hidden(text) | Prompt::Shown(text) => {
            print!("  {text}");
            let _ = io::stdout().flush();
            hidden_line().ok()
        }
        Prompt::Note(text) => {
            println!("  {text}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_guard_shuts_for_a_while() {
        let guard = Guard::default();
        assert!(guard.open());
        guard.shut();
        assert!(!guard.open());
        *guard.0.lock().unwrap() = Some(Instant::now());
        assert!(guard.open());
    }

    #[test]
    fn a_user_nobody_knows_is_never_accepted() {
        let mut asked = |_: Prompt| Some(String::new());
        assert_ne!(pam::accepts("other", "no-such-user", &mut asked), Ok(true));
    }
}
