//! Every way in, and what follows, against the invented servers.

use crate::common::{CONSOLE, ORGANIZATION, Setup, seconds};
use account::{
    Answer, Change, Ended, Error, Event, Kind, Method, Pin, Refreshed, Secret, Service, SignedOut,
    SiteId, Start, Step,
};
use mock_console::{Fault, Place, Reply, codes, names, seal::Shared};
use std::{fs, net::Ipv4Addr, thread, time::Instant};

const LOGIN: &str = "/auth/login";
const DOWNLOAD: &str = "/credential/download";
const HUB_CREDENTIAL: &str = "/api/v1/credential/";
const INFO: &str = "/identity/info";
const LAN_IMPORT: &str = "/identity/public_key";
const CLOUD_IMPORT: &str = "/public/credential/import";

fn code(error: &Error) -> &str {
    error.code().map_or("", |code| code.as_str())
}

// ---- Organizations ----

#[test]
fn an_organization_link_signs_in_and_the_credential_is_read() {
    let setup = Setup::new();
    let site = setup.organization();
    assert_eq!(site.0, ORGANIZATION);
    assert_eq!(
        setup.account.take_events(),
        [Event::SignedIn {
            site: site.clone(),
            other_person: false
        }]
    );
    let status = &setup.account.status()[0];
    assert_eq!(
        (status.name.as_str(), status.kind),
        ("Acme Test", Kind::Organization)
    );
    assert_eq!(status.person, "Pat Example");
    assert!(status.current && status.ended.is_none());
    use Service::*;
    assert_eq!(
        status.services,
        [Wifi, Vpn, Resources, Files, Wired, Inspection]
    );

    let services = setup.account.credential(&site).unwrap().services();
    // By a group above the person's own; the other site's group is not theirs, and the broken
    // entry took nothing along.
    let vpn: Vec<_> = services
        .vpn
        .iter()
        .map(|vpn| vpn.server.id.as_str())
        .collect();
    assert_eq!(vpn, ["v1"]);
    assert_eq!(
        services.vpn[0].client.private_key.expose(),
        "vpn-private-key-site-1-0001"
    );
    assert!(services.vpn[0].usable());
    assert_eq!(
        services.wifi[0].password.expose(),
        "wifi-password-5512-abcd"
    );
    assert_eq!(services.wifi[0].certificate.ca, "WIFI-CA-PEM");
    assert_eq!(services.resources.len(), 1);
    assert_eq!(services.inspection.unwrap().len(), 1);
    assert_eq!(services.drives[0].nas.smb.port, Some(445));

    // Only the public half goes up, and the app says what it is.
    let login = &setup.mock.seen(LOGIN)[0];
    assert_eq!(login.header("client-type"), "unifi-remote-linux");
    assert!(
        login
            .header("user-agent")
            .starts_with("unifi-remote-linux/")
    );
    let body = login.json();
    assert!(body["user_agent"].as_str().unwrap().contains("Linux"));
    assert!(!String::from_utf8_lossy(&login.body).contains("desktop-win"));
    assert_eq!(body["device_schema_version"], "2.3");
    assert_eq!(body["device"]["name"], "test-machine");
    assert!(body.get("password").is_none() && body.get("cloud_public_key").is_none());
}

#[test]
fn a_link_without_a_code_asks_for_it_and_a_wrong_one_can_be_corrected() {
    let setup = Setup::new();
    setup
        .mock
        .world(|world| world.organization.protocols = vec!["none"]);
    let link = setup.mock.world(|world| world.organization_link(false));
    assert_eq!(setup.account.sign_in(Start::Link(&link)), Ok(Step::Code));
    let answer = |code: &str| setup.account.answer(Answer::Code(&Secret::new(code)));
    assert_eq!(answer("12a4"), Err(Error::CodeForm));
    let wrong = answer("0000").unwrap_err();
    assert_eq!(code(&wrong), "CODE_CREDENTIAL_LINK_CODE_NOT_MATCH");
    assert_eq!(wrong.to_string(), "The code is wrong.");
    assert!(setup.account.status().is_empty());
    let right = setup.mock.world(|world| {
        let mut codes = world.organization.codes.values();
        codes.next().unwrap().clone()
    });
    assert!(matches!(answer(&right), Ok(Step::Done { .. })));
    assert_eq!(answer(&right), Err(Error::NoSignInWaiting));
}

#[test]
fn a_link_with_a_lookup_host_finds_the_hub_there() {
    let setup = Setup::new();
    let link = setup.mock.world(|world| world.organization_link_by_name());
    setup.done(Start::Link(&link));
    assert_eq!(
        setup.mock.seen("/domains/idps")[0].query("domain"),
        names::ORGANIZATION
    );
}

#[test]
fn a_directory_password_signs_in_and_can_be_corrected() {
    let setup = Setup::new();
    setup
        .mock
        .world(|world| world.organization.protocols = vec!["none", "delegated"]);
    let step = setup
        .account
        .sign_in(Start::Organization(" ACME-Test.ui.com "));
    let organization = "Acme Test".to_owned();
    assert_eq!(step, Ok(Step::Password { organization }));
    let answer = |username, password: &str| {
        setup.account.answer(Answer::Password {
            username,
            password: &Secret::new(password),
        })
    };
    assert_eq!(
        code(&answer("nobody", "x").unwrap_err()),
        "CODE_USER_NOT_EXIST"
    );
    let wrong = answer(names::PERSON, "wrong-password").unwrap_err();
    assert_eq!(wrong.to_string(), "The user name or password is wrong.");
    assert!(matches!(
        answer(names::PERSON, "Correct-Horse-7731"),
        Ok(Step::Done { .. })
    ));
    let body = setup.mock.seen(LOGIN).last().unwrap().json();
    assert_eq!(body["username"], names::PERSON);
    assert!(body.get("code").is_none() && body.get("id").is_none());
}

