//! Talking to the service, and what every command needs to read its answers.

use super::{Done, Whose};
use crate::{core::UNIT, session::account_in, wire::Lines, words::text};
use account::desktop_key;
use base64::{Engine, prelude::BASE64_STANDARD};
use nix::unistd::Uid;
use serde_json::{Map, Value, json};
use std::{io, os::unix::net::UnixStream, path::Path, process::Command};

pub type Answer = Map<String, Value>;

pub struct Client {
    pub(super) lines: Lines,
}

/// What was not done, and its name for programs.
pub struct Refused {
    answer: Answer,
}

impl Refused {
    pub fn code(&self) -> &str {
        let code = self.answer.get("error").and_then(Value::as_str);
        code.unwrap_or_default()
    }

    pub(super) fn is(&self, code: &str) -> bool {
        self.code() == code
    }
}

impl From<Refused> for String {
    fn from(refused: Refused) -> Self {
        let words = refused.answer.get("message").and_then(Value::as_str);
        words.unwrap_or("The service refused.").into()
    }
}

impl From<String> for Refused {
    fn from(words: String) -> Self {
        Self {
            answer: crate::wire::with("message", words),
        }
    }
}

impl Client {
    fn open(control: &Path) -> io::Result<Self> {
        let stream = UnixStream::connect(control)?;
        Ok(Self {
            lines: Lines::from_the_service(stream),
        })
    }

    /// For what makes sense only with a sign-in, when the service runs.
    pub fn connect(control: &Path) -> Result<Self, String> {
        Self::open(control).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
                "Nobody is signed in to UniFi on this computer. Sign in with: unifi-remote login"
                    .into()
            }
            _ => format!("The service cannot be reached: {error}."),
        })
    }

    /// Starts the service when it is not running, which takes an administrator.
    pub fn start(control: &Path) -> Result<Self, String> {
        if let Ok(client) = Self::open(control) {
            return Ok(client);
        }
        if !Uid::effective().is_root() {
            println!(
                "The service for sign-ins is not running yet. Starting it needs an administrator."
            );
        }
        let started = Command::new("systemctl").args(["start", UNIT]).status();
        if !started.is_ok_and(|status| status.success()) {
            return Err(format!(
                "It could not be started. Try: sudo systemctl start {UNIT}"
            ));
        }
        Self::connect(control)
    }

    fn ask(&mut self, request: &Value) -> Result<Answer, Refused> {
        let answer = self.lines.ask(request);
        let answer = answer.map_err(|error| format!("The service stopped answering: {error}."))?;
        if answer.get("ok") == Some(&Value::Bool(true)) {
            Ok(answer)
        } else {
            Err(Refused { answer })
        }
    }

    /// Asks, and opens the person's account with the key from their keyring when that is missing.
    pub fn try_to(&mut self, request: Value) -> Result<Answer, Refused> {
        match self.ask(&request) {
            Err(refused) if refused.is("locked") => {
                let in_use = refused.answer.get("inUse") == Some(&Value::Bool(true));
                self.unlock(in_use)?;
                self.ask(&request)
            }
            other => other,
        }
    }

    /// Opens the person's account with the key from their keyring. `in_use` says that something is
    /// stored already.
    pub fn unlock(&mut self, in_use: bool) -> Result<Answer, Refused> {
        let key = desktop_key(in_use).map_err(|error| error.to_string())?;
        let key = BASE64_STANDARD.encode(key.expose());
        self.ask(&json!({"command": "unlock", "key": key}))
    }

    /// Hands on the status now and after every change, until `heard` has enough or the service ends.
    pub fn watch(mut self, mut heard: impl FnMut(Value) -> bool) {
        let asked = self.lines.write(&json!({"command": "watch"}));
        while asked.is_ok()
            && let Ok(mut answer) = self.lines.answer()
            && heard(answer.remove("status").unwrap_or_default())
        {}
    }

    pub(super) fn have(&mut self, request: Value) -> Result<Answer, String> {
        self.try_to(request).map_err(String::from)
    }

    pub(super) fn status(&mut self) -> Result<Answer, String> {
        self.have(json!({"command": "status"}))
    }

    /// The sites of the account the command is about.
    pub(super) fn sites(&mut self, whose: Whose) -> Result<Vec<Value>, String> {
        let status = self.status()?;
        let account = account_in(&status, whose.is_computer());
        let sites = account.and_then(|account| account["sites"].as_array());
        Ok(sites.cloned().unwrap_or_default())
    }

    /// The site with this name, or the only one.
    pub(super) fn site(&mut self, name: Option<&str>, whose: Whose) -> Result<Value, String> {
        pick(self.sites(whose)?, name)
    }
}

