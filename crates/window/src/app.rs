//! The window: two pages, and what their controls set off.

use crate::{
    APP, NAME, account,
    model::{Act, Seen},
    remote::{self, Around},
    services::{self, Place, Problem, ask_remote, ask_sign_ins, watch_remote, watch_sign_ins},
    set_up,
    sign_in::SignIn,
    view::View,
};
use account_library::Link;
use adw::prelude::*;
use connect::{
    session,
    words::{self, text},
};
use gtk::{
    gio,
    glib::{self, Propagation},
};
use serde_json::{Map, Value, json};
use std::{
    cell::{Cell, RefCell},
    path::Path,
    rc::Rc,
};
use unifi_remote_agent::{Request, Status, now, setup};

const UNOFFICIAL: &str = "Unofficial. Not made or supported by Ubiquiti.";

pub struct App {
    pub window: adw::ApplicationWindow,
    pub place: Place,
    toasts: adw::ToastOverlay,
    pages: adw::ViewStack,
    remote: View,
    account: View,
    status: RefCell<Option<Seen<Status>>>,
    sign_ins: RefCell<Seen<Value>>,
    at_boot: Cell<bool>,
    /// The dialog that is open.
    pub sign_in: RefCell<Option<Rc<SignIn>>>,
    /// The page of a VPN's sign-in that was opened last.
    opened: RefCell<Option<String>>,
}

/// Waits for work that must not hold up the window.
pub async fn worker<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Problem> + Send + 'static,
) -> Result<T, Problem> {
    let done = gio::spawn_blocking(work).await;
    done.unwrap_or_else(|_| Err("This program failed. Try again.".to_owned().into()))
}

impl App {
    pub fn new(application: &adw::Application, place: Place) -> Rc<Self> {
        let app = Rc::new_cyclic(|weak: &std::rc::Weak<Self>| {
            let doer = |weak: std::rc::Weak<Self>| {
                move |act, from| {
                    if let Some(app) = weak.upgrade() {
                        glib::spawn_future_local(app.act(act, from));
                    }
                }
            };
            Self {
                window: adw::ApplicationWindow::builder()
                    .application(application)
                    .title(NAME)
                    .default_width(660)
                    .default_height(680)
                    .width_request(360)
                    .height_request(294)
                    .build(),
                place,
                toasts: adw::ToastOverlay::new(),
                pages: adw::ViewStack::new(),
                remote: View::new(doer(weak.clone())),
                account: View::new(doer(weak.clone())),
                status: RefCell::default(),
                sign_ins: RefCell::new(Seen::Away),
                at_boot: Cell::default(),
                sign_in: RefCell::default(),
                opened: RefCell::default(),
            }
        });
        app.build();
        app.show_sign_ins();
        app.look_at_boot();
        app.listen();
        app
    }

    fn build(&self) {
        let pages = &self.pages;
        let computer = "computer-symbolic";
        pages.add_titled_with_icon(
            &self.remote.root,
            Some("remote"),
            "Remote Desktop",
            computer,
        );
        let person = "avatar-default-symbolic";
        pages.add_titled_with_icon(&self.account.root, Some("account"), "UniFi Account", person);
        let switcher = adw::ViewSwitcher::builder()
            .stack(pages)
            .policy(adw::ViewSwitcherPolicy::Wide)
            .build();
        let menu = gio::Menu::new();
        menu.append(Some("_About This App"), Some("app.about"));
        let more = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .menu_model(&menu)
            .primary(true)
            .tooltip_text("Main Menu")
            .build();
        let header = adw::HeaderBar::builder().title_widget(&switcher).build();
        header.pack_end(&more);
        let below = adw::ViewSwitcherBar::builder().stack(pages).build();
        let unofficial = gtk::Label::builder()
            .label(UNOFFICIAL)
            .css_classes(["caption", "dim-label"])
            .margin_top(6)
            .margin_bottom(6)
            .build();
        self.toasts.set_child(Some(pages));
        let view = adw::ToolbarView::builder().content(&self.toasts).build();
        view.add_top_bar(&header);
        view.add_bottom_bar(&unofficial);
        view.add_bottom_bar(&below);
        self.window.set_content(Some(&view));
        let narrow = adw::BreakpointCondition::parse("max-width: 550sp");
        if let Ok(narrow) = narrow {
            let narrow = adw::Breakpoint::new(narrow);
            narrow.add_setter(&below, "reveal", Some(&true.to_value()));
            let nothing = None::<gtk::Widget>.to_value();
            narrow.add_setter(&header, "title-widget", Some(&nothing));
            self.window.add_breakpoint(narrow);
        }
    }

