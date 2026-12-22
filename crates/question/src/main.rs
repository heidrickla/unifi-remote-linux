//! The windows of screen sharing on the person's desktop: the question whether somebody may see or
//! control the screen, and the one that says who does and stops it.
//!
//! It reads one JSON message a line, `share::ToWindow`, and answers with `share::FromWindow`. The
//! first message says which of the two windows it is, and it ends when its input does. The rules and
//! the clock that counts are the service's: this only shows and is clicked on.
//!
//! The windows go through X11, also on Wayland: only there can a program ask to stay above the others,
//! on every workspace, without taking the keyboard.

mod ask;
mod desktop;
mod shared;
mod words;

use gtk4::{gdk, glib, prelude::*};
use share::{FromWindow, Notice, ToWindow};
use std::{
    io::{self, Write},
    process::ExitCode,
    sync::mpsc,
};

/// The screen is locked, so nobody can see the question, and what is behind it stays locked.
const BEHIND_LOCK: &str = "--behind-lock";
/// Only says whether windows can be opened here.
const CHECK: &str = "--check";

fn main() -> ExitCode {
    // SAFETY: no other thread runs yet.
    unsafe { std::env::set_var("GDK_BACKEND", "x11") };
    let argument = std::env::args().nth(1);
    if let Err(error) = gtk4::init() {
        eprintln!("no window can be opened: {error}");
        return ExitCode::FAILURE;
    }
    if argument.as_deref() == Some(CHECK) {
        return ExitCode::SUCCESS;
    }
    let mut first = String::new();
    let read = io::stdin().read_line(&mut first);
    let first = read.ok().and_then(|_| serde_json::from_str(&first).ok());
    let (to, from) = mpsc::channel();
    match first {
        Some(ToWindow::Ask {
            id,
            question,
            silence,
        }) => ask::open(
            id,
            &question,
            silence,
            argument.as_deref() == Some(BEHIND_LOCK),
        ),
        Some(ToWindow::Tell(Notice::Shared { asker, .. })) => shared::open(&asker, from),
        _ => {
            eprintln!("this is started by unifi-remote-agent session");
            return ExitCode::FAILURE;
        }
    }
    let main = glib::MainLoop::new(None, false);
    let end = main.clone();
    std::thread::spawn(move || {
        for line in io::stdin().lines().map_while(Result::ok) {
            if let Ok(message) = serde_json::from_str::<ToWindow>(&line) {
                let _ = to.send(message);
            }
        }
        end.quit();
    });
    main.run();
    ExitCode::SUCCESS
}

fn say(what: FromWindow) {
    let line = serde_json::to_string(&what).unwrap_or_default();
    // Whoever started this is gone, and so is the reason for the window.
    if writeln!(io::stdout(), "{line}").is_err() {
        std::process::exit(1);
    }
}

/// A label that wraps, for text that comes in part from the viewer.
fn label(text: &str) -> gtk4::Label {
    gtk4::Label::builder()
        .label(text)
        .wrap(true)
        .wrap_mode(gtk4::pango::WrapMode::WordChar)
        .max_width_chars(44)
        .xalign(0.0)
        .build()
}

/// Without a button to put the window out of sight.
fn window(width: i32) -> gtk4::Window {
    let bar = gtk4::HeaderBar::builder()
        .decoration_layout(":close")
        .build();
    gtk4::Window::builder()
        .title("Screen sharing")
        .titlebar(&bar)
        .default_width(width)
        .resizable(false)
        .build()
}

/// The keyboard can still put it out of sight.
fn on_hidden(window: &gtk4::Window, act: impl Fn() + 'static) {
    let toplevel = window.surface().and_downcast::<gdk::Toplevel>();
    if let Some(toplevel) = toplevel {
        toplevel.connect_state_notify(move |toplevel| {
            if toplevel.state().contains(gdk::ToplevelState::MINIMIZED) {
                act();
            }
        });
    }
}

fn button(text: &str) -> gtk4::Button {
    gtk4::Button::builder()
        .label(text)
        .use_underline(true)
        .hexpand(true)
        .build()
}

fn column() -> gtk4::Box {
    gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(10)
        .margin_top(18)
        .margin_bottom(18)
        .margin_start(18)
        .margin_end(18)
        .build()
}
