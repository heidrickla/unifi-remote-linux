//! What the commands and the settings window both say about a sign-in and what comes with it.

use serde_json::Value;

pub const DIGITS: &str = "The four digits that came with your invitation";
pub const CUTS: &str =
    "Remote sessions and downloads over it drop, also this one if you are connected through it.";
pub const CUTS_WIRED: &str = "Signing in now cuts that connection for a moment.";

/// A value from a server as it may go to a terminal or a window.
pub fn text(value: &Value) -> String {
    let plain = value.as_str().unwrap_or_default().chars();
    plain.filter(|c| !c.is_control()).collect()
}

/// The names in a list from the service, of those that `which` takes.
pub fn names(list: &Value, which: impl Fn(&Value) -> bool) -> String {
    let list = list.as_array().into_iter().flatten();
    let names: Vec<_> = list
        .filter(|one| which(one))
        .map(|one| text(&one["name"]))
        .collect();
    names.join(", ")
}

pub fn offers(site: &Value, service: &str) -> bool {
    let mut services = site["services"].as_array().into_iter().flatten();
    services.any(|one| one == service)
}

/// How things are with a VPN that is not off, a sentence or more to a line.
pub fn vpn(vpn: &Value) -> Vec<String> {
    let mut first = match vpn["phase"].as_str() {
        Some("connected") => "The VPN is connected".to_owned(),
        Some("sign_in") => "The VPN waits for you to sign in".into(),
        Some("connecting") => "The VPN is connecting".into(),
        _ => "The VPN was cut off and is trying again. What belongs to it waits".into(),
    };
    let names = match vpn["sites"].is_array() {
        true => names(&vpn["sites"], |site| site["phase"] == "connected"),
        false => text(&vpn["name"]),
    };
    if !names.is_empty() {
        first = format!("{first}: {names}");
    }
    let mut lines = vec![format!("{first}.")];
    lines.push(match vpn["all_traffic"] == true {
        true => "All traffic goes through it.".into(),
        false => "Only what is for its networks goes through it.".into(),
    });
    lines.extend(Some(text(&vpn["message"])).filter(|message| !message.is_empty()));
    for rule in vpn["refused"].as_array().into_iter().flatten() {
        lines.push(format!(
            "Not followed: {}: {}",
            text(&rule["rule"]),
            text(&rule["why"])
        ));
    }
    lines
}

/// Everything about a certificate authority that a person needs before they decide on it.
pub fn certificate(one: &Value) -> [(&'static str, String); 4] {
    let valid = [&one["not_before"], &one["not_after"]].map(text);
    [
        ("Certificate authority", text(&one["subject"])),
        ("From", text(&one["site"])),
        ("Valid", valid.join(" to ")),
        ("SHA-256", text(&one["sha256"])),
    ]
}

/// What a sign-out did, from the service's answer.
pub fn signed_out(site: &str, how: &Value) -> String {
    let done = format!(
        "Signed out of {site}. Everything that came from it was removed from this computer."
    );
    match how.as_str() {
        Some("hub_told_later") => {
            format!("{done}\nUniFi could not be told yet. This computer tries again by itself.")
        }
        Some("here_only") => format!(
            "{done}\nThe console cannot be told. Its administrator can remove this computer from the list there."
        ),
        _ => done,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nothing_from_a_server_steers_the_terminal() {
        assert_eq!(text(&json!("Ac\u{1b}[2Jme\n")), "Ac[2Jme");
    }
}
