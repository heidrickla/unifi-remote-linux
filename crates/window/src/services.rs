//! Talking to the two services and to systemd. Everything here waits for an answer, which can take
//! as long as a person needs to type a password, so none of it runs on the window's own thread.

use crate::model::Seen;
use connect::cli::client::{Client as SignIns, Refused};
use proto::Secret;
use serde_json::{Map, Value};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread::sleep,
    time::Duration,
};
use unifi_remote_agent::{Answer, Client, Request, Status, connect_patiently, setup::Step};

const AGENT: &str = "/usr/bin/unifi-remote-agent";
const AGAIN: Duration = Duration::from_secs(2);
const NOT_CONFIRMED: &str = "notConfirmed";

/// Where the services listen.
#[derive(Clone, Debug)]
pub struct Place {
    pub remote: PathBuf,
    pub sign_ins: PathBuf,
}

/// Why something was not done.
#[derive(Clone, Debug, Default)]
pub struct Problem {
    /// For the program, as in docs/control.md.
    pub code: String,
    pub words: String,
}

impl Problem {
    fn new(code: &str, words: impl Into<String>) -> Self {
        let words = match code {
            // The service's own words are about a terminal.
            NOT_CONFIRMED => {
                "Nothing was changed, because no administrator of this computer agreed to it."
                    .into()
            }
            _ => words.into(),
        };
        Self {
            code: code.into(),
            words,
        }
    }

    pub fn is(&self, code: &str) -> bool {
        self.code == code
    }
}

impl From<String> for Problem {
    fn from(words: String) -> Self {
        Self::new("", words)
    }
}

impl From<Refused> for Problem {
    fn from(refused: Refused) -> Self {
        let code = refused.code().to_owned();
        Self::new(&code, String::from(refused))
    }
}

// ---- Hearing of every change ----

/// Tells how Remote Desktop is, now and after every change, until `heard` has enough.
pub fn watch_remote(control: &Path, mut heard: impl FnMut(Seen<Status>) -> bool) {
    loop {
        let mut last = Seen::Away;
        if let Ok(mut client) = Client::connect(control) {
            let mut next = client.ask(&Request::Watch);
            while let Ok(answer) = next {
                let Some(status) = answer.status else {
                    last = Seen::Refused(answer.message.unwrap_or_default());
                    break;
                };
                if !heard(Seen::Here(status)) {
                    return;
                }
                next = client.answer();
            }
        }
        if !heard(last) {
            return;
        }
        sleep(AGAIN);
    }
}

/// The same for the sign-ins.
pub fn watch_sign_ins(control: &Path, mut heard: impl FnMut(Seen<Value>) -> bool) {
    let mut goes_on = true;
    while goes_on {
        if let Ok(client) = SignIns::connect(control) {
            client.watch(|status| {
                goes_on = heard(Seen::Here(status));
                goes_on
            });
        }
        goes_on = goes_on && heard(Seen::Away);
        sleep(AGAIN);
    }
}

// ---- Asking ----

pub fn ask_remote(place: &Place, request: &Request) -> Result<Answer, Problem> {
    let answer = Client::connect(&place.remote)?.ask(request)?;
    if answer.ok {
        return Ok(answer);
    }
    let code = answer.error.unwrap_or_default();
    Err(Problem::new(&code, answer.message.unwrap_or_default()))
}

pub fn ask_sign_ins(place: &Place, request: Value) -> Result<Map<String, Value>, Problem> {
    let mut client = SignIns::connect(&place.sign_ins)?;
    Ok(client.try_to(request)?)
}

pub fn unlock(place: &Place) -> Result<(), Problem> {
    SignIns::connect(&place.sign_ins)?.unlock(true)?;
    Ok(())
}

/// Starts the service for sign-ins when it is not running, which takes an administrator.
pub fn start_sign_ins(place: &Place) -> Result<(), Problem> {
    match SignIns::start(&place.sign_ins) {
        Ok(_) => Ok(()),
        Err(_) => Err(Problem::new(
            "",
            "The service for sign-ins could not be started. An administrator of this computer has to agree to that once.",
        )),
    }
}

