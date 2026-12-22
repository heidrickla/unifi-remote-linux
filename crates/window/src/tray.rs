//! The icon in the tray, for desktops that have one. It runs from sign-in on, as a process of its
//! own without any window, and shows itself only when Remote Desktop is set up.

use crate::{
    APP, NAME,
    model::Seen,
    remote,
    services::{Place, ask_remote, watch_remote},
};
use ksni::{
    MenuItem, ToolTip, Tray,
    blocking::TrayMethods,
    menu::{RadioGroup, RadioItem, StandardItem},
};
use std::{fs::File, path::Path, process::Command, thread::spawn};
use unifi_remote_agent::{Connection, Request, Status, words};

struct Icon {
    place: Place,
    status: Option<Status>,
}

impl Icon {
    /// Asks the service. A refusal shows in the menu, which stays as it was.
    fn ask(&self, request: Request) {
        let place = self.place.clone();
        spawn(move || {
            if let Err(problem) = ask_remote(&place, &request) {
                eprintln!("{}", problem.words);
            }
        });
    }
}

fn open_window() {
    spawn(|| {
        let window = std::env::current_exe().map(Command::new);
        let ended = window.and_then(|mut window| window.status());
        if let Err(error) = ended {
            eprintln!("the window could not be opened: {error}");
        }
    });
}

impl Tray for Icon {
    fn id(&self) -> String {
        APP.into()
    }

    fn title(&self) -> String {
        NAME.into()
    }

    fn status(&self) -> ksni::Status {
        match &self.status {
            Some(status) if status.session.is_some() => ksni::Status::NeedsAttention,
            Some(_) => ksni::Status::Active,
            None => ksni::Status::Passive,
        }
    }

    fn icon_name(&self) -> String {
        let now = self.status.as_ref();
        let state = match now {
            Some(status) if status.session.is_some() => "-connected",
            Some(status)
                if status.connection == Connection::Online
                    && !status.settings.closed
                    && status.stopped_until.is_none() =>
            {
                ""
            }
            _ => "-off",
        };
        format!("{APP}{state}-symbolic")
    }

    fn attention_icon_name(&self) -> String {
        self.icon_name()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: self.title(),
            description: self.status.as_ref().map(line).unwrap_or_default(),
            ..ToolTip::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        open_window();
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let Some(status) = &self.status else {
            return Vec::new();
        };
        let item = |label: &str, request: Request| {
            let activate = move |icon: &mut Self| icon.ask(request.clone());
            StandardItem {
                label: label.into(),
                activate: Box::new(activate),
                ..StandardItem::default()
            }
        };
        let mut menu = vec![
            StandardItem {
                label: line(status),
                enabled: false,
                ..StandardItem::default()
            }
            .into(),
        ];
        if status.session.is_some() {
            menu.push(item("Stop", Request::Stop).into());
        }
        if status.settings.closed || status.stopped_until.is_some() {
            menu.push(item("Let Viewers In", Request::Open).into());
        }
        menu.push(MenuItem::Separator);
        let modes = words::MODES.map(|(_, text)| RadioItem {
            label: text.into(),
            ..RadioItem::default()
        });
        menu.push(
            RadioGroup {
                selected: usize::from(status.settings.view_only),
                select: Box::new(|icon: &mut Self, chosen| {
                    let (on, _) = words::MODES[chosen.min(1)];
                    icon.ask(Request::ViewOnly { on });
                }),
                options: modes.into(),
            }
            .into(),
        );
        menu.push(MenuItem::Separator);
        menu.push(
            StandardItem {
                label: "Open Settings".into(),
                activate: Box::new(|_| open_window()),
                ..StandardItem::default()
            }
            .into(),
        );
        menu
    }
}

/// Who is connected, or how things are.
fn line(status: &Status) -> String {
    match &status.session {
        Some(session) => format!("{} is connected", session.viewer),
        None => remote::state(status).0.into(),
    }
}

/// Runs until the desktop session ends. Without a tray it waits for one, which costs nothing. One is
/// enough, and a second ends at once.
pub fn run(place: Place) -> Result<(), String> {
    let folder = std::env::var_os("XDG_RUNTIME_DIR").ok_or("There is no desktop session here.")?;
    let mark = File::create(Path::new(&folder).join("unifi-remote-tray"));
    let mark = mark.map_err(|error| format!("The tray icon cannot be shown: {error}."))?;
    if mark.try_lock().is_err() {
        return Ok(());
    }
    let icon = Icon {
        place: place.clone(),
        status: None,
    };
    // The desktop may have its tray later than this program.
    let handle = icon
        .assume_sni_available(true)
        .spawn()
        .map_err(|error| format!("The tray icon cannot be shown: {error}."))?;
    watch_remote(&place.remote, |seen| {
        let status = match seen {
            Seen::Here(status) if status.connection != Connection::Unpaired => Some(status),
            _ => None,
        };
        handle.update(|icon| icon.status = status).is_some()
    });
    Ok(())
}
