//! Screen sharing in the guided setup. It is each person's own setting, so setup makes it as the
//! person who used sudo, or as the one that the answers name.

use super::{Answers, systemctl};
use crate::{cli, screen::HELPER};
use nix::unistd::{Uid, User};
use std::{env, fmt, os::unix::process::CommandExt, process::Command};

const UNIT: &str = "unifi-remote-connect.service";

#[derive(Debug)]
pub struct Sharing {
    person: User,
    on: Option<bool>,
    /// What silence at the question means.
    refuses: Option<bool>,
}

impl fmt::Display for Sharing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = &self.person.name;
        let mut words = Vec::new();
        words.extend(self.on.map(|on| match on {
            true => format!("The UniFi sites that {name} signs in to may ask to see the screen."),
            false => format!("No UniFi site may ask {name} to see the screen."),
        }));
        words.extend(self.refuses.map(|refuses| {
            let what = if refuses {
                "refuses"
            } else {
                "allows it; a locked screen still needs the password"
            };
            format!("Silence for 30 seconds at that question {what}.")
        }));
        f.write_str(&words.join(" "))
    }
}

/// The person who used sudo.
fn caller() -> Option<User> {
    let uid = env::var("SUDO_UID").ok()?.parse().ok()?;
    let user = User::from_uid(Uid::from_raw(uid)).ok().flatten()?;
    Some(user).filter(|user| !user.uid.is_root())
}

impl Sharing {
    /// Whether there is somebody to ask, and a desktop to show.
    pub fn is_for_here() -> bool {
        let helper = env::current_exe().map(|own| own.with_file_name(HELPER));
        caller().is_some() && helper.is_ok_and(|helper| helper.exists())
    }

    pub fn ask() -> Result<Option<Self>, String> {
        let Some(person) = caller() else {
            return Ok(None);
        };
        println!("Someone from a UniFi organization you sign in to can ask to see your screen.");
        println!("You then have 30 seconds to allow or refuse it, and can stop it at any time.");
        let on = cli::yes("Do you want to let them ask?", false)?;
        let refuses = if on {
            println!();
            println!("When nobody answers for 30 seconds:");
            println!("  1  They see the screen. A locked screen still needs your password");
            println!("  2  They are refused");
            Some(cli::choice("Your choice", 2, 1)? == 2)
        } else {
            None
        };
        Ok(Some(Self {
            person,
            on: Some(on),
            refuses,
        }))
    }

    pub(super) fn read(answers: &Answers) -> Result<Option<Self>, String> {
        let on = answers.yes("screen-sharing")?;
        let refuses = match answers.get("screen-sharing-silence") {
            None => None,
            Some("allow") => Some(false),
            Some("refuse") => Some(true),
            Some(_) => return Answers::wrong("screen-sharing-silence"),
        };
        let named = answers.get("screen-sharing-person");
        if on.is_none() && refuses.is_none() {
            return Ok(None);
        }
        let person = match named {
            Some(name) => User::from_name(name).ok().flatten(),
            None => caller(),
        };
        let person = person.filter(|user| !user.uid.is_root()).ok_or(
            "Screen sharing is each person's own setting. In the answers, screen-sharing-person takes the user name of the person it is for.",
        )?;
        Ok(Some(Self {
            person,
            on,
            refuses,
        }))
    }

    pub fn carry_out(&self) -> Result<(), String> {
        systemctl(&["start", UNIT])?;
        if let Some(refuses) = self.refuses {
            self.command(&["silence", if refuses { "refuse" } else { "allow" }])?;
        }
        if let Some(on) = self.on {
            self.command(&[if on { "on" } else { "off" }])?;
        }
        Ok(())
    }

    /// The person's own command. The service goes by who calls.
    fn command(&self, words: &[&str]) -> Result<(), String> {
        let own = env::current_exe().map_err(|error| error.to_string())?;
        let ran = Command::new(own)
            .arg("sharing")
            .args(words)
            .env_clear()
            .uid(self.person.uid.as_raw())
            .gid(self.person.gid.as_raw())
            .output()
            .map_err(|error| format!("Screen sharing was not set: {error}."))?;
        if ran.status.success() {
            return Ok(());
        }
        let said = String::from_utf8_lossy(&ran.stderr);
        Err(format!("Screen sharing was not set: {}", said.trim()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Result<Option<Sharing>, String> {
        Sharing::read(&Answers::parse(text).unwrap())
    }

    #[test]
    fn it_is_for_a_person_who_is_there() {
        assert!(read("show = auto").unwrap().is_none());
        for whose in ["root", "nobody-of-this-name"] {
            let text = format!("screen-sharing = yes\nscreen-sharing-person = {whose}");
            assert!(read(&text).unwrap_err().contains("each person's own"));
        }
        assert!(read("screen-sharing = perhaps").is_err());
        assert!(read("screen-sharing-silence = yes").is_err());
        let person = "\nscreen-sharing-person = nobody";
        let on = read(&format!("screen-sharing = yes{person}")).unwrap();
        let on = on.unwrap();
        assert_eq!((on.on, on.refuses), (Some(true), None));
        assert!(on.to_string().contains("nobody signs in to may ask"));
        let silence = read(&format!("screen-sharing-silence = refuse{person}"));
        assert!(
            silence
                .unwrap()
                .unwrap()
                .to_string()
                .ends_with("question refuses.")
        );
    }
}