/// Starts the service for Remote Desktop, or has it start with the computer. Polkit asks for an
/// administrator, and what they said counts for the changes that follow as well.
pub fn switch(place: &Place, start: bool, at_boot: Option<bool>) -> Result<(), Problem> {
    let mut command = Command::new("pkexec");
    command.args([AGENT, "service"]);
    if start {
        command.arg("--start");
    }
    if let Some(on) = at_boot {
        command.args(["--at-boot", if on { "on" } else { "off" }]);
    }
    let done = command.stdin(Stdio::null()).stdout(Stdio::null()).status();
    match done.map(|status| status.code()) {
        Ok(Some(0)) => {}
        // Nobody could be asked, or whoever was asked closed the question.
        Ok(Some(126 | 127)) => return Err(Problem::new(NOT_CONFIRMED, "")),
        _ => {
            let words = "The service for Remote Desktop could not be switched. The journal of this computer says why.";
            return Err(Problem::new("", words));
        }
    }
    if start {
        connect_patiently(&place.remote)?;
    }
    Ok(())
}

// ---- Setting up ----

/// What a set-up did.
#[derive(Debug, Default)]
pub struct Done {
    /// The connection password as a key, to be shown once, and whether the person typed the
    /// password that it stands for.
    pub key: Option<(Secret, bool)>,
}

/// Where a set-up stopped.
#[derive(Debug)]
pub struct Stopped {
    pub problem: Problem,
    pub done: Done,
    /// What is left to do, beginning with what did not work.
    pub rest: Vec<Step>,
}

/// Does what `setup::plan` came to, as `unifi-remote setup` does.
pub fn carry_out(place: &Place, steps: Vec<Step>, mut done: Done) -> Result<Done, Stopped> {
    let mut left = std::collections::VecDeque::from(steps);
    while let Some(step) = left.front() {
        match one(place, step, left.get(1)) {
            Ok((key, taken)) => {
                done.key = key.or(done.key);
                left.drain(..taken);
            }
            Err(problem) => {
                // The code is used up, and the service waits with what it got for it.
                if problem.is("passwordRequired") {
                    left[0] = Step::Pair(None);
                }
                return Err(Stopped {
                    problem,
                    done,
                    rest: left.into(),
                });
            }
        }
    }
    Ok(done)
}

type Key = Option<(Secret, bool)>;

/// Does a step and says how many it took care of.
fn one(place: &Place, step: &Step, next: Option<&Step>) -> Result<(Key, usize), Problem> {
    if let Some(request) = step.request() {
        ask_remote(place, &request)?;
        return Ok((None, 1));
    }
    let own = |password: &Secret| {
        let password = password.clone();
        let answer = ask_remote(place, &Request::PasswordSet { password })?;
        Ok::<Key, Problem>(answer.access_key.map(|key| (key, true)))
    };
    let key = match step {
        Step::Start => {
            switch(place, true, None)?;
            None
        }
        Step::AtBoot(on) => {
            switch(place, false, Some(*on))?;
            None
        }
        Step::GeneratePassword(_) => {
            let answer = ask_remote(place, &Request::PasswordGenerate)?;
            answer.access_key.map(|key| (key, false))
        }
        Step::OwnPassword(password) => own(password)?,
        Step::Pair(code) => {
            let paired = ask_remote(place, &Request::Pair { code: code.clone() });
            match (paired, next) {
                (Err(problem), Some(Step::OwnPassword(password)))
                    if problem.is("passwordRequired") =>
                {
                    let key = own(password)?;
                    ask_remote(place, &Request::Pair { code: None })?;
                    return Ok((key, 2));
                }
                (paired, _) => drop(paired?),
            }
            None
        }
        // Only requests are left, and those were asked.
        _ => None,
    };
    Ok((key, 1))
}
