//! A dialog that goes from step to step, with one button that goes on.

use adw::prelude::*;
use gtk::{AccessibleAnnouncementPriority, glib};
use std::{future::Future, rc::Rc};

#[derive(Clone)]
pub struct Sheet {
    pub dialog: adw::Dialog,
    steps: adw::NavigationView,
}

#[derive(Clone)]
pub struct Step {
    page: adw::NavigationPage,
    body: gtk::Box,
    problem: gtk::Label,
    pub next: gtk::Button,
    spinner: gtk::Spinner,
}

impl Sheet {
    pub fn new(title: &str) -> Self {
        let steps = adw::NavigationView::new();
        let dialog = adw::Dialog::builder()
            .title(title)
            .content_width(500)
            .content_height(600)
            .child(&steps)
            .build();
        Self { dialog, steps }
    }

    /// Shows the dialog over the window, with its first step.
    pub fn open(&self, over: &impl IsA<gtk::Widget>, step: &Step) {
        self.dialog.present(Some(over));
        self.go(step, true);
    }

    /// Goes to a step. From one that `stays` nobody goes back to what was before.
    pub fn go(&self, step: &Step, stays: bool) {
        if stays {
            self.steps.replace(std::slice::from_ref(&step.page));
        } else {
            self.steps.push(&step.page);
        }
        step.body.child_focus(gtk::DirectionType::TabForward);
    }

    pub fn back(&self) {
        self.steps.pop();
    }
}

impl Step {
    pub fn new(title: &str, words: &str, next: &str) -> Self {
        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .margin_top(12)
            .margin_bottom(24)
            .margin_start(18)
            .margin_end(18)
            .build();
        let problem = label("");
        problem.add_css_class("error");
        problem.set_visible(false);
        if !words.is_empty() {
            body.append(&label(words));
        }
        body.append(&problem);
        let spinner = gtk::Spinner::builder().visible(false).build();
        let next = gtk::Button::builder()
            .label(next)
            .css_classes(["suggested-action", "pill"])
            .build();
        let below = gtk::Box::builder()
            .spacing(12)
            .halign(gtk::Align::Center)
            .margin_top(12)
            .margin_bottom(18)
            .build();
        below.append(&next);
        below.append(&spinner);
        let clamp = adw::Clamp::builder().maximum_size(560).child(&body).build();
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&clamp)
            .build();
        let view = adw::ToolbarView::builder().content(&scrolled).build();
        view.add_top_bar(&adw::HeaderBar::new());
        view.add_bottom_bar(&below);
        let page = adw::NavigationPage::new(&view, title);
        Self {
            page,
            body,
            problem,
            next,
            spinner,
        }
    }

    pub fn add(&self, widget: &impl IsA<gtk::Widget>) {
        self.body.append(widget);
    }

    /// Rows under each other in one frame.
    pub fn rows(&self, title: &str, rows: &[&gtk::Widget]) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder().title(title).build();
        for row in rows {
            group.add(*row);
        }
        self.add(&group);
        group
    }

    /// Says what went wrong, also to a screen reader.
    pub fn fail(&self, words: &str) {
        self.problem.set_label(words);
        self.problem.set_visible(!words.is_empty());
        if !words.is_empty() {
            let high = AccessibleAnnouncementPriority::High;
            self.problem.announce(words, high);
        }
    }

    /// What the button does. It can be pressed again when that is done.
    pub fn on_next<F: Future<Output = ()> + 'static>(&self, work: impl Fn() -> F + 'static) {
        let step = self.clone();
        let work = Rc::new(work);
        self.next.connect_clicked(move |_| {
            let (step, work) = (step.clone(), work.clone());
            glib::spawn_future_local(async move {
                step.fail("");
                step.next.set_sensitive(false);
                step.spinner.start();
                step.spinner.set_visible(true);
                work().await;
                step.spinner.stop();
                step.spinner.set_visible(false);
                step.next.set_sensitive(true);
            });
        });
    }
}

pub fn label(words: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(words)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .xalign(0.0)
        .build()
}

/// A row to choose one of several texts from. The list shows them whole, however long they are.
pub fn choice(title: &str, texts: &[&str]) -> adw::ComboRow {
    let list = gtk::SignalListItemFactory::new();
    list.connect_setup(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let text = label("");
        text.set_hexpand(true);
        text.set_max_width_chars(40);
        let mark = gtk::Image::from_icon_name("object-select-symbolic");
        item.bind_property("selected", &mark, "opacity")
            .transform_to(|_, on: bool| Some(f64::from(u8::from(on))))
            .sync_create()
            .build();
        let both = gtk::Box::builder().spacing(12).build();
        both.append(&text);
        both.append(&mark);
        item.set_child(Some(&both));
    });
    list.connect_bind(|_, item| {
        let item = item.downcast_ref::<gtk::ListItem>();
        let text = item.and_then(|item| {
            let string = item.item().and_downcast::<gtk::StringObject>()?;
            let label = item.child()?.first_child().and_downcast::<gtk::Label>()?;
            Some((string.string(), label))
        });
        if let Some((text, label)) = text {
            label.set_label(&text);
        }
    });
    adw::ComboRow::builder()
        .title(title)
        .use_subtitle(true)
        .model(&gtk::StringList::new(texts))
        .list_factory(&list)
        .build()
}