    /// Hears from both services on threads of their own as long as the window is there.
    fn listen(self: &Rc<Self>) {
        let (tell, heard) = async_channel::unbounded();
        let place = self.place.remote.clone();
        std::thread::spawn(move || watch_remote(&place, |seen| tell.send_blocking(seen).is_ok()));
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(seen) = heard.recv().await {
                let Some(app) = weak.upgrade() else { return };
                app.status.replace(Some(seen));
                app.show_remote();
            }
        });
        let (tell, heard) = async_channel::unbounded();
        let place = self.place.sign_ins.clone();
        std::thread::spawn(move || watch_sign_ins(&place, |seen| tell.send_blocking(seen).is_ok()));
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(seen) = heard.recv().await {
                let Some(app) = weak.upgrade() else { return };
                app.sign_ins.replace(seen);
                app.show_sign_ins();
            }
        });
        // The page says for how long somebody has been connected.
        let weak = Rc::downgrade(self);
        glib::timeout_add_seconds_local(20, move || match weak.upgrade() {
            Some(app) => {
                app.show_remote();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        let weak = Rc::downgrade(self);
        self.window.connect_is_active_notify(move |window| {
            if let Some(app) = weak.upgrade().filter(|_| window.is_active()) {
                app.look_at_boot();
                app.look_at_sites();
            }
        });
        let weak = Rc::downgrade(self);
        self.window.connect_close_request(move |_| {
            if let Some(app) = weak.upgrade() {
                app.status.replace(None);
            }
            Propagation::Proceed
        });
    }

    fn show_remote(&self) {
        let status = self.status.borrow();
        if let Some(status) = status.as_ref() {
            let around = Around {
                monitors: self.monitors(),
                at_boot: self.at_boot.get(),
                known: Path::new(setup::STATE_DIR).exists(),
                now: now(),
            };
            self.remote.show(remote::page(status, &around));
        }
    }

    /// The accounts of the service for sign-ins, as it told them last.
    pub fn accounts(&self) -> Value {
        match &*self.sign_ins.borrow() {
            Seen::Here(status) => status["accounts"].clone(),
            _ => Value::Null,
        }
    }

    fn show_sign_ins(&self) {
        let seen = self.sign_ins.borrow().clone();
        self.account.show(account::page(&seen));
        let Seen::Here(status) = seen else { return };
        let dialog = self.sign_in.borrow().clone();
        if let Some(dialog) = dialog {
            dialog.follow(&status["accounts"]);
        }
        // Where the desktop's helper runs, it opens the page of a VPN's sign-in.
        for account in status["accounts"].as_array().into_iter().flatten() {
            let url = account["vpn"]["signInUrl"].as_str().map(str::to_owned);
            if account["desktop"] != true && url.is_some() && *self.opened.borrow() != url {
                self.opened.replace(url.clone());
                gio::spawn_blocking(move || url.is_some_and(|url| session::browse(&url).is_ok()));
            }
        }
    }

    /// The monitors here, by connector, as the desktop helper names them.
    pub fn monitors(&self) -> Vec<(String, String)> {
        let all = WidgetExt::display(&self.window).monitors();
        let all = all.iter::<gtk::gdk::Monitor>().flatten();
        let named = |monitor: gtk::gdk::Monitor| {
            let name = monitor.description().or(monitor.model());
            Some((monitor.connector()?.into(), name.unwrap_or_default().into()))
        };
        all.filter_map(named).collect()
    }

    /// How Remote Desktop is set up now.
    pub fn current(&self) -> setup::Current {
        let at_boot = Some(self.at_boot.get());
        match &*self.status.borrow() {
            Some(Seen::Here(status)) => setup::Current::of(status, at_boot),
            _ => setup::Current {
                at_boot,
                ..setup::Current::default()
            },
        }
    }

    /// Asks systemd, which tells nobody when it changes.
    pub fn look_at_boot(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let on = worker(|| Ok(setup::starts_at_boot())).await;
            if let (Some(app), Ok(on)) = (weak.upgrade(), on) {
                app.at_boot.set(on);
                app.show_remote();
            }
        });
    }

    /// Has the service ask the person's own sites whether they offer something else. What it finds
    /// comes with the status, and it asks a site no more often than is good.
    fn look_at_sites(&self) {
        let accounts = self.accounts();
        let accounts = accounts.as_array().into_iter().flatten();
        let own = accounts.filter(|one| one["computer"] != true && one["locked"] != true);
        for site in own.filter_map(|one| one["sites"].as_array()).flatten() {
            if site["ended"].is_null() {
                let place = self.place.clone();
                let request = json!({"command": "refresh", "site": site["site"]});
                gio::spawn_blocking(move || ask_sign_ins(&place, request).is_ok());
            }
        }
    }

    // ---- Doing ----

    async fn act(self: Rc<Self>, act: Act, from: gtk::Widget) {
        let focused = from.state_flags().contains(gtk::StateFlags::FOCUS_WITHIN);
        from.set_sensitive(false);
        let done = self.carry_out(act).await;
        from.set_sensitive(true);
        if focused {
            from.grab_focus();
        }
        self.remote.again();
        self.account.again();
        if let Err(problem) = done {
            self.explain(&problem);
        }
    }

    async fn carry_out(self: &Rc<Self>, act: Act) -> Result<(), Problem> {
        let place = self.place.clone();
        match act {
            Act::Remote(request) => {
                worker(move || ask_remote(&place, &request)).await?;
            }
            Act::SignIns(request) => self.ask_carefully(request).await?,
            Act::Service { start, at_boot } => {
                let done = worker(move || services::switch(&place, start, at_boot)).await;
                self.look_at_boot();
                done?;
            }
            Act::Open(target) => {
                let done = worker(move || open(&target)).await;
                done?;
            }
            Act::Unlock => worker(move || services::unlock(&place)).await?,
            Act::SetUp => set_up::open(self),
            Act::Password => set_up::password(self),
            Act::Unpair => {
                let words =
                    "Nobody can open it from Site Manager any more until you set it up again.";
                if self.asks("Unpair this computer?", words, "Unpair").await {
                    worker(move || ask_remote(&place, &Request::Unpair)).await?;
                    self.say(unifi_remote_agent::words::UNPAIRED);
                }
            }
            Act::SignIn { site, computer } => match site {
                Some(site) => SignIn::again(self, site, computer),
                None => SignIn::open(self, None, computer),
            },
            Act::GoOn { step, computer } => SignIn::go_on(self, &step, computer),
            Act::SignOut { name, request } => {
                let title = format!("Sign out of {name}?");
                let words = "Everything that came from it is removed from this computer: VPN, WiFi, drives and certificates.";
                if self.asks(&title, words, "Sign Out").await {
                    let done = worker(move || ask_sign_ins(&place, request)).await?;
                    let how = done.get("signedOut").unwrap_or(&Value::Null);
                    self.say(&words::signed_out(&name, how));
                }
            }
            Act::Certificate { about, request } => {
                let facts = words::certificate(&about);
                let facts = facts.map(|(name, value)| match name {
                    // Broken over lines it would get hyphens that are not in it.
                    "SHA-256" => format!("{name}: {}", in_fours(&value)),
                    _ => format!("{name}: {value}"),
                });
                let more = [&about["meaning"], &about["limits"]].map(text);
                let words = format!("{}\n\n{}", facts.join("\n"), more.join("\n\n"));
                if self
                    .asks("Install this certificate?", &words, "Install")
                    .await
                {
                    worker(move || ask_sign_ins(&place, request)).await?;
                }
            }
            Act::TrustConsole { words, request } => {
                if self
                    .asks("Trust this console again?", &words, "Trust")
                    .await
                {
                    worker(move || ask_sign_ins(&place, request)).await?;
                }
            }
        }
        Ok(())
    }

    /// Asks the service for sign-ins. Before a connection that is in use is cut, the person says yes.
    async fn ask_carefully(self: &Rc<Self>, request: Value) -> Result<(), Problem> {
        let place = self.place.clone();
        let first = request.clone();
        let answer = worker(move || ask_sign_ins(&place, first)).await;
        let words = match &answer {
            Err(problem) if problem.is("inUse") => format!("{}\n\n{}", problem.words, words::CUTS),
            Ok(answer) => match self.ports(answer) {
                Some(words) => words,
                None => return Ok(()),
            },
            Err(_) => return answer.map(drop),
        };
        if self.asks("Cut this connection?", &words, "Cut It").await {
            let place = self.place.clone();
            let mut request = request;
            request["interrupt"] = json!(true);
            let answer = worker(move || ask_sign_ins(&place, request)).await?;
            self.ports(&answer);
        }
        Ok(())
    }

    /// Says which wired ports have a problem, and gives the question about those in use.
    fn ports(&self, answer: &Map<String, Value>) -> Option<String> {
        let ports = answer.get("ports")?;
        for port in ports.as_array().into_iter().flatten() {
            if !port["problem"].is_null() {
                self.say(&format!(
                    "{}: {}",
                    text(&port["name"]),
                    text(&port["problem"])
                ));
            }
        }
        let used = words::names(ports, |port| port["inUse"] == true);
        (!used.is_empty()).then(|| {
            format!(
                "Wired sign-in is on. {used} is in use and signs in when it is connected the next time. {}\n\n{}",
                words::CUTS_WIRED,
                words::CUTS
            )
        })
    }

    // ---- Links ----

    /// Takes a link that a browser or a message opened. An invitation is only used after a yes.
    pub fn take_link(self: &Rc<Self>, link: String) {
        self.pages.set_visible_child_name("account");
        match Link::parse(&link) {
            Err(error) => self.explain(&error.to_string().into()),
            Ok(Link::Console(_) | Link::Organization(_)) => {
                SignIn::open(self, Some(link), false);
            }
            Ok(Link::Return { .. } | Link::VpnSession { .. }) => {
                let app = self.clone();
                glib::spawn_future_local(async move {
                    let place = app.place.clone();
                    let request = json!({"command": "return", "link": link});
                    match worker(move || ask_sign_ins(&place, request)).await {
                        Ok(answer) => app.returned(answer.get("next")),
                        Err(problem) => app.explain(&problem),
                    }
                });
            }
        }
    }

    fn returned(self: &Rc<Self>, next: Option<&Value>) {
        let dialog = self.sign_in.borrow().clone();
        match (next, dialog) {
            (Some(next), Some(dialog)) => dialog.show(next),
            (Some(next), None) if next["step"] != "done" => SignIn::go_on(self, next, false),
            (Some(_), None) => self.signed_in(),
            // The VPN goes on by itself, and its row says so.
            (None, _) => {}
        }
    }

    pub fn signed_in(&self) {
        self.pages.set_visible_child_name("account");
        self.say("You are signed in.");
    }

    // ---- Telling ----

    pub fn say(&self, words: &str) {
        // More than a line does not fit there.
        if words.len() > 60 {
            return self.tell("", words);
        }
        let toast = adw::Toast::builder().title(words).use_markup(false).build();
        self.toasts.add_toast(toast);
    }

    fn explain(&self, problem: &Problem) {
        self.tell("That did not work", &problem.words);
    }

    fn tell(&self, title: &str, words: &str) {
        let dialog = adw::AlertDialog::new((!title.is_empty()).then_some(title), Some(words));
        dialog.add_response("close", "_Close");
        dialog.set_default_response(Some("close"));
        dialog.present(Some(&self.window));
    }

    /// A question whose usual answer is no.
    async fn asks(&self, title: &str, words: &str, yes: &str) -> bool {
        let dialog = adw::AlertDialog::new(Some(title), Some(words));
        dialog.add_responses(&[("no", "_Cancel"), ("yes", yes)]);
        dialog.set_response_appearance("yes", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("no"));
        dialog.set_close_response("no");
        dialog.choose_future(Some(&self.window)).await == "yes"
    }

    pub fn about(&self) {
        let about = adw::AboutDialog::builder()
            .application_name(NAME)
            .application_icon(APP)
            .version(env!("CARGO_PKG_VERSION"))
            .comments(UNOFFICIAL)
            .license_type(gtk::License::MitX11)
            .build();
        about.present(Some(&self.window));
    }
}

fn in_fours(text: &str) -> String {
    let letters: Vec<_> = text.chars().collect();
    let fours = letters.chunks(4).map(String::from_iter);
    fours.collect::<Vec<_>>().join(" ")
}

/// Opens a page in the browser or a folder in the file manager, and nothing else.
fn open(target: &str) -> Result<(), Problem> {
    let uri = match target {
        page if page.starts_with("https://") => return Ok(session::browse(page)?),
        folder if folder.starts_with('/') => gio::File::for_path(folder).uri().to_string(),
        drive if drive.starts_with("smb://") => drive.to_owned(),
        _ => return Err("This cannot be opened from here.".to_owned().into()),
    };
    let opened = gio::AppInfo::launch_default_for_uri(&uri, gio::AppLaunchContext::NONE);
    opened.map_err(|_| "No file manager could be opened.".to_owned().into())
}