#[test]
fn a_browser_sign_in_takes_only_the_link_it_waits_for() {
    let setup = Setup::new();
    let back = setup.mock.world(|world| world.return_link());
    let answer = |link: &str| setup.account.answer(Answer::ReturnLink(&Secret::new(link)));
    // Nobody asked for it.
    assert_eq!(answer(&back), Err(Error::NoSignInWaiting));
    assert_eq!(
        setup.account.sign_in(Start::Link(&back)),
        Err(Error::NoSignInWaiting)
    );

    let start = || {
        setup
            .account
            .sign_in(Start::Organization(names::ORGANIZATION))
    };
    let Ok(Step::Browser { url, .. }) = start() else {
        panic!("a browser is needed");
    };
    assert_eq!(url, "https://idp.example/sso?request=abc");
    // From another hub.
    let other = back.replace(names::HUB, "evil-test.ui.direct");
    assert_eq!(answer(&other), Err(Error::OtherHub));
    // Too late.
    setup.pass(seconds(15 * 60 + 1));
    assert_eq!(answer(&back), Err(Error::NoSignInWaiting));
    assert!(
        setup.mock.seen(LOGIN).is_empty(),
        "nothing was sent for any of these"
    );

    start().unwrap();
    setup.pass(seconds(14 * 60));
    // The desktop hands the link over as any other.
    assert_eq!(setup.done(Start::Link(&back)).0, ORGANIZATION);
}

#[test]
fn only_an_https_address_is_given_to_the_browser() {
    let setup = Setup::new();
    for url in [
        "http://idp.example/",
        "file:///etc/passwd",
        "https://a b",
        "",
        "javascript:1",
    ] {
        setup
            .mock
            .world(|world| world.organization.sign_in_address = url.into());
        let step = setup
            .account
            .sign_in(Start::Organization(names::ORGANIZATION));
        assert!(matches!(step, Err(Error::Answer(..))), "{url}");
    }
}

#[test]
fn an_organization_by_invitation_says_so() {
    let setup = Setup::new();
    setup
        .mock
        .world(|world| world.organization.protocols = vec!["none"]);
    let start = |name| setup.account.sign_in(Start::Organization(name));
    assert_eq!(start(names::ORGANIZATION), Err(Error::InvitationOnly));
    assert_eq!(
        code(&start("nobody-here").unwrap_err()),
        "organization_not_found"
    );
    assert_eq!(start("not a name"), Err(Error::OrganizationName));
}

#[test]
fn a_hub_outside_the_allowed_domains_is_never_asked() {
    let setup = Setup::new();
    setup
        .mock
        .world(|world| world.organization.hub = "hub.evil.example".into());
    let step = setup
        .account
        .sign_in(Start::Organization(names::ORGANIZATION));
    assert_eq!(step, Err(Error::HostNotAllowed));
}

#[test]
fn a_failing_hub_is_left_alone_for_fifteen_seconds() {
    let setup = Setup::new();
    for fault in [Fault::Cut, Fault::Code(500, "CODE_UCS_ERROR".into())] {
        let link = setup.mock.world(|world| world.organization_link(true));
        setup.mock.fail(LOGIN, 1, fault);
        assert!(setup.account.sign_in(Start::Link(&link)).is_err());
        let seen = setup.mock.seen(LOGIN).len();
        let again = setup.account.sign_in(Start::Link(&link));
        assert_eq!(again, Err(Error::TryLater(15)));
        assert_eq!(setup.mock.seen(LOGIN).len(), seen);
        setup.pass(seconds(16));
        setup.done(Start::Link(&link));
    }
}

#[test]
fn every_import_error_has_words_and_keeps_nothing() {
    let setup = Setup::new();
    for known in codes::IMPORT {
        let link = setup.mock.world(|world| world.organization_link(true));
        setup.mock.fail(LOGIN, 1, Fault::Code(400, known.into()));
        let error = setup.account.sign_in(Start::Link(&link)).unwrap_err();
        assert_eq!(code(&error), known);
        let words = error.to_string();
        assert!(
            !words.contains("CODE_") && !words.contains("secret-in-message"),
            "{words}"
        );
    }
    for known in codes::LOOKUP {
        setup
            .mock
            .fail("/domains/idps", 1, Fault::Code(404, known.into()));
        let error = setup
            .account
            .sign_in(Start::Organization("acme-test"))
            .unwrap_err();
        assert_eq!(code(&error), known);
        assert!(!error.to_string().contains(known));
    }
    assert!(setup.account.status().is_empty());
}

#[test]
fn a_server_that_refuses_the_app_gets_its_own_error() {
    let setup = Setup::new();
    setup.mock.world(|world| world.only_vendor_app = true);
    let organization = setup.mock.world(|world| world.organization_link(true));
    let console = setup.mock.world(|world| world.console_link(|_| {}));
    for link in [organization, console] {
        let error = setup.account.sign_in(Start::Link(&link)).unwrap_err();
        assert!(
            matches!(error, Error::AppRefused { status: 403, .. }),
            "{error:?}"
        );
        assert!(
            error.to_string().contains("does not accept this app"),
            "{error}"
        );
    }
    // A sign-in that worked before is kept.
    setup.mock.world(|world| world.only_vendor_app = false);
    let site = setup.organization();
    setup.mock.world(|world| world.only_vendor_app = true);
    setup.pass(seconds(11));
    let error = setup.account.refresh(&site).unwrap_err();
    assert!(matches!(error, Error::AppRefused { .. }));
    assert!(setup.account.credential(&site).is_ok());
    let requests = setup.mock.seen("");
    let types: Vec<_> = requests
        .iter()
        .map(|seen| seen.header("client-type"))
        .collect();
    assert!(
        types.iter().all(|kind| *kind == "unifi-remote-linux"),
        "{types:?}"
    );
}

// ---- Single consoles ----

#[test]
fn a_console_link_imports_on_the_network_and_is_confirmed() {
    let setup = Setup::new();
    let site = setup.console();
    assert_eq!(site.0, CONSOLE);
    assert_eq!(setup.mock.seen(LAN_IMPORT).len(), 1);
    assert_eq!(setup.mock.seen(LAN_IMPORT)[0].place, Place::Console9443);
    assert!(setup.mock.seen(CLOUD_IMPORT).is_empty());
    assert!(setup.mock.world(|world| world.only_issued().confirmed));
    let services = setup.account.credential(&site).unwrap().services();
    assert_eq!(
        services.vpn[0].client.private_key.expose(),
        "vpn-private-key-desktop-0004"
    );
    assert_eq!(services.wifi[0].certificate.ca, "HOME-CA");
    assert_eq!(setup.account.status()[0].name, "Pat's Home");
}

