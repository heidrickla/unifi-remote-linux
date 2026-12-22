//! The commands for a site's certificate authority.

use super::{
    CertificateTask, Done,
    client::{Client, each_site},
};
use crate::{
    ask::yes,
    words::{self, text},
};
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal},
    path::Path,
};

pub(super) fn certificate(control: &Path, what: Option<CertificateTask>) -> Done {
    let mut client = Client::connect(control)?;
    match what {
        None => each_site(&mut client, |site| {
            let all = site["certificates"].as_array().into_iter().flatten();
            for one in all.clone() {
                show_certificate(one);
                match one["installed"] == true {
                    true => println!("  It is installed."),
                    false => println!(
                        "  It is not installed. To install it: unifi-remote certificate install"
                    ),
                }
            }
            if all.count() == 0 {
                println!("  It offers no certificate.");
            }
        }),
        Some(CertificateTask::Install { at }) => {
            let site = client.site(at.site.as_deref(), at.whose)?;
            let all = site["certificates"].as_array().into_iter().flatten();
            let new: Vec<_> = all.filter(|one| one["installed"] != true).collect();
            if new.is_empty() {
                println!("There is nothing to install.");
            }
            for one in new {
                show_certificate(one);
                println!("  {}", text(&one["meaning"]));
                println!("  {}", text(&one["limits"]));
                if !io::stdin().is_terminal() {
                    return Err(
                        "Installing it takes a person who looks at it, in a terminal.".into(),
                    );
                }
                if !yes("Install it?", false)? {
                    println!("It was not installed.");
                    continue;
                }
                client.have(
                    json!({"command": "certificateInstall", "site": site["site"],
                    "sha256": one["sha256"], "computer": at.whose.computer}),
                )?;
                println!(
                    "It is installed. It goes when you sign out, or with: unifi-remote certificate remove"
                );
            }
            Ok(())
        }
        Some(CertificateTask::Remove { at }) => {
            let site = client.site(at.site.as_deref(), at.whose)?;
            client.have(json!({"command": "certificateRemove", "site": site["site"],
                "computer": at.whose.computer}))?;
            println!(
                "No certificate of {} is installed any more.",
                text(&site["name"])
            );
            Ok(())
        }
    }
}

fn show_certificate(one: &Value) {
    for (name, value) in words::certificate(one) {
        println!("  {name}: {value}");
    }
}