pub(super) fn pick(sites: Vec<Value>, name: Option<&str>) -> Result<Value, String> {
    if sites.is_empty() {
        return Err("You are not signed in to any site. Sign in with: unifi-remote login".into());
    }
    let names: Vec<_> = sites.iter().map(|site| text(&site["name"])).collect();
    let names = names.join(", ");
    let is = |site: &Value, name: &str| {
        text(&site["name"]).eq_ignore_ascii_case(name) || site["site"] == name
    };
    let mut found = match name {
        Some(name) => {
            let mut sites = sites;
            sites.retain(|site| is(site, name));
            sites
        }
        None => sites,
    };
    match (found.len(), name) {
        (1, _) => Ok(found.remove(0)),
        (0, _) => Err(format!(
            "There is no such site. You are signed in to: {names}."
        )),
        (_, None) => Err(format!("Say which site. You are signed in to: {names}.")),
        _ => Err(
            "Several sites have this name. Give the id that \"unifi-remote account --json\" shows."
                .into(),
        ),
    }
}

/// Hears of every change of one account.
pub(super) struct Watching {
    pub(super) client: Client,
    whose: Whose,
}

impl Watching {
    pub(super) fn start(control: &Path, whose: Whose) -> Result<Self, String> {
        let client = Client::connect(control)?;
        let asked = client.lines.write(&json!({"command": "watch"}));
        asked.map_err(|error| error.to_string())?;
        Ok(Self { client, whose })
    }

    pub(super) fn next(&mut self) -> Result<Value, String> {
        let status = self
            .client
            .lines
            .answer()
            .map_err(|_| "The service ended.")?;
        let account = account_in(&status, self.whose.is_computer());
        Ok(account.cloned().unwrap_or_default())
    }
}

/// Goes over every site of every account the caller may see.
pub(super) fn each_site(client: &mut Client, mut show: impl FnMut(&Value)) -> Done {
    let status = client.status()?;
    let accounts = status["status"]["accounts"].as_array();
    for account in accounts.into_iter().flatten() {
        for site in account["sites"].as_array().into_iter().flatten() {
            let computer = account["computer"] == true;
            let whose = if computer {
                ", for the computer itself"
            } else {
                ""
            };
            println!("{}{whose}:", text(&site["name"]));
            show(site);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_is_found_by_name_and_only_when_it_is_clear() {
        let site = |name: &str, id: &str| json!({"name": name, "site": id});
        let two = || vec![site("Acme", "a"), site("Home", "b")];
        assert_eq!(pick(two(), Some("acme")).unwrap()["site"], "a");
        assert_eq!(pick(two(), Some("b")).unwrap()["site"], "b");
        assert!(pick(two(), None).unwrap_err().contains("Acme, Home"));
        assert!(pick(two(), Some("x")).is_err());
        assert_eq!(pick(vec![site("Acme", "a")], None).unwrap()["site"], "a");
        assert!(pick(Vec::new(), None).unwrap_err().contains("login"));
        let same = vec![site("Acme", "a"), site("Acme", "b")];
        assert!(pick(same, Some("Acme")).is_err());
    }
}