#[test]
fn a_console_with_the_public_proxy_is_asked_on_port_443() {
    let setup = Setup::new();
    let link = setup
        .mock
        .world(|world| world.console_link(|invite| invite.features = 4));
    setup.done(Start::Link(&link));
    assert_eq!(setup.mock.seen(LAN_IMPORT)[0].place, Place::Console443);
}

#[test]
fn a_link_that_leaves_out_the_cloud_signs_in_on_the_network_only() {
    let setup = Setup::new();
    let link = || {
        let link = setup
            .mock
            .world(|world| world.console_link(|invite| invite.features = 7));
        // Real consoles announce the cloud and send neither `tek` nor `did`.
        let kept: Vec<&str> = link
            .split("%26")
            .filter(|part| !part.starts_with("tek%3D") && !part.starts_with("did%3D"))
            .collect();
        assert_eq!(kept.len(), link.split("%26").count() - 2);
        kept.join("%26")
    };
    setup.done(Start::Link(&link()));
    assert_eq!(setup.mock.seen(LAN_IMPORT).len(), 1);

    setup.mock.fail(INFO, 1, Fault::Cut);
    assert!(setup.account.sign_in(Start::Link(&link())).is_err());
    assert!(setup.mock.seen(CLOUD_IMPORT).is_empty());
}

#[test]
fn a_console_without_an_address_is_found_at_the_gateway() {
    let setup = Setup::new();
    setup
        .mock
        .set_consoles(vec![Ipv4Addr::new(10, 1, 1, 1), Ipv4Addr::new(10, 2, 2, 1)]);
    *setup.platform.gateways.lock().unwrap() =
        vec![Ipv4Addr::new(10, 1, 1, 1), Ipv4Addr::new(10, 2, 2, 1)];
    let link = setup
        .mock
        .world(|world| world.console_link(|invite| invite.address = None));
    setup.done(Start::Link(&link));
    assert_eq!(setup.mock.seen(INFO).len(), 2);
    assert_eq!(setup.mock.seen(LAN_IMPORT).len(), 1);
}

#[test]
fn a_console_out_of_reach_imports_through_the_cloud() {
    let setup = Setup::new();
    setup.mock.fail(INFO, 1, Fault::Cut);
    setup.console();
    let seen = setup.mock.seen(CLOUD_IMPORT);
    assert_eq!(
        (seen.len(), seen[0].json()["nca_env"].clone()),
        (1, "prd".into())
    );
    assert!(setup.mock.seen(LAN_IMPORT).is_empty());
    assert!(setup.mock.world(|world| world.only_issued().confirmed));
}

#[test]
fn another_console_at_the_address_gets_nothing() {
    let setup = Setup::new();
    let link = setup
        .mock
        .world(|world| world.console_link(|invite| invite.features = 0));
    setup
        .mock
        .world(|world| world.console_id = "std-someone-else".into());
    let error = setup.account.sign_in(Start::Link(&link)).unwrap_err();
    assert_eq!(error, Error::JoinNetwork(None));
    assert!(setup.mock.seen(LAN_IMPORT).is_empty());
}

#[test]
fn a_console_that_shows_only_the_hash_of_its_id_is_recognized() {
    let setup = Setup::new();
    let link = setup.mock.world(|world| {
        world.hashed_ids = true;
        world.console_schema = "2.0".into();
        world.console_link(|invite| invite.features = 0)
    });
    let site = setup.done(Start::Link(&link));
    assert_eq!(site.0, CONSOLE);
    let check = |id| {
        setup
            .account
            .check_console(&site, names::CONSOLE, id, false)
    };
    assert!(check(CONSOLE).is_ok());
    assert!(matches!(
        check("std-console-9999"),
        Err(Error::OtherConsole(_))
    ));
}

#[test]
fn a_credential_for_another_console_is_not_taken() {
    let setup = Setup::new();
    let link = setup.mock.world(|world| world.console_link(|_| {}));
    setup
        .mock
        .world(|world| world.console_id = "std-someone-else".into());
    // Not on the network, and the cloud gives what the link did not promise.
    assert_eq!(
        setup.account.sign_in(Start::Link(&link)),
        Err(Error::OtherWorkspace)
    );
    assert_eq!(setup.mock.seen(CLOUD_IMPORT).len(), 1);
    assert!(setup.mock.seen("/credential/confirm").is_empty());
    assert!(setup.account.status().is_empty());
}

#[test]
fn one_sign_in_runs_at_a_time_and_can_be_cancelled() {
    let setup = Setup::new();
    let link = setup.mock.world(|world| world.organization_link(true));
    setup.mock.fail(LOGIN, 1, Fault::Hang);
    thread::scope(|scope| {
        let running = scope.spawn(|| setup.account.sign_in(Start::Link(&link)));
        while setup.mock.seen(LOGIN).is_empty() {
            thread::yield_now();
        }
        assert_eq!(
            setup.account.sign_in(Start::Link(&link)),
            Err(Error::SignInRunning)
        );
        setup.account.cancel_sign_in();
        assert_eq!(running.join().unwrap(), Err(Error::Cancelled));
    });
    assert!(setup.account.status().is_empty());
    setup.done(Start::Link(&link));
}

#[test]
fn a_sign_in_cancelled_at_the_last_moment_is_not_kept() {
    let setup = Setup::new();
    let link = setup.mock.world(|world| world.organization_link(true));
    let account = setup.account.clone();
    let cancel = Box::new(move || account.cancel_sign_in());
    *setup.platform.at_the_clock.lock().unwrap() = Some(cancel);
    assert_eq!(
        setup.account.sign_in(Start::Link(&link)),
        Err(Error::Cancelled)
    );
    assert_eq!(setup.mock.world(|world| world.issued.len()), 1);
    assert!(setup.account.status().is_empty());
}

