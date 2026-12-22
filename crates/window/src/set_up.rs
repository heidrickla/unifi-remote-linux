//! Setting Remote Desktop up, and its connection password: the questions of `unifi-remote setup`,
//! with its words and its plan.

use crate::{
    app::App,
    remote::monitors,
    services::{Done, Stopped, carry_out},
    sheet::{Sheet, Step, choice, label},
};
use adw::prelude::*;
use gtk::gio;
use proto::Secret;
use source::View;
use std::{cell::RefCell, rc::Rc};
use unifi_remote_agent::{
    setup::{self, Password, Wanted, checked_code, own_password, plan},
    words,
};

/// The rows that ask for a connection password.
#[derive(Clone)]
struct PasswordRows {
    who: adw::ComboRow,
    typed: [adw::PasswordEntryRow; 2],
    /// Before the two ways to have one, there is the way to leave things as they are.
    optional: bool,
}

impl PasswordRows {
    fn new(none: Option<&str>) -> Self {
        let ways: Vec<_> = none.into_iter().chain(words::PASSWORDS).collect();
        let who = choice("Password", &ways);
        let typed = ["New password", "The same again"].map(|title| {
            let row = adw::PasswordEntryRow::builder().title(title);
            row.visible(false).build()
        });
        let rows = Self {
            who,
            typed,
            optional: none.is_some(),
        };
        let shown = rows.clone();
        rows.who.connect_selected_notify(move |_| {
            let own = shown.chosen() == 2;
            shown.typed.iter().for_each(|row| row.set_visible(own));
        });
        rows
    }

    /// 0 to leave it, 1 to have one made, 2 to type one.
    fn chosen(&self) -> u32 {
        self.who.selected() + u32::from(!self.optional)
    }

    fn add_to(&self, step: &Step, title: &str) {
        let [first, second] = &self.typed;
        let rows = [
            self.who.upcast_ref(),
            first.upcast_ref(),
            second.upcast_ref(),
        ];
        let group = step.rows(title, &rows);
        group.set_description(Some(&format!(
            "{} {}",
            words::PASSWORD_WHY,
            words::PASSWORD_RULE
        )));
    }

    fn read(&self) -> Result<Password, String> {
        match self.chosen() {
            0 => Ok(Password::Keep),
            1 => Ok(Password::Generate(None)),
            _ => {
                let [first, second] = self.typed.each_ref().map(|row| row.text());
                if first != second {
                    return Err(words::PASSWORDS_DIFFER.into());
                }
                own_password(first.into())
            }
        }
    }
}

pub fn open(app: &Rc<App>) {
    let sheet = Sheet::new("Set Up Remote Desktop");
    let first = Step::new("Set Up Remote Desktop", words::PURPOSE, "Next");
    let current = app.current();

    let code = adw::EntryRow::builder().title("Setup code or link").build();
    let group = first.rows("", &[code.upcast_ref()]);
    group.set_description(Some(words::CODE_FROM));

    let sources = choice("Viewers see", &words::SOURCES.map(|(_, text)| text));
    let views = monitors(&app.monitors(), &View::Primary);
    let texts: Vec<_> = views.iter().map(|(text, _)| text.as_str()).collect();
    let starts = choice("The desktop starts with", &texts);
    let modes = choice("Viewers can", &words::MODES.map(|(_, text)| text));
    first.rows(
        "",
        &[
            sources.upcast_ref(),
            starts.upcast_ref(),
            modes.upcast_ref(),
        ],
    );
    let shown = starts.clone();
    sources.connect_selected_notify(move |row| shown.set_visible(row.selected() != 2));

    let none = match current.password {
        true => "Keep the one that is set",
        false => "None",
    };
    let password = PasswordRows::new(Some(none));
    password.add_to(&first, "Connection Password");
    let at_boot = adw::SwitchRow::builder()
        .title("Start with the computer")
        .active(true)
        .build();
    first.rows("", &[at_boot.upcast_ref()]);

    let window = app.window.clone();
    let (app, to, step) = (app.clone(), sheet.clone(), first.clone());
    let begin = first.next.clone();
    code.connect_entry_activated(move |_| begin.emit_clicked());
    first.on_next(move || {
        let wanted = checked_code(code.text().into()).and_then(|code| {
            Ok(Wanted {
                pair: Some(Some(code)),
                source: words::SOURCES[sources.selected() as usize].0,
                monitor: views[starts.selected() as usize].1.clone(),
                view_only: words::MODES[modes.selected() as usize].0,
                password: password.read()?,
                at_boot: at_boot.is_active(),
                // It belongs to the UniFi account, on the other page.
                sharing: None,
            })
        });
        match wanted {
            // How things are may have changed since the questions were asked.
            Ok(wanted) => confirm(&app, &to, &step, plan(&app.current(), wanted)),
            Err(problem) => step.fail(&problem),
        }
        async {}
    });
    sheet.open(&window, &first);
}

/// What the service answers when a setup code is of no use.
const OTHER_CODE: [&str; 5] = [
    "badCode",
    "codeRefused",
    "wrongDevice",
    "tooManyTries",
    "noCode",
];

