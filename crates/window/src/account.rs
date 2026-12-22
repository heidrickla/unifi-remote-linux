//! The page for sign-ins to UniFi sites and what comes with them.

use crate::{
    model::{Act, Button, Group, Page, Row, Seen, Weight},
    remote::{clock, day},
};
use connect::words::{self, names, offers, text};
use serde_json::{Map, Value, json};

const FOR: &str = "If a UniFi site or your organization invited you, sign in here to use its VPN, WiFi, wired networks and drives. Remote Desktop works without this.";
const VPN: &str = "Reaches the site's network from anywhere.";
const WIFI: &str = "Joins the site's WiFi with your sign-in, without another password.";
const WIRED: &str = "Signs this computer in on wired networks that ask for it.";
const DRIVES: &str = "Shared folders on a UniFi drive, in your file manager.";
const CERTIFICATE: &str =
    "Lets the site read encrypted web traffic. You can use everything else without it.";
const SHARING: &str =
    "Lets people from your sites ask to see your screen. You are asked each time and can stop it.";
/// How many of the last notices are shown.
const NOTICES: usize = 5;

/// One site, for the rows about it.
struct Site<'a> {
    about: &'a Value,
    name: String,
    computer: bool,
    /// Its account's.
    vpn: &'a Value,
    /// Before the titles, when there are several sites.
    prefix: String,
}

pub fn page(seen: &Seen<Value>) -> Page {
    let status = match seen {
        Seen::Here(status) => status,
        _ => return nobody(None),
    };
    let accounts: Vec<_> = list(&status["accounts"]).collect();
    let mut groups = Vec::new();
    for account in &accounts {
        groups.extend(waiting(account));
    }
    let sites = |account: &&Value| list(&account["sites"]).count();
    let several = accounts.iter().map(sites).sum::<usize>() > 1;
    for account in &accounts {
        for about in list(&account["sites"]) {
            let name = text(&about["name"]);
            let site = Site {
                about,
                computer: account["computer"] == true,
                vpn: &account["vpn"],
                prefix: match several {
                    true => format!("{name}: "),
                    false => String::new(),
                },
                name,
            };
            groups.extend(site.groups());
        }
    }
    if groups.is_empty() {
        return nobody(Some(&status["managed"]));
    }
    groups.push(sharing(&accounts));
    groups.extend(lately(&accounts));
    groups.push(Group::new("more", "", "").row(
        Row::new("more", "Another site", "You can be signed in to several.").button(
            "Sign In…",
            Act::SignIn {
                site: None,
                computer: false,
            },
        ),
    ));
    Page::Groups(groups)
}

