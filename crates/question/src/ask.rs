//! The question: who asks, why and for how long, Refuse, Allow, and the time that is left.

use crate::{
    button, column,
    desktop::{self, Place},
    label, on_hidden, say, window, words,
};
use gtk4::{
    AccessibleAnnouncementPriority, AccessibleRole, EventControllerKey, PropagationPhase, gdk,
    glib, prelude::*,
};
use share::{COUNTDOWN, FromWindow, Question, QuestionId, Reply, Silence};
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

/// A click or a key that was meant for what was there before must not answer.
const TOO_SOON: Duration = Duration::from_millis(600);
const LOOK_AGAIN: Duration = Duration::from_millis(100);
/// A screen that sleeps is woken after this, and then once a second.
const WAKE: Duration = Duration::from_secs(1);
/// When a screen reader says once more how long there is.
const REMIND: u64 = 10;

pub fn open(id: QuestionId, question: &Question, silence: Silence, behind_lock: bool) {
    let title = words::title(question);
    let details = words::details(question);
    let window = window(420);
    window.set_accessible_role(AccessibleRole::AlertDialog);
    let heading = label(&title);
    heading.add_css_class("title-3");
    let about = label(&details);
    let left = label(&words::silence(question, silence, COUNTDOWN.as_secs()));
    let bar = gtk4::ProgressBar::builder().fraction(1.0).build();
    // First, so that the keyboard comes to it first.
    let refuse = button("_Refuse");
    let allow = button("_Allow");
    let buttons = gtk4::Box::builder().spacing(10).homogeneous(true).build();
    buttons.append(&refuse);
    buttons.append(&allow);
    let all = column();
    all.append(&heading);
    all.append(&about);
    all.append(&left);
    all.append(&bar);
    all.append(&buttons);
    window.set_child(Some(&all));

    let shown = Rc::new(Cell::new(None::<Instant>));
    for (button, reply) in [(&refuse, Reply::Refuse), (&allow, Reply::Allow)] {
        let shown = shown.clone();
        button.connect_clicked(move |_| {
            if shown.get().is_some_and(|at| at.elapsed() >= TOO_SOON) {
                say(FromWindow::Answer(id, reply));
            }
        });
    }
    keys_wait(&window);
    desktop::place(&window, Place::Middle);
    // Whoever puts it away without an answer does not agree.
    let refuse = move || say(FromWindow::Answer(id, Reply::Refuse));
    window.connect_close_request(move |_| {
        refuse();
        glib::Propagation::Stop
    });
    on_hidden(&window, refuse);

    let question = question.clone();
    let looked = window.clone();
    let mut woken = Instant::now();
    glib::timeout_add_local(LOOK_AGAIN, move || {
        let Some(since) = shown.get() else {
            if behind_lock || desktop::is_seen(&looked) {
                shown.set(Some(Instant::now()));
                say(FromWindow::Shown(id));
                let text = format!("{title}. {details}. {}", left.text());
                looked.announce(&text, AccessibleAnnouncementPriority::High);
            } else if woken.elapsed() >= WAKE {
                woken = Instant::now();
                desktop::wake();
            }
            return glib::ControlFlow::Continue;
        };
        let rest = COUNTDOWN.saturating_sub(since.elapsed());
        bar.set_fraction(rest.as_secs_f64() / COUNTDOWN.as_secs_f64());
        let text = words::silence(&question, silence, rest.as_millis().div_ceil(1000) as u64);
        if text != left.text() {
            left.set_text(&text);
            if rest.as_secs() + 1 == REMIND {
                looked.announce(&text, AccessibleAnnouncementPriority::High);
            }
        }
        glib::ControlFlow::Continue
    });
}

/// Keys count only a moment after the person went to the window. It never takes the keyboard itself.
fn keys_wait(window: &gtk4::Window) {
    let since = Rc::new(Cell::new(Instant::now()));
    let active = since.clone();
    window.connect_is_active_notify(move |_| active.set(Instant::now()));
    let keys = EventControllerKey::new();
    keys.set_propagation_phase(PropagationPhase::Capture);
    keys.connect_key_pressed(move |_, _: gdk::Key, _, _| {
        if since.get().elapsed() < TOO_SOON {
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    window.add_controller(keys);
}