/// Shows everything that will change, and changes it only after a yes.
fn confirm(app: &Rc<App>, sheet: &Sheet, first: &Step, steps: Vec<setup::Step>) {
    let step = Step::new("This Will Be Done", "", "Go Ahead");
    let list = adw::PreferencesGroup::new();
    for one in &steps {
        let row = adw::ActionRow::builder().use_markup(false).build();
        row.set_title(&one.to_string());
        list.add(&row);
    }
    step.add(&list);
    step.add(&label("An administrator of this computer has to agree."));
    let left = Rc::new(RefCell::new((steps, Done::default())));
    let (app, to, this, first) = (app.clone(), sheet.clone(), step.clone(), first.clone());
    step.on_next(move || {
        let (app, sheet, step, first) = (app.clone(), to.clone(), this.clone(), first.clone());
        let left = left.clone();
        async move {
            let (steps, done) = left.take();
            match work(&app, steps, done).await {
                Ok(done) => finished(&sheet, done),
                Err(stopped) if stopped.problem.is("passwordRequired") => {
                    ask_password(&app, &sheet, words::PASSWORD_ASKED, stopped.rest);
                }
                // Another code is needed, which the first step asks for.
                Err(Stopped { problem, .. }) if OTHER_CODE.contains(&problem.code.as_str()) => {
                    sheet.back();
                    first.fail(&problem.words);
                }
                Err(stopped) => {
                    step.fail(&stopped.problem.words);
                    left.replace((stopped.rest, stopped.done));
                }
            }
            app.look_at_boot();
        }
    });
    sheet.go(&step, false);
}

async fn work(app: &App, steps: Vec<setup::Step>, done: Done) -> Result<Done, Stopped> {
    let place = app.place.clone();
    let working = gio::spawn_blocking(move || carry_out(&place, steps, done));
    working.await.unwrap_or_else(|_| {
        Err(Stopped {
            problem: "This program failed. Close this and try again."
                .to_owned()
                .into(),
            done: Done::default(),
            rest: Vec::new(),
        })
    })
}

/// Sets, or changes, the connection password.
pub fn password(app: &Rc<App>) {
    let sheet = Sheet::new("Connection Password");
    sheet.dialog.present(Some(&app.window));
    ask_password(app, &sheet, "", Vec::new());
}

/// Asks for a password, sets it and does what waited for it.
fn ask_password(app: &Rc<App>, sheet: &Sheet, words: &str, rest: Vec<setup::Step>) {
    let step = Step::new("Connection Password", words, "Turn On");
    let rows = PasswordRows::new(None);
    rows.add_to(&step, "");
    let rest = Rc::new(RefCell::new(rest));
    let (app, to, this) = (app.clone(), sheet.clone(), step.clone());
    step.on_next(move || {
        let (app, sheet, this) = (app.clone(), to.clone(), this.clone());
        let (rest, chosen) = (rest.clone(), rows.read());
        async move {
            let first = match chosen {
                Ok(Password::Own(password)) => setup::Step::OwnPassword(password),
                Ok(_) => setup::Step::GeneratePassword(None),
                Err(problem) => return this.fail(&problem),
            };
            let steps = [first].into_iter().chain(rest.take()).collect();
            match work(&app, steps, Done::default()).await {
                Ok(done) => finished(&sheet, done),
                Err(mut stopped) => {
                    this.fail(&stopped.problem.words);
                    // The password is asked for again, whether it was set or not.
                    let password = |step: &setup::Step| {
                        use setup::Step::{GeneratePassword, OwnPassword};
                        matches!(step, GeneratePassword(_) | OwnPassword(_))
                    };
                    stopped.rest.retain(|step| !password(step));
                    rest.replace(stopped.rest);
                }
            }
            app.look_at_boot();
        }
    });
    sheet.go(&step, true);
}

/// The last step, which shows a new password's key. There is no second look at it.
fn finished(sheet: &Sheet, done: Done) {
    let (words, key) = match done.key {
        None => (
            "This computer is paired. Open it from Site Manager in a browser.".to_owned(),
            None,
        ),
        Some((key, true)) => (
            format!("{}\n\n{}", words::PASSWORD_ON, words::KEY_TOO),
            Some(key),
        ),
        Some((key, false)) => (words::KEY_ON.into(), Some(key)),
    };
    let step = Step::new("Done", &words, "Close");
    if let Some(Secret(key)) = key {
        let shown = label(&key);
        shown.set_selectable(true);
        shown.set_css_classes(&["title-3", "monospace"]);
        let copy = gtk::Button::builder()
            .label("Copy")
            .halign(gtk::Align::Start)
            .build();
        copy.connect_clicked(move |copy| {
            copy.clipboard().set_text(&key);
            copy.set_label("Copied");
        });
        step.add(&shown);
        step.add(&copy);
        step.add(&label(words::KEY_ONCE));
    }
    let dialog = sheet.dialog.clone();
    step.next.connect_clicked(move |_| {
        dialog.close();
    });
    sheet.go(&step, true);
}
