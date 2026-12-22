//! Processes that do for the service what it cannot do itself: mount drives where everyone sees
//! them, and show things on a person's desktop. They connect to the control socket, and from then
//! on the service asks and they answer.

use crate::{caller::Refusal, choices::Access, signal::lock, wire::Lines};
use account::{Owner, SiteId};
use files::Packed;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    io,
    net::Ipv4Addr,
    sync::{Arc, Mutex},
    time::Duration,
};

/// Mounting tries several addresses, each for up to some 30 s.
const PATIENCE: Duration = Duration::from_secs(180);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Role {
    Drives,
    Desktop,
    /// Shows the screen to a viewer. It has its own messages: see [`crate::sharing`].
    Screen,
}

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "order",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Order {
    Mount {
        site: SiteId,
        drive: Packed,
        access: Access,
    },
    Update {
        site: SiteId,
        drives: Vec<Packed>,
        access: Access,
    },
    Unmount {
        site: SiteId,
        drive: String,
    },
    SignOut {
        site: SiteId,
    },
    CleanUp {
        signed_in: Vec<SiteId>,
    },
    Mounted,
    /// Shows a page in the person's browser.
    Open {
        url: String,
    },
    Notify {
        body: String,
    },
    /// Takes the key for the stored sign-ins out of the person's keyring.
    ForgetKey,
}

/// What a hand says back.
#[derive(Serialize, Deserialize)]
#[serde(tag = "say", rename_all = "camelCase")]
pub enum Said {
    /// Before a password goes to an address: is that the console?
    Check {
        address: Ipv4Addr,
        console: String,
    },
    Done {
        result: Value,
    },
    Failed {
        code: String,
        message: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Checked {
    Good,
    Unreachable,
    Bad,
}

pub type Check<'a> = &'a dyn Fn(Ipv4Addr, &str) -> account::Result<()>;

/// One that is attached. Whoever holds the lock has its attention.
pub type Hand = Arc<Mutex<Lines>>;

#[derive(Default)]
pub struct Hands {
    all: Mutex<BTreeMap<(Owner, Role), Hand>>,
}

impl Hands {
    /// Takes the place of an earlier one.
    pub fn attach(&self, owner: Owner, role: Role, lines: Lines) -> Hand {
        let hand = Arc::new(Mutex::new(lines));
        lock(&self.all).insert((owner, role), hand.clone());
        hand
    }

    pub fn detach(&self, owner: Owner, role: Role, hand: &Hand) {
        let mut all = lock(&self.all);
        if all
            .get(&(owner, role))
            .is_some_and(|now| Arc::ptr_eq(now, hand))
        {
            all.remove(&(owner, role));
        }
    }

    pub fn has(&self, owner: Owner, role: Role) -> bool {
        lock(&self.all).contains_key(&(owner, role))
    }

    /// Ends one helper.
    pub fn let_go(&self, owner: Owner, role: Role) {
        let gone = lock(&self.all).remove(&(owner, role));
        if let Some(hand) = gone {
            let _ = lock(&hand).stream().shutdown(std::net::Shutdown::Both);
        }
    }

    /// Ends an owner's helpers.
    pub fn dismiss(&self, owner: Owner) {
        for role in [Role::Drives, Role::Desktop] {
            self.let_go(owner, role);
        }
    }

    /// Something to show, which nobody has to see for the rest to go on.
    pub fn tell(&self, owner: Owner, role: Role, order: &Order) {
        if self.has(owner, role)
            && let Err(refusal) = self.ask(owner, role, order, &|_, _| Err(account::Error::Locked))
        {
            log::debug!("the desktop of {owner}: {refusal}");
        }
    }

    pub fn ask(
        &self,
        owner: Owner,
        role: Role,
        order: &Order,
        check: Check,
    ) -> Result<Value, Refusal> {
        let hand = lock(&self.all).get(&(owner, role)).cloned();
        let hand = hand.ok_or_else(|| {
            Refusal::new(
                "noDesktop",
                "This works only while you are signed in to a desktop.",
            )
        })?;
        let mut lines = lock(&hand);
        let answer = converse(&mut lines, order, check);
        if answer.is_err() {
            // What it says next would be the answer to this.
            let _ = lines.stream().shutdown(std::net::Shutdown::Both);
            self.detach(owner, role, &hand);
        }
        answer.map_err(|error| Refusal::new("failed", format!("The helper failed: {error}.")))?
    }
}

fn converse(lines: &mut Lines, order: &Order, check: Check) -> io::Result<Result<Value, Refusal>> {
    lines.limit(Some(PATIENCE))?;
    lines.write(order)?;
    let mut unchecked = None;
    loop {
        let line = lines.read()?.ok_or(io::ErrorKind::UnexpectedEof)?;
        match serde_json::from_str(&line)? {
            Said::Check { address, console } => {
                let checked = check(address, &console);
                lines.write(&match &checked {
                    Ok(()) => Checked::Good,
                    Err(account::Error::Unreachable(_)) => Checked::Unreachable,
                    Err(_) => Checked::Bad,
                })?;
                unchecked = checked.err().or(unchecked);
            }
            Said::Done { result } => return Ok(Ok(result)),
            Said::Failed { code, message } => {
                // The helper cannot know why a check failed.
                return Ok(Err(match unchecked {
                    Some(error) if code == "notChecked" => {
                        let words = format!("{error} Your password was not sent.");
                        Refusal::new("notChecked", words)
                    }
                    _ => Refusal::new("drive", message).with("reason", code),
                }));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{os::unix::net::UnixStream, thread};

    const ME: Owner = Owner::User(4242);

    /// A helper that wants one address checked and says what came of it.
    fn helper(hands: &Hands) -> thread::JoinHandle<()> {
        let (near, far) = UnixStream::pair().unwrap();
        hands.attach(ME, Role::Drives, Lines::from_anyone(near));
        let mut lines = Lines::from_the_service(far);
        thread::spawn(move || {
            while let Ok(Some(_)) = lines.read() {
                let question = Said::Check {
                    address: Ipv4Addr::LOCALHOST,
                    console: "nas".into(),
                };
                lines.write(&question).unwrap();
                let checked = lines.read().unwrap().unwrap();
                let said = match serde_json::from_str(&checked).unwrap() {
                    Checked::Good => Said::Done {
                        result: json!("mounted"),
                    },
                    _ => Said::Failed {
                        code: "notChecked".into(),
                        message: "not the console".into(),
                    },
                };
                lines.write(&said).unwrap();
            }
        })
    }

    #[test]
    fn a_helper_goes_on_only_with_the_service_word_about_an_address() {
        let hands = Hands::default();
        let ask = |check: Check| hands.ask(ME, Role::Drives, &Order::Mounted, check);
        assert_eq!(ask(&|_, _| Ok(())).unwrap_err().code, "noDesktop");

        let thread = helper(&hands);
        let good = ask(&|address, console| {
            assert_eq!((address, console), (Ipv4Addr::LOCALHOST, "nas"));
            Ok(())
        });
        assert_eq!(good.unwrap(), "mounted");
        let refusal = ask(&|_, _| Err(account::Error::NotAllowed)).unwrap_err();
        assert_eq!(refusal.code, "notChecked");
        assert!(refusal.words.ends_with("Your password was not sent."));

        // Letting go ends the helper, and only this owner's.
        hands.dismiss(Owner::Machine);
        assert!(hands.has(ME, Role::Drives));
        hands.dismiss(ME);
        thread.join().unwrap();
        assert!(!hands.has(ME, Role::Drives));
    }
}