fn list(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn nobody(managed: Option<&Value>) -> Page {
    let mut words = FOR.to_owned();
    if let Some(name) = managed.and_then(|managed| managed["organization"].as_str()) {
        words += &format!("\n\nThis computer's administrator allows sign-ins to {name} only.");
    }
    let problem = managed.and_then(|managed| managed["problem"].as_str());
    if let Some(problem) = problem {
        words = format!("Nobody can sign in: {problem}");
    }
    Page::Empty {
        icon: "network-vpn-symbolic",
        title: "You are not signed in to a UniFi site".into(),
        text: words,
        button: problem.is_none().then_some(Button {
            label: "Sign In",
            act: Act::SignIn {
                site: None,
                computer: false,
            },
            weight: Weight::Suggested,
        }),
    }
}

/// A sign-in that goes on, and an account that is not open.
fn waiting(account: &Value) -> Option<Group> {
    let computer = account["computer"] == true;
    let mut group = Group::new(format!("waiting {computer}"), "", "");
    if account["locked"] == true {
        group = group.row(
            Row::new(
                "locked",
                "Your sign-ins are locked",
                "They open with your keyring, which your password for this computer opens.",
            )
            .weighted("Unlock", Act::Unlock, Weight::Suggested),
        );
    }
    let step = &account["waiting"];
    if !step.is_null() {
        let step = step.clone();
        group = group.row(Row::new("step", "A sign-in is not finished", "").weighted(
            "Go On…",
            Act::GoOn { step, computer },
            Weight::Suggested,
        ));
    }
    (!group.rows.is_empty()).then_some(group)
}

impl Site<'_> {
    /// What to ask the service for about this site.
    fn ask(&self, command: &str, more: Value) -> Value {
        let mut request = Map::from_iter([
            ("command".to_owned(), json!(command)),
            ("site".to_owned(), self.about["site"].clone()),
            ("computer".to_owned(), json!(self.computer)),
        ]);
        if let Value::Object(more) = more {
            request.extend(more);
        }
        request.into()
    }

    fn act(&self, command: &str, more: Value) -> Act {
        Act::SignIns(self.ask(command, more))
    }

    fn key(&self, what: &str) -> String {
        format!("{} {} {what}", text(&self.about["site"]), self.computer)
    }

    fn group(&self, title: &str, words: &str) -> Group {
        Group::new(self.key(title), format!("{}{title}", self.prefix), words)
    }

    /// A line for something the site does not have for this person.
    fn without(&self, title: &str) -> Row {
        let words = format!("{} does not offer this to you.", self.name);
        Row::new("none", title, words).off()
    }

    fn groups(&self) -> Vec<Group> {
        let mut all = vec![self.person()];
        let ended = !self.about["ended"].is_null();
        if !ended {
            all.extend([self.vpns(), self.networks(), self.drives()]);
        }
        // An installed one stays trusted until the person signs out.
        if !ended || list(&self.about["certificates"]).any(|one| one["installed"] == true) {
            all.push(self.certificates());
        }
        all
    }

    fn person(&self) -> Group {
        let ended = !self.about["ended"].is_null();
        let whose = match (ended, self.computer) {
            (true, _) => "You were signed in",
            (_, true) => "Signed in for the whole computer",
            _ => "Signed in",
        };
        let name = &self.name;
        let person = Row::new(
            "person",
            format!("{whose} as {}", text(&self.about["person"])),
            text(&self.about["trouble"]),
        );
        let out = Act::SignOut {
            name: name.clone(),
            request: self.ask("logout", Value::Null),
        };
        let mut group = Group::new(self.key("person"), name.clone(), "");
        if ended {
            let again = Act::SignIn {
                site: Some(self.about["site"].clone()),
                computer: self.computer,
            };
            group = group.row(
                Row::new(
                    "ended",
                    "Your sign-in has ended",
                    "Nothing of this site is connected until you sign in again.",
                )
                .weighted("Sign In Again…", again, Weight::Suggested),
            );
        }
        group.row(person.button("Sign Out…", out))
    }

    fn vpns(&self) -> Group {
        let vpn = self.vpn;
        let mut group = self.group("VPN", VPN);
        let off = Act::SignIns(json!({"command": "vpnDisconnect"}));
        let here = vpn["mine"] == true && vpn["site"] == self.about["site"];
        let runs = here && vpn["phase"] != "off";
        // What is said about the one that runs, or why it stopped.
        let words = match (runs, vpn["split"] == true) {
            (true, _) => words::vpn(vpn).join("\n"),
            _ if here => text(&vpn["message"]),
            _ => String::new(),
        };
        for one in list(&self.about["vpns"]) {
            let this = here && vpn["split"] != true && vpn["vpn"] == one["id"];
            let place = text(&one["place"]);
            let row = Row::new(
                format!("vpn {}", text(&one["id"])),
                text(&one["name"]),
                match (this && !words.is_empty(), one["usable"] == true) {
                    (true, _) => words.clone(),
                    (_, true) => place,
                    _ => "It is not running at the moment.".into(),
                },
            );
            let on = |everything| {
                let more = json!({"vpn": one["id"], "everything": everything});
                self.act("vpnConnect", more)
            };
            let row = match self.about["kind"] == "console" {
                // Only there the person has the choice.
                true => {
                    let ways = [
                        ("Off", off.clone()),
                        ("On, only for the site's network", on(Some(false))),
                        ("On, for all traffic", on(Some(true))),
                    ];
                    let now = match (this && runs, vpn["all_traffic"] == true) {
                        (false, _) => 0,
                        (true, false) => 1,
                        (true, true) => 2,
                    };
                    row.choice(ways.map(|(text, act)| (text.into(), act)).into(), now)
                }
                false => row.switch(this && runs, on(None), off.clone()),
            };
            let useless = one["usable"] != true && !(this && runs);
            group = group.row(if useless { row.off() } else { row });
        }
        if offers(self.about, "split_vpn") {
            let this = here && vpn["split"] == true;
            let row = Row::new(
                "split",
                "Split VPN",
                match this && !words.is_empty() {
                    true => words,
                    false => {
                        "Sends only what your organization chose, to several places at once.".into()
                    }
                },
            );
            let on = self.act("vpnConnect", json!({"split": true}));
            group = group.row(row.switch(this && runs, on, off));
        }
        if let Some(url) = vpn["signInUrl"].as_str().filter(|_| runs) {
            group = group.row(
                Row::new(
                    "sign in",
                    "Sign in with your browser",
                    "The VPN connects when you have done that.",
                )
                .weighted(
                    "Open the Browser",
                    Act::Open(url.into()),
                    Weight::Suggested,
                ),
            );
        } else if let Some(at) = vpn["session_ends_at"].as_u64().filter(|_| runs) {
            let renew = json!({"command": "vpnRenew", "computer": self.computer});
            group = group.row(
                Row::new(
                    "session",
                    format!("This session ends at {}", clock(at)),
                    "Sign in again before that to stay connected.",
                )
                .button("Sign In Again", Act::SignIns(renew)),
            );
        }
        let reached = list(&self.about["resources"]);
        let reached =
            reached.map(|one| format!("{} ({})", text(&one["title"]), text(&one["name"])));
        let reached: Vec<_> = reached.collect();
        if !reached.is_empty() {
            let row = Row::new("resources", "Reachable through it", reached.join("\n"));
            group = group.row(row);
        }
        if group.rows.is_empty() {
            group = group.row(self.without("VPN"));
        }
        group
    }

    fn networks(&self) -> Group {
        let mut group = self.group("WiFi and Wired Networks", "");
        for one in list(&self.about["wifi"]) {
            let name = text(&one["name"]);
            let words = match (one["connected"] == true, one["chosen"] == true) {
                (true, _) => "Connected",
                (_, true) => "Joined when it is in range",
                _ => WIFI,
            };
            let join = self.act("wifiJoin", json!({"name": one["name"], "interrupt": false}));
            let used = one["connected"] == true || one["chosen"] == true;
            let leave = self.act("wifiLeave", Value::Null);
            let row = Row::new(format!("wifi {name}"), format!("WiFi: {name}"), words);
            group = group.row(row.switch(used, join, leave));
        }
        if group.rows.is_empty() {
            group = group.row(self.without("WiFi"));
        }
        let wired = &self.about["wired"];
        let on = wired["chosen"] == true;
        if wired["offered"] != true && !on {
            let mut row = self.without("Wired sign-in");
            row.key = "wired".into();
            return group.row(row);
        }
        let signed_in = names(&wired["ports"], |port| on && port["signedIn"] == true);
        let others = names(&wired["ports"], |port| on && port["signedIn"] != true);
        let mut lines = Vec::new();
        if !signed_in.is_empty() {
            lines.push(format!("Signed in: {signed_in}"));
        }
        if !others.is_empty() {
            lines.push(format!("Not signed in now: {others}"));
        }
        if lines.is_empty() {
            lines.push(WIRED.into());
        }
        let turn_on = self.act("wiredOn", json!({"interrupt": false}));
        let turn_off = self.act("wiredOff", Value::Null);
        group
            .row(Row::new("wired", "Wired sign-in", lines.join("\n")).switch(on, turn_on, turn_off))
    }

    fn drives(&self) -> Group {
        let mut group = self.group("Drives", DRIVES);
        for one in list(&self.about["drives"]) {
            let request = |command| self.act(command, json!({"drive": one["id"]}));
            let used = one["chosen"] == true || !one["target"].is_null();
            let words = match (one["target"].as_str(), one["problem"].as_str()) {
                (Some(_), _) => "Connected".into(),
                (None, Some(_)) => text(&one["problem"]),
                _ if used => "Connecting".into(),
                _ => text(&one["site_name"]),
            };
            let key = format!("drive {}", text(&one["id"]));
            let mut row = Row::new(key, text(&one["share"]), words);
            row = match used || one["unavailable"].is_null() {
                true => row.switch(used, request("driveMount"), request("driveUnmount")),
                false => row.off(),
            };
            if let Some(target) = one["target"].as_str() {
                row = row.button("Open", Act::Open(target.into()));
            }
            group = group.row(row);
        }
        if group.rows.is_empty() {
            group = group.row(self.without("Drives"));
        }
        group
    }

    fn certificates(&self) -> Group {
        let mut group = self.group("Certificate", CERTIFICATE);
        for one in list(&self.about["certificates"]) {
            let key = format!("certificate {}", text(&one["sha256"]));
            let subject = text(&one["subject"]);
            group = group.row(match one["installed"] == true {
                true => Row::new(key, subject, "Installed. It goes when you sign out.")
                    .button("Remove", self.act("certificateRemove", Value::Null)),
                false => {
                    let install = Act::Certificate {
                        about: one.clone(),
                        request: self.ask("certificateInstall", json!({"sha256": one["sha256"]})),
                    };
                    Row::new(key, subject, "Offered, not installed").button("Look At It…", install)
                }
            });
        }
        if group.rows.is_empty() {
            group = group.row(self.without("Certificate"));
        }
        group
    }
}