#[test]
fn a_late_answer_does_not_touch_a_new_sign_in() {
    let setup = Setup::new();
    let site = setup.organization();
    setup.pass(seconds(11));
    setup.mock.fail(HUB_CREDENTIAL, 1, Fault::Hang);
    thread::scope(|scope| {
        let old = scope.spawn(|| setup.account.refresh(&site));
        while setup.mock.seen(HUB_CREDENTIAL).is_empty() {
            thread::yield_now();
        }
        setup.organization();
        assert_eq!(old.join().unwrap(), Err(Error::Cancelled));
    });
    assert!(setup.account.status()[0].trouble.is_none());
    assert_eq!(setup.account.next_due(), Some(seconds(10)));
}

#[test]
fn a_link_that_names_a_network_never_uses_the_cloud() {
    let setup = Setup::new();
    let link = setup
        .mock
        .world(|world| world.console_link(|invite| invite.wifi = Some(names::WIFI.into())));
    setup.mock.fail(INFO, 1, Fault::Cut);
    let error = setup.account.sign_in(Start::Link(&link)).unwrap_err();
    assert_eq!(error, Error::JoinNetwork(Some(names::WIFI.into())));
    assert!(error.to_string().contains("Acme Office 5%"));
    assert!(setup.mock.seen(CLOUD_IMPORT).is_empty());
    // Nor when the console is there and the import fails.
    setup.account.network_changed();
    setup.mock.fail(LAN_IMPORT, 1, Fault::Cut);
    assert!(setup.account.sign_in(Start::Link(&link)).is_err());
    assert!(setup.mock.seen(CLOUD_IMPORT).is_empty());
    setup.mock.fail(INFO, 1, Fault::Cut);
    assert!(setup.account.sign_in(Start::Link(&link)).is_err());
    // An address that did not answer is left alone, until the network is another one.
    assert!(setup.account.sign_in(Start::Link(&link)).is_err());
    assert_eq!(setup.mock.seen(INFO).len(), 3);
    setup.account.network_changed();
    setup.done(Start::Link(&link));
}

#[test]
fn an_import_that_is_not_confirmed_is_not_kept() {
    let mut setup = Setup::new();
    let link = setup.mock.world(|world| world.console_link(|_| {}));
    setup.mock.fail("/credential/confirm", 1, Fault::Cut);
    let error = setup.account.sign_in(Start::Link(&link)).unwrap_err();
    assert_eq!(error, Error::Unreachable(names::CLOUD.into()));
    assert!(setup.account.status().is_empty());
    setup.restart();
    assert!(setup.account.status().is_empty());
}

#[test]
fn an_invitation_by_code_is_not_confirmed() {
    let setup = Setup::new();
    let link = setup.mock.world(|world| {
        world.console_link(|invite| (invite.by_code, invite.with_code) = (true, false))
    });
    assert_eq!(setup.account.sign_in(Start::Link(&link)), Ok(Step::Code));
    let code = setup
        .mock
        .world(|world| Secret::new(world.invites[0].code.as_str()));
    assert!(matches!(
        setup.account.answer(Answer::Code(&code)),
        Ok(Step::Done { .. })
    ));
    assert!(setup.mock.seen("/credential/confirm").is_empty());
}

#[test]
fn an_old_console_signs_in_without_being_confirmed() {
    for schema in ["2.0", ""] {
        let setup = Setup::new();
        setup
            .mock
            .world(|world| world.console_schema = schema.into());
        let link = setup
            .mock
            .world(|world| world.console_link(|invite| invite.features = 0));
        let site = setup.done(Start::Link(&link));
        assert!(!setup.mock.world(|world| world.only_issued().confirmed));
        assert_eq!(setup.mock.seen(LAN_IMPORT).len(), 1);
        let services = setup.account.credential(&site).unwrap().services();
        assert!(!services.vpn.is_empty());
    }
}

#[test]
fn a_console_of_an_organization_says_so() {
    let setup = Setup::new();
    let site = setup.console();
    setup.mock.world(|world| world.is_enterprise = true);
    let link = setup.mock.world(|world| world.console_link(|_| {}));
    let error = setup.account.sign_in(Start::Link(&link)).unwrap_err();
    assert_eq!(error, Error::MovedToOrganization);
    setup.pass(seconds(11));
    assert_eq!(
        setup.account.refresh(&site),
        Err(Error::MovedToOrganization)
    );
    let why = Ended::MovedToOrganization;
    assert_eq!(setup.ended(), [Event::Ended { site, why }]);
}

// ---- Certificates ----

#[test]
fn a_changed_certificate_is_refused_until_the_person_trusts_it() {
    let mut setup = Setup::new();
    let site = setup.console();
    setup
        .account
        .call_console(&site, Method::Get, "/proxy/users/x", None)
        .unwrap();
    let before = setup.mock.seen("").len();
    setup.mock.replace_console_certificate();
    setup.restart();
    setup.account.take_events();
    let call = |account: &account::Account| {
        account.call_console(&site, Method::Get, "/proxy/users/x", None)
    };
    let error = call(&setup.account).unwrap_err();
    let Error::CertificateChanged {
        address,
        known,
        offered,
    } = error.clone()
    else {
        panic!("{error:?}");
    };
    assert_ne!(known, offered);
    assert!(error.to_string().contains(&offered.to_string()));
    assert_eq!(setup.mock.seen("").len(), before, "nothing was sent");
    // Asked once, however often it is met.
    assert!(call(&setup.account).is_err());
    let events = setup.account.take_events();
    let asked = Event::CertificateChanged {
        console: CONSOLE.into(),
        address,
        known,
        offered: offered.clone(),
    };
    assert_eq!(events, [asked]);

    // Only the fingerprint that was shown is trusted.
    let shown_wrong = Pin::from_text(&"A".repeat(43)).unwrap();
    setup
        .account
        .trust_certificate(CONSOLE, address, &shown_wrong)
        .unwrap();
    assert!(call(&setup.account).is_err());
    setup
        .account
        .trust_certificate(CONSOLE, address, &offered)
        .unwrap();
    assert!(call(&setup.account).is_ok());
}

