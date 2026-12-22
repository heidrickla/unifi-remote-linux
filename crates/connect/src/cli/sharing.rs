//! The commands for screen sharing.

use super::{Done, SharingTask, SilenceMeans, client::Client};
use crate::{session::account_in, words::text};
use nix::unistd::Uid;
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn sharing(control: &Path, what: Option<SharingTask>) -> Done {
    if Uid::effective().is_root() {
        return Err(
            "A question needs a person, so this is each person's own setting. Run it without sudo."
                .into(),
        );
    }
    let mut client = Client::connect(control)?;
    let request = match what {
        None => {
            let status = client.status()?;
            let own = account_in(&status, false)
                .ok_or("You are not signed in to any site. Sign in with: unifi-remote login")?;
            print!("{}", describe(&own["screenSharing"]));
            return Ok(());
        }
        Some(SharingTask::Stop) => {
            client.have(json!({"command": "screenSharingStop"}))?;
            println!("Your screen is not shown any more.");
            return Ok(());
        }
        Some(SharingTask::TakeBack) => {
            client.have(json!({"command": "screenSharingControl", "on": false}))?;
            println!("Only you use the mouse and the keyboard now.");
            return Ok(());
        }
        Some(SharingTask::On) => json!({"command": "screenSharing", "on": true}),
        Some(SharingTask::Off) => json!({"command": "screenSharing", "on": false}),
        Some(SharingTask::Silence { means }) => {
            let means = match means {
                SilenceMeans::Allow => "allow",
                SilenceMeans::Refuse => "refuse",
            };
            json!({"command": "screenSharing", "silence": means})
        }
    };
    let answer = client.have(request)?;
    print!("{}", describe(&answer["screenSharing"]));
    Ok(())
}

fn describe(sharing: &Value) -> String {
    if sharing["on"] != true {
        return "Screen sharing is off. To let your sites ask to see your screen, run: unifi-remote sharing on\n".into();
    }
    let silence = match sharing["silence"] == "refuse" {
        true => "is refused",
        false => "sees your screen",
    };
    let fixed = match sharing["silenceFixed"] == true {
        true => ", as the administrator of this computer decided",
        false => "",
    };
    let mut words = format!(
        "Screen sharing is on. Whoever asks sees your screen when you allow it. When nobody answers for 30 seconds, the viewer {silence}{fixed}.\n"
    );
    if let Some(problem) = sharing["problem"].as_str() {
        words += &format!("It does not work now: {problem}\n");
    }
    if let Some(session) = sharing.get("session") {
        let (asker, site) = (text(&session["asker"]), text(&session["site"]));
        let what = match session["control"] == true {
            true => "sees your screen and may use your mouse and keyboard",
            false => "sees your screen",
        };
        words += &format!(
            "{asker} from {site} {what} now. To stop it, run: unifi-remote sharing stop\n"
        );
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_state_is_told_in_words() {
        let off = describe(&json!({"on": false, "silence": "allow", "silenceFixed": false}));
        assert!(off.contains("off") && off.contains("sharing on"));
        let on = describe(
            &json!({"on": true, "silence": "refuse", "silenceFixed": true,
            "problem": "Nobody is there.",
            "session": {"asker": "Ann\u{1b}[2J", "site": "Acme", "control": true}}),
        );
        assert!(on.contains("is refused, as the administrator"), "{on}");
        assert!(on.contains("Nobody is there."), "{on}");
        assert!(on.contains("may use your mouse"), "{on}");
        assert!(!on.contains('\u{1b}'), "{on:?}");
        let allowed = describe(&json!({"on": true, "silence": "allow", "silenceFixed": false}));
        assert!(
            allowed.contains("the viewer sees your screen."),
            "{allowed}"
        );
        assert!(!allowed.contains("now"), "{allowed}");
    }
}