/// Only a person's own account shares a screen.
fn sharing(accounts: &[&Value]) -> Group {
    let group = Group::new("sharing", "Screen Sharing", SHARING);
    let own = accounts.iter().find(|one| one["computer"] != true);
    let Some(own) = own.filter(|own| list(&own["sites"]).next().is_some()) else {
        let words = "Sign in for yourself to use it. A screen belongs to a person.";
        return group.row(Row::new("on", "Not available", words).off());
    };
    let now = &own["screenSharing"];
    let set = |more: Value| {
        let mut request = json!({"command": "screenSharing"});
        if let (Value::Object(request), Value::Object(more)) = (&mut request, more) {
            request.extend(more);
        }
        Act::SignIns(request)
    };
    let on = Row::new(
        "on",
        "Sites may ask to see your screen",
        text(&now["problem"]),
    );
    let mut group = group.row(on.switch(
        now["on"] == true,
        set(json!({"on": true})),
        set(json!({"on": false})),
    ));
    let session = &now["session"];
    if !session.is_null() {
        let does = match session["control"] == true {
            true => "Sees your screen and can use the mouse and the keyboard.",
            false => "Sees your screen.",
        };
        let mut row = Row::new("session", text(&session["asker"]), does);
        if session["control"] == true {
            let back = json!({"command": "screenSharingControl", "on": false});
            row = row.button("Take Control Back", Act::SignIns(back));
        }
        let stop = Act::SignIns(json!({"command": "screenSharingStop"}));
        group = group.row(row.weighted("Stop", stop, Weight::Destructive));
    }
    let silence = [
        ("Allow it after 30 seconds", "allow"),
        ("Refuse it after 30 seconds", "refuse"),
    ];
    let chosen = usize::from(now["silence"] == "refuse");
    let title = "When you do not answer";
    if now["silenceFixed"] == true {
        let words = format!("{}. An administrator decided this.", silence[chosen].0);
        return group.row(Row::new("silence", title, words).off());
    }
    let from = silence.map(|(words, one)| (words.into(), set(json!({"silence": one}))));
    group.row(Row::new("silence", title, "").choice(from.into(), chosen))
}

