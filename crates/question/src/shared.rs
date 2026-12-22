//! Stays while a viewer sees the screen: says who, and stops it with one click.

use crate::{
    button, column,
    desktop::{self, Place},
    label, on_hidden, say, window, words,
};
use gtk4::{glib, prelude::*};
use share::{Asker, FromWindow, Notice, ToWindow};
use std::{sync::mpsc::Receiver, time::Duration};

const LOOK_AGAIN: Duration = Duration::from_millis(50);

pub fn open(asker: &Asker, from: Receiver<ToWindow>) {
    let name = words::name(asker);
    let sees = format!("{name} sees your screen");
    let controls = format!("{name} sees your screen and can use your mouse and keyboard");
    let window = window(320);
    let text = label(&sees);
    let site = label(&format!("From: {}", asker.site));
    let stop = button("_Stop sharing");
    stop.add_css_class("destructive-action");
    let back = button("_Take control back");
    back.set_visible(false);
    let all = column();
    all.append(&text);
    all.append(&site);
    all.append(&back);
    all.append(&stop);
    window.set_child(Some(&all));
    stop.connect_clicked(|_| say(FromWindow::Stop));
    back.connect_clicked(|_| say(FromWindow::RevokeControl));
    // It says that the screen is shared, so it does not go away while that is so.
    window.connect_close_request(|_| {
        say(FromWindow::Stop);
        glib::Propagation::Stop
    });
    desktop::place(&window, Place::Corner);
    let hidden = window.clone();
    on_hidden(&window, move || hidden.unminimize());
    glib::timeout_add_local(LOOK_AGAIN, move || {
        for message in from.try_iter() {
            let controlled = match message {
                ToWindow::Tell(Notice::Controlled { .. }) => true,
                ToWindow::Tell(Notice::ControlEnded) => false,
                _ => continue,
            };
            let now = if controlled { &controls } else { &sees };
            text.set_text(now);
            back.set_visible(controlled);
            window.announce(now, gtk4::AccessibleAnnouncementPriority::High);
        }
        glib::ControlFlow::Continue
    });
}