#[test]
fn a_changed_certificate_is_refused_during_an_import() {
    let setup = Setup::new();
    setup.console();
    setup.mock.replace_console_certificate();
    let link = setup
        .mock
        .world(|world| world.console_link(|invite| invite.features = 0));
    let error = setup.account.sign_in(Start::Link(&link)).unwrap_err();
    assert!(
        matches!(error, Error::CertificateChanged { .. }),
        "{error:?}"
    );
    assert_eq!(setup.mock.seen(LAN_IMPORT).len(), 1);
}

#[test]
fn the_right_certificate_without_its_key_is_refused() {
    let setup = Setup::new();
    let site = setup.console();
    setup.mock.steal_console_certificate();
    let before = setup.mock.seen("").len();
    let call = setup
        .account
        .call_console(&site, Method::Get, "/proxy/users/x", None);
    assert!(matches!(call, Err(Error::Unreachable(_))), "{call:?}");
    assert_eq!(setup.mock.seen("").len(), before);
}

#[test]
fn pins_that_cannot_be_read_are_not_taken_for_none() {
    let mut setup = Setup::new();
    let site = setup.console();
    fs::write(setup.files().join("pins"), "damaged").unwrap();
    setup.restart();
    let before = setup.mock.seen("").len();
    let call = |setup: &Setup| {
        setup
            .account
            .call_console(&site, Method::Get, "/proxy/users/x", None)
    };
    assert!(matches!(call(&setup), Err(Error::Storage(_))));
    assert_eq!(setup.mock.seen("").len(), before);
    setup.account.forget_certificates().unwrap();
    assert!(call(&setup).is_ok());
}

#[test]
fn a_name_needs_a_certificate_the_computer_trusts() {
    use account::{Accounts, MasterKey, Platform};
    use std::{io, net::TcpStream, sync::Arc, time::Duration};
    struct NoRoot(Arc<mock_console::Mock>);
    impl Platform for NoRoot {
        fn connect(&self, host: &str, port: u16, _: Duration) -> io::Result<TcpStream> {
            self.0.connect(host, port)
        }
    }
    let setup = Setup::new();
    let folder = setup.folder.join("other");
    let accounts = Accounts::new(folder, Arc::new(NoRoot(setup.mock.clone())));
    let key = MasterKey::generate().unwrap();
    let account = accounts
        .unlock(crate::common::CALLER, crate::common::OWNER, &key)
        .unwrap();
    let error = account
        .sign_in(Start::Organization("acme-test"))
        .unwrap_err();
    assert_eq!(error, Error::Untrusted(names::LOOKUP.into()));
    assert!(setup.mock.seen("").is_empty());
}

// ---- Signatures and encryption ----

#[test]
fn a_wrong_signature_is_refused() {
    let setup = Setup::new();
    let (organization, console) = (setup.organization(), setup.console());
    // The servers know other keys than the ones this device signs with.
    setup.mock.world(|world| {
        let keys: Vec<_> = world
            .issued
            .values()
            .map(|i| i.public_key.clone())
            .collect();
        for issued in world.issued.values_mut() {
            let other = keys.iter().find(|key| **key != issued.public_key).unwrap();
            issued.public_key = other.clone();
            issued.cloud_public_key = other.clone();
        }
    });
    setup.pass(seconds(11));
    for site in [&organization, &console] {
        let error = setup.account.refresh(site).unwrap_err();
        assert_eq!(code(&error), "CODE_UNAUTHORIZED");
        assert_eq!(setup.account.credential(site), Err(Error::SignInAgain));
    }
}

#[test]
fn the_vendors_zero_byte_fault_is_met_with_new_keys() {
    let setup = Setup::new();
    let shared = |shared, times| {
        setup
            .mock
            .world(|world| (world.shared, world.shared_for) = (shared, times));
    };
    // The whole secret is used, so a zero in front does no harm.
    shared(Shared::ZeroFirst, 1);
    setup.organization();
    assert_eq!(setup.mock.seen(LOGIN).len(), 1);
    // A server with the vendor's fault: the second try has other keys.
    shared(Shared::ZeroFirstShortened, 1);
    setup.organization();
    let seen = setup.mock.seen(LOGIN);
    assert_eq!(seen.len(), 3);
    assert_ne!(seen[1].json()["public_key"], seen[2].json()["public_key"]);
    // It is not tried forever.
    shared(Shared::ZeroFirstShortened, 9);
    let link = setup.mock.world(|world| world.organization_link(true));
    assert_eq!(
        setup.account.sign_in(Start::Link(&link)),
        Err(Error::Undecryptable)
    );
    assert_eq!(setup.mock.seen(LOGIN).len(), 5);
}

// ---- Keeping current ----

#[test]
fn a_refresh_brings_changes_and_keeps_its_pace() {
    let setup = Setup::new();
    for sign_in in [Setup::organization, Setup::console] {
        let site = sign_in(&setup);
        let refresh = || setup.account.refresh(&site).unwrap();
        assert_eq!(refresh(), Refreshed::TooSoon);
        setup.pass(seconds(11));
        assert_eq!(refresh(), Refreshed::Unchanged);
        assert_eq!(refresh(), Refreshed::TooSoon);
        setup.account.take_events();

        setup.mock.world(|world| {
            world.change(|world| {
                let organization = world.global.get_mut("organization").unwrap();
                organization["services"]["wifi"]["list"][0]["ssid"] = "Renamed".into();
                organization["services"]["vpn"]["list"][0]["groups"] = serde_json::json!([]);
                let console = world.global.get_mut("console").unwrap();
                console["wifi"]["ssid"] = "Renamed".into();
                world.user.get_mut("console").unwrap()["vpn_desktop"]["is_by_user"] = false.into();
            });
        });
        setup.pass(seconds(11));
        assert_eq!(refresh(), Refreshed::Updated);
        let changes = vec![
            (Service::Wifi, Change::Changed),
            (Service::Vpn, Change::Lost),
        ];
        let site = site.clone();
        assert_eq!(
            setup.account.take_events(),
            [Event::Changed {
                site: site.clone(),
                changes
            }]
        );
        // Put back for the other one.
        setup.mock.world(|world| {
            world.change(|world| {
                let organization = world.global.get_mut("organization").unwrap();
                organization["services"]["wifi"]["list"][0]["ssid"] = "Acme Office".into();
                organization["services"]["vpn"]["list"][0]["groups"] =
                    serde_json::json!(["group-top"]);
                world.global.get_mut("console").unwrap()["wifi"]["ssid"] = "Home".into();
                world.user.get_mut("console").unwrap()["vpn_desktop"]["is_by_user"] = true.into();
            });
        });
    }
}