/// What the person was told last, newest first.
fn lately(accounts: &[&Value]) -> Option<Group> {
    let all = accounts.iter().flat_map(|account| {
        let computer = account["computer"] == true;
        list(&account["notices"]).map(move |notice| (computer, notice))
    });
    let mut all: Vec<_> = all.collect();
    all.sort_by_key(|(_, notice)| std::cmp::Reverse(notice["at"].as_u64()));
    all.truncate(NOTICES);
    let mut group = Group::new("lately", "Lately", "");
    for (i, (computer, notice)) in all.into_iter().enumerate() {
        let words = text(&notice["message"]);
        let at = notice["at"].as_u64().unwrap_or_default();
        let mut row = Row::new(format!("notice {i}"), day(at), words.clone());
        if notice["kind"] == "certificateChanged" {
            let request = json!({"command": "trustConsole", "address": notice["address"],
                "computer": computer});
            row = row.button("Decide…", Act::TrustConsole { words, request });
        }
        group = group.row(row);
    }
    (!group.rows.is_empty()).then_some(group)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Control;

    fn site(more: Value) -> Value {
        let mut site = json!({"site": "s1", "name": "Acme", "kind": "organization",
            "person": "Ada", "ended": null, "trouble": null, "services": [], "vpns": [],
            "resources": [], "wifi": [], "wired": {"offered": false, "chosen": false, "ports": []},
            "drives": [], "certificates": []});
        for (name, value) in more.as_object().unwrap() {
            site[name] = value.clone();
        }
        site
    }

    fn groups(sites: Value, more: Value) -> Vec<Group> {
        let mut account = json!({"computer": false, "locked": false, "notices": [],
            "waiting": null, "vpn": {"phase": "off", "mine": false}, "sites": sites});
        for (name, value) in more.as_object().unwrap() {
            account[name] = value.clone();
        }
        match page(&Seen::Here(json!({"accounts": [account]}))) {
            Page::Groups(groups) => groups,
            Page::Empty { .. } => panic!("an empty page"),
        }
    }

    fn row<'a>(groups: &'a [Group], title: &str) -> &'a Row {
        let mut rows = groups.iter().flat_map(|group| &group.rows);
        rows.find(|row| row.title == title)
            .unwrap_or_else(|| panic!("no {title}"))
    }

    fn turning_on(row: &Row) -> (bool, &Value) {
        match &row.control {
            Control::Switch {
                on,
                turn_on: Act::SignIns(request),
                ..
            } => (*on, request),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn what_a_site_does_not_offer_is_shown_as_off() {
        let groups = groups(json!([site(json!({}))]), json!({}));
        for title in ["VPN", "WiFi", "Wired sign-in", "Drives", "Certificate"] {
            let row = row(&groups, title);
            assert!(row.off, "{title}");
            assert_eq!(row.text, "Acme does not offer this to you.");
        }
    }

    #[test]
    fn the_computers_own_account_shares_no_screen() {
        let groups = groups(json!([site(json!({}))]), json!({"computer": true}));
        assert!(row(&groups, "Not available").off);
    }

    #[test]
    fn a_network_in_use_is_never_cut_by_the_first_request() {
        let more = json!({"wifi": [{"name": "Office", "connected": false, "chosen": false}],
            "wired": {"offered": true, "chosen": false, "ports": []}});
        let groups = groups(json!([site(more)]), json!({}));
        for title in ["WiFi: Office", "Wired sign-in"] {
            let (on, request) = turning_on(row(&groups, title));
            assert!(!on);
            assert_eq!(request["interrupt"], false, "{title}");
        }
    }

    #[test]
    fn a_certificate_is_never_installed_without_its_facts() {
        let certificate = json!({"sha256": "ab", "subject": "Authority", "installed": false});
        let more = json!({"certificates": [certificate]});
        let groups = groups(json!([site(more)]), json!({}));
        match &row(&groups, "Authority").buttons[0].act {
            Act::Certificate { about, request } => {
                assert_eq!(about, &certificate);
                assert_eq!(request["sha256"], "ab");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_vpn_that_runs_elsewhere_is_not_shown_as_this_sites() {
        let vpns = json!({"vpns": [{"id": "v1", "name": "Main", "place": "", "usable": true}]});
        let on = |mine, of| {
            let vpn = json!({"vpn": {"phase": "connected", "mine": mine, "site": of, "vpn": "v1"}});
            turning_on(row(&groups(json!([site(vpns.clone())]), vpn), "Main")).0
        };
        assert!(on(true, "s1"));
        assert!(!on(false, "s1"), "somebody else's");
        assert!(!on(true, "s2"), "another site's");
    }

    #[test]
    fn a_site_whose_sign_in_ended_offers_only_that() {
        let more = json!({"ended": "expired", "wifi": [{"name": "Office"}]});
        let groups = groups(json!([site(more)]), json!({}));
        let ended = row(&groups, "Your sign-in has ended");
        assert!(matches!(ended.buttons[0].act, Act::SignIn { .. }));
        let titles: Vec<_> = groups.iter().map(|group| group.title.as_str()).collect();
        assert!(!titles.contains(&"VPN"), "{titles:?}");
        assert!(!titles.contains(&"Certificate"), "{titles:?}");
    }

    #[test]
    fn a_certificate_can_be_removed_after_the_sign_in_ended() {
        let certificate = json!([{"sha256": "ab", "subject": "Acme", "installed": true}]);
        let more = json!({"ended": "expired", "certificates": certificate});
        let groups = groups(json!([site(more)]), json!({}));
        assert_eq!(row(&groups, "Acme").buttons[0].label, "Remove");
    }

    #[test]
    fn what_silence_means_cannot_be_changed_when_it_is_fixed() {
        let silence = |fixed| {
            let sharing = json!({"screenSharing": {"on": true, "silence": "refuse",
                "silenceFixed": fixed}});
            let groups = groups(json!([site(json!({}))]), sharing);
            let row = row(&groups, "When you do not answer");
            (
                row.off,
                matches!(row.control, Control::Choice { chosen: 1, .. }),
            )
        };
        assert_eq!(silence(false), (false, true));
        assert_eq!(silence(true), (true, false));
    }
}
