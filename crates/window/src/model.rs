//! What a page shows, without any widget: `remote` and `account` make it from what the services
//! say, and `view` puts it on the screen.

use serde_json::Value;
use unifi_remote_agent::Request;

/// Something a person can set off.
#[derive(Clone, Debug)]
pub enum Act {
    /// Asks the service for Remote Desktop.
    Remote(Request),
    /// Asks the service for sign-ins.
    SignIns(Value),
    /// Starts the service, or has it start with the computer. That takes an administrator.
    Service {
        start: bool,
        at_boot: Option<bool>,
    },
    /// Opens a page or a folder.
    Open(String),
    // What follows asks something more first.
    SetUp,
    Password,
    Unpair,
    /// For the computer, or for the person. With a site to sign in to again.
    SignIn {
        site: Option<Value>,
        computer: bool,
    },
    /// Goes on with a sign-in that waits.
    GoOn {
        step: Value,
        computer: bool,
    },
    SignOut {
        name: String,
        request: Value,
    },
    Certificate {
        about: Value,
        request: Value,
    },
    TrustConsole {
        words: String,
        request: Value,
    },
    Unlock,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Weight {
    Plain,
    Suggested,
    Destructive,
}

#[derive(Clone, Debug)]
pub struct Button {
    pub label: &'static str,
    pub act: Act,
    pub weight: Weight,
}

#[derive(Clone, Debug)]
pub enum Control {
    None,
    Switch {
        on: bool,
        turn_on: Act,
        turn_off: Act,
    },
    Choice {
        from: Vec<(String, Act)>,
        chosen: usize,
    },
}

#[derive(Clone, Debug)]
pub struct Row {
    /// Stays the same as long as the row is about the same thing.
    pub key: String,
    pub title: String,
    pub text: String,
    pub control: Control,
    pub buttons: Vec<Button>,
    /// There is nothing to do with it here.
    pub off: bool,
}

impl Row {
    pub fn new(key: impl Into<String>, title: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            title: title.into(),
            text: text.into(),
            control: Control::None,
            buttons: Vec::new(),
            off: false,
        }
    }

    pub fn switch(self, on: bool, turn_on: Act, turn_off: Act) -> Self {
        let control = Control::Switch {
            on,
            turn_on,
            turn_off,
        };
        Self { control, ..self }
    }

    pub fn choice(self, from: Vec<(String, Act)>, chosen: usize) -> Self {
        let control = Control::Choice { from, chosen };
        Self { control, ..self }
    }

    pub fn button(self, label: &'static str, act: Act) -> Self {
        self.weighted(label, act, Weight::Plain)
    }

    pub fn weighted(mut self, label: &'static str, act: Act, weight: Weight) -> Self {
        self.buttons.push(Button { label, act, weight });
        self
    }

    pub fn off(self) -> Self {
        Self { off: true, ..self }
    }
}

#[derive(Clone, Debug)]
pub struct Group {
    pub key: String,
    pub title: String,
    pub text: String,
    pub rows: Vec<Row>,
}

impl Group {
    pub fn new(key: impl Into<String>, title: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            title: title.into(),
            text: text.into(),
            rows: Vec::new(),
        }
    }

    pub fn row(mut self, row: Row) -> Self {
        self.rows.push(row);
        self
    }
}

#[derive(Clone, Debug)]
pub enum Page {
    /// Nothing is set up here yet, or it cannot be shown.
    Empty {
        icon: &'static str,
        title: String,
        text: String,
        button: Option<Button>,
    },
    Groups(Vec<Group>),
}

/// What is known of a service.
#[derive(Clone, Debug)]
pub enum Seen<T> {
    /// It does not run.
    Away,
    /// It does not talk to this person, and says why.
    Refused(String),
    Here(T),
}