#[test]
fn the_timer_refreshes_every_five_minutes_and_backs_off() {
    let setup = Setup::new();
    let site = setup.organization();
    let count = || setup.mock.seen(HUB_CREDENTIAL).len();
    setup.pass(seconds(10));
    setup.account.run_due();
    assert_eq!(count(), 1);
    assert_eq!(setup.account.next_due(), Some(seconds(300)));
    setup.pass(seconds(299));
    setup.account.run_due();
    assert_eq!(count(), 1);
    setup.pass(seconds(1));
    setup.account.run_due();
    assert_eq!(count(), 2);

    setup.mock.fail(HUB_CREDENTIAL, 99, Fault::Cut);
    setup.pass(seconds(300));
    for wait in [20, 40, 80, 160, 240, 240] {
        setup.account.run_due();
        assert_eq!(setup.account.next_due(), Some(seconds(wait)));
        assert_eq!(setup.account.refresh(&site), Ok(Refreshed::TooSoon));
        setup.pass(seconds(wait));
    }
    // An outage never ends a sign-in.
    let status = &setup.account.status()[0];
    assert!(status.ended.is_none() && status.trouble.is_some());
    assert!(setup.account.credential(&site).is_ok());
    setup.mock.heal();
    setup.account.network_changed();
    setup.account.run_due();
    assert!(setup.account.status()[0].trouble.is_none());
    assert_eq!(setup.account.next_due(), Some(seconds(300)));
}

