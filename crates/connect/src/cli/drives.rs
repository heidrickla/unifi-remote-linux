//! The commands for drives.

use super::{
    Done, DriveTask,
    client::{Client, each_site},
};
use crate::{choices::Access, words::text};
use nix::unistd::{Group, User};
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn drives(control: &Path, what: Option<DriveTask>) -> Done {
    let mut client = Client::connect(control)?;
    match what {
        None => show_drives(&mut client),
        Some(DriveTask::Mount {
            drive,
            for_user,
            for_group,
            at,
        }) => {
            let access = access(for_user, for_group)?;
            if access.is_some() && !at.whose.is_computer() {
                return Err("Only the computer's own drives have a choice of who may use them. Add --computer.".into());
            }
            let site = client.site(at.site.as_deref(), at.whose)?;
            let drive = drive_named(&site, drive.as_deref(), |_| true)?;
            let done = client.have(json!({"command": "driveMount", "site": site["site"],
                "drive": drive["id"], "access": access, "computer": at.whose.computer}))?;
            let place = text(&done["mounted"]["target"]);
            println!("{} is connected at {place}", text(&drive["share"]));
            Ok(())
        }
        Some(DriveTask::Unmount { drive, at }) => {
            let site = client.site(at.site.as_deref(), at.whose)?;
            let used = |drive: &Value| drive["chosen"] == true || !drive["target"].is_null();
            let drive = drive_named(&site, drive.as_deref(), used)?;
            client.have(json!({"command": "driveUnmount", "site": site["site"],
                "drive": drive["id"], "computer": at.whose.computer}))?;
            println!("{} is disconnected.", text(&drive["share"]));
            Ok(())
        }
    }
}

/// Who may use the files, as the service takes it.
fn access(user: Option<String>, group: Option<String>) -> Result<Option<Access>, String> {
    if let Some(name) = user {
        let user = User::from_name(&name).ok().flatten();
        let user = user.ok_or(format!("There is no user {name}."))?;
        let (uid, gid) = (user.uid.as_raw(), user.gid.as_raw());
        let mode = 0o700;
        return Ok(Some(Access { uid, gid, mode }));
    }
    let Some(name) = group else { return Ok(None) };
    let group = Group::from_name(&name).ok().flatten();
    let gid = group
        .ok_or(format!("There is no group {name}."))?
        .gid
        .as_raw();
    let (uid, mode) = (0, 0o770);
    Ok(Some(Access { uid, gid, mode }))
}

fn drive_named(
    site: &Value,
    name: Option<&str>,
    usual: impl Fn(&Value) -> bool,
) -> Result<Value, String> {
    let all = site["drives"].as_array().into_iter().flatten();
    let wanted = |one: &&Value| match name {
        Some(name) => text(&one["share"]).eq_ignore_ascii_case(name) || one["id"] == name,
        None => usual(one),
    };
    let found: Vec<_> = all.filter(wanted).collect();
    match found[..] {
        [one] => Ok(one.clone()),
        [] => Err("There is no such drive. \"unifi-remote drives\" lists them.".into()),
        _ => Err("Say which drive. \"unifi-remote drives\" lists them; where two have the same name, give the id from \"unifi-remote account --json\".".into()),
    }
}

fn show_drives(client: &mut Client) -> Done {
    each_site(client, |site| {
        let all = site["drives"].as_array().into_iter().flatten();
        for one in all.clone() {
            let state = match (one["target"].as_str(), one["problem"].as_str()) {
                (Some(_), _) => format!(": connected at {}", text(&one["target"])),
                (None, Some(_)) => format!(": {}", text(&one["problem"])),
                _ if one["chosen"] == true => ": connecting".into(),
                _ => String::new(),
            };
            println!("  {}{state}", text(&one["share"]));
        }
        if all.count() == 0 {
            println!("  No drive is offered.");
        }
    })?;
    println!("Connect one with: unifi-remote drives mount <name>");
    Ok(())
}
