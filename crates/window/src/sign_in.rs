//! Signing in to a site: a link or a name, and then whatever the service asks for next.

use crate::{
    app::{App, worker},
    services::{Problem, ask_sign_ins, start_sign_ins},
    sheet::{Sheet, Step, label},
};
use adw::prelude::*;
use connect::{
    session,
    words::{self, text},
};
use serde_json::{Map, Value, json};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

const INVITATION: &str = "This is an invitation to a UniFi site. It lets this computer use the site's VPN, WiFi and drives.";
const HOW: &str = "Paste the link from your invitation, or type your organization's name.";

pub struct SignIn {
    app: Rc<App>,
    sheet: Sheet,
    computer: Cell<bool>,
    /// A sign-in waits at the service, to be given up when this is closed.
    began: Cell<bool>,
    /// The step that waits for a browser, once the service said that it waits too.
    browser: RefCell<Option<(Step, bool)>>,
}

impl SignIn {
    /// In place of one that is open already.
    fn new(app: &Rc<App>, computer: bool) -> Rc<Self> {
        let open = app.sign_in.take();
        if let Some(open) = open {
            open.sheet.dialog.force_close();
        }
        let this = Rc::new(Self {
            app: app.clone(),
            sheet: Sheet::new("Sign In"),
            computer: Cell::new(computer),
            began: Cell::default(),
            browser: RefCell::default(),
        });
        let closed = this.clone();
        this.sheet.dialog.connect_closed(move |_| closed.closed());
        app.sign_in.replace(Some(this.clone()));
        this
    }

    fn closed(&self) {
        self.app.sign_in.replace(None);
        self.browser.replace(None);
        if !self.began.get() {
            return;
        }
        let place = self.app.place.clone();
        let request = json!({"command": "cancelLogin", "computer": self.computer.get()});
        gtk::gio::spawn_blocking(move || ask_sign_ins(&place, request).is_ok());
    }

    /// Asks for a link or a name first, or takes the link that somebody opened.
    pub fn open(app: &Rc<App>, link: Option<String>, computer: bool) {
        let this = Self::new(app, computer);
        let title = "Sign In";
        let first = Step::new(title, if link.is_some() { INVITATION } else { HOW }, title);
        let entry = adw::EntryRow::builder()
            .title("Link or organization")
            .text(link.unwrap_or_default())
            .build();
        first.rows("", &[entry.upcast_ref()]);
        let whole = adw::SwitchRow::builder()
            .title("For the whole computer")
            .subtitle("Works before anyone signs in. An administrator has to agree.")
            .active(computer)
            .build();
        first.rows("", &[whole.upcast_ref()]);
        let begin = first.next.clone();
        entry.connect_entry_activated(move |_| begin.emit_clicked());
        let (sheet, step) = (this.sheet.clone(), first.clone());
        first.on_next(move || {
            let (this, step) = (this.clone(), step.clone());
            let given = entry.text().trim().to_owned();
            this.computer.set(whole.is_active());
            let what = if given.contains(':') {
                "link"
            } else {
                "organization"
            };
            async move {
                match given.is_empty() {
                    true => step.fail(HOW),
                    false => this.begin(&step, json!({what: given})).await,
                }
            }
        });
        sheet.open(&app.window, &first);
    }

    /// For a site whose sign-in has ended.
    pub fn again(app: &Rc<App>, site: Value, computer: bool) {
        let this = Self::new(app, computer);
        let words = "This signs in the way you did before.";
        let first = Step::new("Sign In Again", words, "Sign In");
        let (sheet, step) = (this.sheet.clone(), first.clone());
        first.on_next(move || {
            let (this, step, site) = (this.clone(), step.clone(), site.clone());
            async move { this.begin(&step, json!({"site": site})).await }
        });
        sheet.open(&app.window, &first);
    }

    /// For a sign-in that waits already.
    pub fn go_on(app: &Rc<App>, step: &Value, computer: bool) {
        let this = Self::new(app, computer);
        this.sheet.dialog.present(Some(&app.window));
        this.show(step);
    }

    async fn begin(self: &Rc<Self>, step: &Step, more: Value) {
        let place = self.app.place.clone();
        let request = self.request("login", more);
        let answer = worker(move || {
            start_sign_ins(&place)?;
            ask_sign_ins(&place, request)
        });
        self.take(step, answer.await);
    }

    fn request(&self, command: &str, more: Value) -> Value {
        let mut request = json!({"command": command, "computer": self.computer.get()});
        if let (Value::Object(request), Value::Object(more)) = (&mut request, more) {
            request.extend(more);
        }
        request
    }

    async fn ask(self: &Rc<Self>, step: &Step, command: &str, more: Value) {
        let place = self.app.place.clone();
        let request = self.request(command, more);
        let answer = worker(move || ask_sign_ins(&place, request)).await;
        self.take(step, answer);
    }

    /// Goes on with what the service asks for next, or says why it did not go on.
    fn take(self: &Rc<Self>, step: &Step, answer: Result<Map<String, Value>, Problem>) {
        match answer {
            Ok(answer) => self.show(answer.get("next").unwrap_or(&Value::Null)),
            Err(problem) => step.fail(&problem.words),
        }
    }