#[test]
fn broken_answers_change_nothing() {
    let setup = Setup::new();
    let site = setup.organization();
    let before = setup.account.credential(&site).unwrap();
    let reply = |body: &str| {
        Fault::Reply(Reply {
            status: 200,
            body: body.into(),
        })
    };
    let raw = |text: &str| Fault::Raw(text.as_bytes().to_vec());
    for fault in [
        reply("<html>login to the WiFi</html>"),
        reply(r#"{"code":1}"#),
        reply(r#"{"code":1,"data":{"user_creds":"AAAA"}}"#),
        reply(r#"{"code":1,"data":{"global_creds":"AAAA","global_creds_version":9}}"#),
        raw("HTTP/1.1 200 OK\r\ncontent-length: 5\r\ncontent-length: 6\r\n\r\n{}"),
        raw("HTTP/1.1 200 OK\r\ncontent-length: 500\r\n\r\n{}"),
        raw("HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\nzz\r\n"),
        raw("SSH-2.0-OpenSSH\r\n\r\n"),
        Fault::Code(502, "CODE_SOMETHING_ELSE".into()),
    ] {
        setup.pass(seconds(300));
        setup.mock.fail(HUB_CREDENTIAL, 1, fault.clone());
        assert!(setup.account.refresh(&site).is_err(), "{fault:?}");
        assert_eq!(setup.account.credential(&site).unwrap(), before);
    }
    setup.mock.world(|world| world.chunked = true);
    setup.pass(seconds(300));
    assert_eq!(setup.account.refresh(&site), Ok(Refreshed::Unchanged));
}

#[test]
fn a_hub_cannot_turn_a_site_into_another() {
    let setup = Setup::new();
    let site = setup.organization();
    setup.mock.world(|world| {
        world.change(|world| {
            world.global.get_mut("organization").unwrap()["standard_id"] = "std-other".into();
        });
    });
    setup.pass(seconds(11));
    assert_eq!(setup.account.refresh(&site), Err(Error::OtherWorkspace));
    assert_eq!(setup.account.status().len(), 1);
}

#[test]
fn capabilities_are_reported_when_they_differ() {
    let setup = Setup::new();
    setup.organization();
    setup.account.run_due();
    assert!(setup.mock.seen("/device/capabilities").is_empty());
    setup
        .account
        .set_capabilities(vec!["screenshare".into()])
        .unwrap();
    setup.account.run_due();
    setup.account.run_due();
    assert_eq!(setup.mock.seen("/device/capabilities").len(), 1);
    let stored = setup
        .mock
        .world(|world| world.only_issued().capabilities.clone());
    assert_eq!(stored, ["screenshare"]);
    // At most every four hours.
    setup.account.set_capabilities(Vec::new()).unwrap();
    setup.account.run_due();
    assert_eq!(setup.mock.seen("/device/capabilities").len(), 1);
    setup.pass(seconds(4 * 60 * 60));
    setup.account.run_due();
    assert_eq!(setup.mock.seen("/device/capabilities").len(), 2);
}

#[test]
fn the_consoles_notice_refreshes_at_once() {
    let setup = Setup::new();
    let site = setup.console();
    thread::scope(|scope| {
        let listener = scope.spawn(|| setup.account.listen_to_console(&site));
        let wait = |ready: &dyn Fn() -> bool| {
            let start = Instant::now();
            while !ready() {
                assert!(start.elapsed() < seconds(20), "nothing happened");
                thread::yield_now();
            }
        };
        wait(&|| setup.mock.listening() == 1);
        setup.pass(seconds(11));
        setup.mock.notify(r#"{"event":"something_else"}"#);
        setup.mock.notify(r#"{"event":"ids_user_creds_update"}"#);
        wait(&|| setup.mock.seen(DOWNLOAD).len() == 1);
        setup.mock.hang_up();
        assert!(matches!(
            listener.join().unwrap(),
            Err(Error::Unreachable(_))
        ));
    });
}

// ---- The end of a sign-in ----

#[test]
fn an_organizations_sign_in_warns_ends_and_starts_again() {
    let mut setup = Setup::new();
    let site = setup.organization();
    setup.pass(seconds(11));
    setup.account.run_due();
    assert!(setup.account.status()[0].expires_at.is_some());
    setup.account.take_events();
    let soon = |minutes: u64| {
        setup.pass(seconds(minutes * 60));
        // Only the clock counts here.
        setup.mock.fail(HUB_CREDENTIAL, 1, Fault::Cut);
        setup.account.run_due();
        setup.account.run_due();
        let events = setup.account.take_events();
        events
            .into_iter()
            .filter_map(|event| match event {
                Event::ExpiresSoon { minutes, .. } => Some(minutes),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(soon(10 * 60 + 58), [0; 0]);
    assert_eq!(soon(2), [60]);
    assert_eq!(soon(39), [0; 0]);
    assert_eq!(soon(1), [20]);
    assert_eq!(soon(18), [0; 0]);
    // The end counts even before the timer has run.
    setup.pass(seconds(120));
    assert_eq!(setup.account.credential(&site), Err(Error::SignInAgain));
    setup.account.run_due();
    let ended = Event::Ended {
        site: site.clone(),
        why: Ended::Expired,
    };
    assert_eq!(setup.ended(), [ended]);

    setup.restart();
    let status = &setup.account.status()[0];
    assert_eq!(
        (status.name.as_str(), status.ended),
        ("Acme Test", Some(Ended::Expired))
    );
    assert_eq!(setup.account.refresh(&site), Err(Error::SignInAgain));
    assert_eq!(setup.account.next_due(), None);

    let step = setup.account.sign_in(Start::Again(&site));
    assert!(matches!(step, Ok(Step::Browser { .. })), "{step:?}");
    let back = setup.mock.world(|world| world.return_link());
    setup.done(Start::Link(&back));
    assert_eq!(setup.account.status().len(), 1);
    assert!(setup.account.credential(&site).is_ok());
}

#[test]
fn a_session_timeout_on_any_request_ends_the_sign_in_once() {
    let setup = Setup::new();
    let site = setup.organization();
    setup.account.take_events();
    let call = || {
        setup.account.call_hub(
            &site,
            Method::Get,
            "/proxy/ucs/public/user/api/v1/vpn/session/status",
            None,
        )
    };
    assert!(call().is_ok());
    setup.mock.fail(
        "/vpn/session",
        1,
        Fault::Code(401, codes::SESSION_TIMEOUT.into()),
    );
    assert_eq!(code(&call().unwrap_err()), codes::SESSION_TIMEOUT);
    assert_eq!(call(), Err(Error::SignInAgain));
    let why = Ended::Expired;
    assert_eq!(setup.ended(), [Event::Ended { site, why }]);
}

#[test]
fn every_code_that_makes_a_credential_useless_ends_it() {
    let setup = Setup::new();
    for known in codes::USELESS {
        for site in [setup.organization(), setup.console()] {
            setup.pass(seconds(11));
            setup.account.take_events();
            setup.mock.world(|world| {
                for issued in world.issued.values_mut() {
                    issued.ended = Some(known.into());
                }
            });
            let error = setup.account.refresh(&site).unwrap_err();
            assert_eq!(code(&error), known);
            assert_eq!(setup.ended().len(), 1, "{known}");
            assert_eq!(setup.account.credential(&site), Err(Error::SignInAgain));
            assert_eq!(
                setup
                    .account
                    .status()
                    .iter()
                    .filter(|s| s.site == site)
                    .count(),
                1
            );
        }
    }
}

#[test]
fn a_deactivated_person_is_out() {
    let setup = Setup::new();
    let site = setup.organization();
    setup.mock.world(|world| {
        world.change(|world| {
            world.user.get_mut("organization").unwrap()["user_status"] = "DEACTIVATED".into();
        });
    });
    setup.pass(seconds(11));
    assert_eq!(setup.account.refresh(&site), Err(Error::SignInAgain));
    let why = Ended::Deactivated;
    assert_eq!(setup.ended(), [Event::Ended { site, why }]);
}

#[test]
fn expired_but_working_only_warns() {
    let setup = Setup::new();
    let site = setup.console();
    setup.account.take_events();
    let fault = Fault::Code(400, codes::EXPIRED_BUT_WORKS.into());
    setup.mock.fail(DOWNLOAD, 2, fault);
    for _ in 0..2 {
        setup.pass(seconds(301));
        setup.account.run_due();
    }
    let warned = Event::ExpiredButWorks { site: site.clone() };
    assert_eq!(setup.account.take_events(), [warned]);
    assert!(setup.account.credential(&site).is_ok());
}

// ---- Signing out ----

#[test]
fn signing_out_tells_the_hub_and_leaves_nothing() {
    let setup = Setup::new();
    let site = setup.organization();
    let files = |setup: &Setup| {
        let entries = fs::read_dir(setup.files()).unwrap();
        let names = entries.map(|e| e.unwrap().file_name().into_string().unwrap());
        names.filter(|name| name.starts_with("site-")).count()
    };
    assert_eq!(files(&setup), 1);
    setup.account.take_events();
    assert_eq!(setup.account.sign_out(&site), Ok(SignedOut::Done));
    assert!(setup.mock.world(|world| world.issued.is_empty()));
    assert_eq!(files(&setup), 0);
    assert_eq!(
        setup.account.take_events(),
        [Event::SignedOut { site: site.clone() }]
    );
    assert_eq!(setup.account.credential(&site), Err(Error::UnknownSite));
    assert_eq!(setup.account.sign_out(&site), Err(Error::UnknownSite));
}

#[test]
fn a_sign_out_without_a_network_is_made_up_for_after_a_restart() {
    let mut setup = Setup::new();
    let site = setup.organization();
    setup.mock.fail(HUB_CREDENTIAL, 3, Fault::Cut);
    assert_eq!(setup.account.sign_out(&site), Ok(SignedOut::HubToldLater));
    assert!(setup.account.status().is_empty());
    assert_eq!(setup.account.next_due(), Some(seconds(15)));
    setup.pass(seconds(15));
    setup.account.run_due();
    assert_eq!(setup.mock.seen(HUB_CREDENTIAL).len(), 2);
    setup.restart();
    setup.account.run_due();
    assert!(!setup.mock.world(|world| world.issued.is_empty()));
    setup.account.network_changed();
    setup.account.run_due();
    assert!(setup.mock.world(|world| world.issued.is_empty()));
    assert_eq!(setup.account.next_due(), None);
    setup.restart();
    assert_eq!(setup.account.next_due(), None);
}

#[test]
fn a_credential_the_hub_forgot_counts_as_signed_out() {
    let setup = Setup::new();
    let site = setup.organization();
    setup.mock.world(|world| world.issued.clear());
    assert_eq!(setup.account.sign_out(&site), Ok(SignedOut::Done));
}

#[test]
fn a_console_is_signed_out_of_here_only_and_its_pin_goes() {
    let setup = Setup::new();
    let site = setup.console();
    assert_eq!(setup.account.sign_out(&site), Ok(SignedOut::HereOnly));
    // With the pin gone, the replaced console is a first contact.
    setup.mock.replace_console_certificate();
    setup.console();
    assert_eq!(setup.mock.seen(LAN_IMPORT).len(), 2);
}

#[test]
fn signing_out_stops_a_request_that_hangs() {
    let setup = Setup::new();
    let site = setup.organization();
    setup.pass(seconds(11));
    setup.mock.fail(HUB_CREDENTIAL, 1, Fault::Hang);
    thread::scope(|scope| {
        let refresh = scope.spawn(|| setup.account.refresh(&site));
        while setup.mock.seen(HUB_CREDENTIAL).is_empty() {
            thread::yield_now();
        }
        let start = Instant::now();
        // Status is not held up either.
        assert_eq!(setup.account.status().len(), 1);
        assert_eq!(setup.account.refresh(&site), Ok(Refreshed::Running));
        setup.account.sign_out(&site).unwrap();
        assert!(refresh.join().unwrap().is_err());
        assert!(start.elapsed() < seconds(10));
    });
    assert!(setup.account.status().is_empty());
}

// ---- Several sites, storage ----

#[test]
fn several_sites_live_side_by_side() {
    let mut setup = Setup::new();
    let (organization, console) = (setup.organization(), setup.console());
    let current = |setup: &Setup| {
        let status = setup.account.status();
        let current: Vec<_> = status.into_iter().filter(|s| s.current).collect();
        assert_eq!(current.len(), 1);
        current[0].site.clone()
    };
    assert_eq!(current(&setup), console);
    setup.account.set_current(&organization).unwrap();
    setup.restart();
    assert_eq!(setup.account.status().len(), 2);
    assert_eq!(current(&setup), organization);
    let missing = SiteId("std-missing".into());
    assert_eq!(setup.account.set_current(&missing), Err(Error::UnknownSite));
    setup.account.sign_out(&organization).unwrap();
    assert_eq!(current(&setup), console);

    // The same site as someone else.
    setup.account.take_events();
    setup.mock.world(|world| {
        world.user.get_mut("console").unwrap()["user_id"] = "user-0002".into();
    });
    setup.console();
    let expected = Event::SignedIn {
        site: console,
        other_person: true,
    };
    assert_eq!(setup.account.take_events(), [expected]);
    assert_eq!(setup.account.status().len(), 1);
}

#[test]
fn the_fingerprint_is_random_and_stays() {
    let mut setup = Setup::new();
    setup.organization();
    setup.restart();
    setup.console();
    let seen: Vec<_> = [LOGIN, LAN_IMPORT]
        .iter()
        .map(|path| setup.mock.seen(path)[0].json()["device"]["fingerprint"].clone())
        .collect();
    assert_eq!(seen[0], seen[1]);
    assert_eq!(seen[0].as_str().unwrap().len(), 128);
    let other = Setup::new();
    other.organization();
    assert_ne!(
        other.mock.seen(LOGIN)[0].json()["device"]["fingerprint"],
        seen[0]
    );
}

#[test]
fn one_damaged_file_leaves_the_other_sites() {
    let mut setup = Setup::new();
    setup.organization();
    setup.console();
    let mut files: Vec<_> = fs::read_dir(setup.files())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("site-")
        })
        .collect();
    let mut bytes = fs::read(&files[0]).unwrap();
    bytes[40] ^= 1;
    fs::write(files.remove(0), bytes).unwrap();
    setup.restart();
    assert_eq!(setup.account.status().len(), 1);
    assert_eq!(setup.account.unreadable(), 1);
}

#[test]
fn a_wrong_key_opens_nothing_and_harms_nothing() {
    let mut setup = Setup::new();
    let site = setup.organization();
    setup.accounts.lock(crate::common::OWNER);
    assert_eq!(setup.account.credential(&site), Err(Error::UnknownSite));
    let wrong = account::MasterKey::generate().unwrap();
    let refused = setup
        .accounts
        .unlock(crate::common::CALLER, crate::common::OWNER, &wrong);
    assert!(matches!(refused.err(), Some(Error::Storage(_))));
    setup.restart();
    assert!(setup.account.credential(&site).is_ok());
}

#[test]
fn a_vpn_session_is_kept_encrypted_and_goes_with_the_sign_in() {
    let mut setup = Setup::new();
    let site = setup.organization();
    let session = Secret::new("session-of-the-vpn");
    setup
        .account
        .set_vpn_session(&site, Some(session.clone()))
        .unwrap();
    setup.pass(seconds(301));
    setup.account.refresh(&site).unwrap();
    setup.restart();
    let kept = setup.account.vpn_session(&site).unwrap();
    assert!(kept.is_some_and(|kept| kept.expose() == session.expose()));
    for file in std::fs::read_dir(setup.files()).unwrap().flatten() {
        let bytes = std::fs::read(file.path()).unwrap_or_default();
        let found = bytes.windows(18).any(|part| part == b"session-of-the-vpn");
        assert!(!found, "{file:?}");
    }
    setup.account.sign_out(&site).unwrap();
    assert!(setup.account.vpn_session(&site).is_err());
}
