//! Nothing secret reaches a log, an error or a debug print. The logger sees the other tests as well,
//! which print no secrets either.

use crate::common::{Setup, seconds};
use account::{Answer, Method, Secret, Start};
use log::{LevelFilter, Log, Metadata, Record};
use mock_console::{Fault, Reply, codes, names};
use std::{fmt::Debug, sync::Mutex};

static PRINTED: Mutex<String> = Mutex::new(String::new());

struct Everything;

impl Log for Everything {
    fn enabled(&self, _: &Metadata) -> bool {
        true
    }

    fn log(&self, record: &Record) {
        let mut printed = PRINTED.lock().unwrap();
        printed.push_str(&format!("{} {}\n", record.target(), record.args()));
    }

    fn flush(&self) {}
}

fn print<T: Debug, E: Debug + ToString>(result: Result<T, E>) {
    let text = match result {
        Ok(value) => format!("{value:?}\n"),
        Err(error) => format!("{error:?} {}\n", error.to_string()),
    };
    PRINTED.lock().unwrap().push_str(&text);
}

#[test]
fn nothing_secret_is_printed() {
    log::set_logger(&Everything).unwrap();
    log::set_max_level(LevelFilter::Trace);
    let mut setup = Setup::new();
    let mut given = Vec::new();

    // Every way in, first with something wrong.
    for (path, fault) in [
        (
            "/auth/login",
            Fault::Code(400, "CODE_CREDENTIAL_LINK_EXPIRED".into()),
        ),
        ("/auth/login", Fault::Cut),
        (
            "/identity/public_key",
            Fault::Code(400, "CODE_SOMETHING_NEW".into()),
        ),
        ("/credential/confirm", Fault::Cut),
    ] {
        let organization = setup.mock.world(|world| world.organization_link(true));
        let console = setup.mock.world(|world| world.console_link(|_| {}));
        setup.mock.fail(path, 1, fault);
        for link in [&organization, &console] {
            print(account::Link::parse(link));
            print(setup.account.sign_in(Start::Link(link)));
            print(setup.account.sign_in(Start::Link(&format!("{link}%"))));
        }
        given.extend([organization, console]);
        setup.pass(seconds(20));
    }
    setup
        .mock
        .world(|world| world.organization.protocols = vec!["delegated"]);
    print(
        setup
            .account
            .sign_in(Start::Organization(names::ORGANIZATION)),
    );
    for password in ["wrong-password-1234", "Correct-Horse-7731"] {
        let password = Secret::new(password);
        let username = names::PERSON;
        let answer = Answer::Password {
            username,
            password: &password,
        };
        print::<_, String>(Ok(answer));
        print(setup.account.answer(answer));
    }
    given.push("wrong-password-1234".into());

    // Answers that repeat what they were sent, or hold secrets in the wrong form.
    let sites: Vec<_> = setup.account.status().into_iter().map(|s| s.site).collect();
    assert_eq!(sites.len(), 2);
    let leak = "leaked-in-an-answer-5150";
    given.extend([leak.to_owned(), "secret-in-message-1234".into()]);
    for body in [
        format!(r#"{{"code":"{leak}","msg":"{leak}"}}"#),
        format!(r#"{{"code":1,"data":"{leak}"}}"#),
        format!("{{\"{leak}"),
    ] {
        for site in &sites {
            setup.pass(seconds(301));
            let reply = Fault::Reply(Reply {
                status: 400,
                body: body.clone(),
            });
            setup.mock.fail("/credential/", 1, reply);
            print(setup.account.refresh(site));
            print(setup.account.call_hub(
                site,
                Method::Get,
                "/proxy/ucs/public/user/api/v1/x",
                None,
            ));
        }
    }
    for site in &sites {
        print(setup.account.credential(site));
        print(
            setup
                .account
                .call_console(site, Method::Get, "/proxy/users/x", None),
        );
        print(setup.account.refresh(site));
    }
    setup.restart();
    print::<_, String>(Ok(setup.account.status()));
    let fault = Fault::Code(400, codes::USELESS[0].into());
    setup.mock.fail("/credential/", 1, fault);
    for site in &sites {
        setup.pass(seconds(301));
        print(setup.account.refresh(site));
        print(setup.account.sign_out(site));
    }
    print::<_, String>(Ok(setup.account.take_events()));
    print::<_, String>(Ok(&setup.key));

    let mut secrets = setup.mock.world(|world| world.secrets());
    secrets.extend(given);
    for request in setup.mock.seen("") {
        for header in ["x-identity-sig", "cookie", "x-csrf-token"] {
            secrets.push(request.header(header).to_owned());
        }
        if let Some(sig) = request.json()["sig"].as_str() {
            secrets.push(sig.into());
        }
    }
    secrets.retain(|secret| !secret.is_empty());
    let printed = PRINTED.lock().unwrap();
    assert!(
        printed.contains("HTTP 200") && printed.contains("Pat Example"),
        "it was watching"
    );
    assert!(secrets.len() > 40, "{}", secrets.len());
    for secret in secrets {
        assert!(!printed.contains(&secret), "{secret} was printed");
    }
}