    pub fn show(self: &Rc<Self>, next: &Value) {
        self.browser.replace(None);
        self.began.set(next["step"] != "done");
        match next["step"].as_str() {
            Some("code") => self.ask_code(),
            Some("password") => self.ask_password(&text(&next["organization"])),
            Some("browser") => self.wait_for_browser(text(&next["url"])),
            Some("done") => self.done(),
            _ => {
                self.app
                    .say("This version does not know the next step of this sign-in.");
                self.sheet.dialog.close();
            }
        }
    }

    fn ask_code(self: &Rc<Self>) {
        let step = Step::new("Invitation Code", "", "Next");
        let code = adw::EntryRow::builder().title(words::DIGITS).build();
        code.set_input_purpose(gtk::InputPurpose::Digits);
        step.rows("", &[code.upcast_ref()]);
        self.on_answer(&step, &[&code], |given| json!({"code": given[0]}));
    }

    fn ask_password(self: &Rc<Self>, organization: &str) {
        let title = format!("Sign In to {organization}");
        let step = Step::new(&title, "", "Sign In");
        let name = adw::EntryRow::builder().title("User name").build();
        let password = adw::PasswordEntryRow::builder().title("Password").build();
        step.rows("", &[name.upcast_ref(), password.upcast_ref()]);
        let rows = [&name, password.upcast_ref()];
        self.on_answer(
            &step,
            &rows,
            |given| json!({"username": given[0], "password": given[1]}),
        );
    }

    /// Has a step send what is typed in its rows. The last one's Enter key does it too.
    fn on_answer(
        self: &Rc<Self>,
        step: &Step,
        rows: &[&adw::EntryRow],
        answer: impl Fn(Vec<String>) -> Value + 'static,
    ) {
        let rows: Vec<_> = rows.iter().map(|row| (*row).clone()).collect();
        if let Some(last) = rows.last() {
            let next = step.next.clone();
            last.connect_entry_activated(move |_| next.emit_clicked());
        }
        let (this, from) = (self.clone(), step.clone());
        step.on_next(move || {
            let given = rows.iter().map(|row| row.text().into()).collect();
            let (this, from, answer) = (this.clone(), from.clone(), answer(given));
            async move { this.ask(&from, "answer", answer).await }
        });
        self.sheet.go(step, true);
    }

    fn wait_for_browser(self: &Rc<Self>, url: String) {
        let step = Step::new(
            "Sign In with Your Browser",
            "Your browser opens a page to sign in on. At the end it asks to open this app: say yes, and this goes on by itself.",
            "Open the Browser Again",
        );
        let copy = gtk::Button::builder()
            .label("Copy the Page's Address")
            .halign(gtk::Align::Start)
            .build();
        let address = url.clone();
        copy.connect_clicked(move |copy| copy.clipboard().set_text(&address));
        step.add(&label(
            "You can also sign in on another device. Open the page's address there, and paste the link that it ends with here.",
        ));
        step.add(&copy);
        let link = adw::EntryRow::builder()
            .title("The link that it ends with")
            .show_apply_button(true)
            .build();
        step.rows("", &[link.upcast_ref()]);
        let (this, from) = (self.clone(), step.clone());
        link.connect_apply(move |link| {
            let (this, from) = (this.clone(), from.clone());
            let link = link.text().trim().to_owned();
            gtk::glib::spawn_future_local(async move {
                this.ask(&from, "return", json!({"link": link})).await;
            });
        });
        let from = step.clone();
        step.on_next(move || {
            let (from, url) = (from.clone(), url.clone());
            async move {
                if worker(move || Ok(session::browse(&url)?)).await.is_err() {
                    from.fail("No browser could be opened. Copy the page's address instead.");
                }
            }
        });
        self.browser.replace(Some((step.clone(), false)));
        // The service may have said already that it waits.
        self.follow(&self.app.accounts());
        self.sheet.go(&step, true);
        step.next.emit_clicked();
    }

    /// A sign-in in the browser can end without this window: another program took the link, or it
    /// ran out of time.
    pub fn follow(self: &Rc<Self>, accounts: &Value) {
        let mut accounts = accounts.as_array().into_iter().flatten();
        let own = accounts.find(|one| one["computer"] == self.computer.get());
        let waits = own.is_some_and(|own| !own["waiting"].is_null());
        let mut browser = self.browser.borrow_mut();
        let Some((step, waited)) = browser.as_mut() else {
            return;
        };
        if waits {
            *waited = true;
        } else if *waited {
            *waited = false;
            let mut sites = own
                .and_then(|own| own["sites"].as_array())
                .into_iter()
                .flatten();
            if sites.any(|site| site["current"] == true && site["ended"].is_null()) {
                drop(browser);
                self.done();
            } else {
                step.fail("The sign-in did not finish. Close this and begin again.");
            }
        }
    }

    fn done(self: &Rc<Self>) {
        self.began.set(false);
        if !self.computer.get() {
            gtk::gio::spawn_blocking(session::start);
        }
        self.app.signed_in();
        self.sheet.dialog.close();
    }
}
