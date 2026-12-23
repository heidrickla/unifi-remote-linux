//! The settings window and the tray icon of an unofficial UniFi app for Linux. All they do goes
//! through the control sockets that docs/control.md describes.

mod account;
mod app;
mod model;
mod remote;
mod services;
mod set_up;
mod sheet;
mod sign_in;
mod tray;
mod view;

use adw::prelude::*;
use app::App;
use gtk::{gio, glib};
use services::Place;
use std::{cell::RefCell, path::PathBuf, process::Command, rc::Rc, sync::LazyLock};

const APP: &str = "org.unifi-remote-linux.Window";
/// As in the app menu, where nothing else says that this is not Ubiquiti's.
const NAME: &str = "Unofficial UniFi Remote";

/// Where this program is, asked for once at the start: after an update the system calls the file
/// of a program that still runs deleted, and the new one has its place.
static PROGRAM: LazyLock<PathBuf> =
    LazyLock::new(|| std::env::current_exe().unwrap_or_else(|_| "unifi-remote-window".into()));

fn main() -> glib::ExitCode {
    LazyLock::force(&PROGRAM);
    let mut place = Place {
        remote: "/run/unifi-remote-agent/control".into(),
        sign_ins: connect::CONTROL.into(),
    };
    let mut icon = false;
    let mut rest = Vec::new();
    let mut arguments = std::env::args();
    while let Some(argument) = arguments.next() {
        let mut path = || PathBuf::from(arguments.next().unwrap_or_default());
        match argument.as_str() {
            "--tray" => icon = true,
            "--control" => place.remote = path(),
            "--connect-control" => place.sign_ins = path(),
            _ => rest.push(argument),
        }
    }
    if icon {
        return match tray::run(place) {
            Ok(()) => glib::ExitCode::SUCCESS,
            Err(problem) => {
                eprintln!("{problem}");
                glib::ExitCode::FAILURE
            }
        };
    }
    window(place, &rest)
}

fn window(place: Place, arguments: &[String]) -> glib::ExitCode {
    let application = adw::Application::builder()
        .application_id(APP)
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();
    let open: Rc<RefCell<Option<Rc<App>>>> = Rc::default();
    let show = {
        let open = open.clone();
        move |application: &adw::Application| {
            let app = open.borrow().clone();
            let app = app.unwrap_or_else(|| {
                let app = App::new(application, place.clone());
                let gone = open.clone();
                app.window.connect_destroy(move |_| drop(gone.take()));
                open.replace(Some(app.clone()));
                show_icon(&place);
                app
            });
            app.window.present();
            app
        }
    };
    application.connect_startup(move |application| {
        let action = |name: &str, act: fn(&App)| {
            let open = open.clone();
            let action = gio::ActionEntry::builder(name);
            action
                .activate(move |_: &adw::Application, _, _| {
                    if let Some(app) = &*open.borrow() {
                        act(app);
                    }
                })
                .build()
        };
        application.add_action_entries([
            action("about", App::about),
            action("quit", |app| app.window.close()),
        ]);
        application.set_accels_for_action("app.quit", &["<Control>q", "<Control>w"]);
    });
    let shown = show.clone();
    application.connect_activate(move |application| drop(shown(application)));
    application.connect_open(move |application, links, _| {
        let app = show(application);
        for link in links {
            app.take_link(link.uri().into());
        }
    });
    application.run_with_args(arguments)
}

/// The icon starts with the desktop session. After installing there has not been one yet.
fn show_icon(place: &Place) {
    let started = Command::new(&*PROGRAM)
        .args(["--tray", "--control"])
        .arg(&place.remote)
        .spawn();
    if let Err(error) = started {
        eprintln!("the tray icon could not be started: {error}");
    }
}
