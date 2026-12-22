//! A computer whose time, person and picture a test plays.

use serde_json::{Value, json};
use share::{
    Action, By, Clock, Host, Media, Notice, Person, Question, QuestionId, Record, Reply, Share,
    Silence,
};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

pub const START_MS: i64 = 1_798_761_600_000;
pub const SITE: &str = "std-org-0001";
pub const DEVICE: &str = "dev-1";

#[derive(Default)]
pub struct Times {
    pub awake: Duration,
    pub up: Duration,
    pub wall_ms: i64,
}

#[derive(Default)]
pub struct Seen {
    pub asked: Vec<(QuestionId, Question, Silence)>,
    pub withdrawn: Vec<QuestionId>,
    pub told: Vec<Notice>,
    pub nowhere: bool,
}

#[derive(Clone, Default)]
pub struct TestClock(pub Arc<Mutex<Times>>);

impl Clock for TestClock {
    fn awake(&self) -> Duration {
        self.0.lock().unwrap().awake
    }

    fn uptime(&self) -> Duration {
        self.0.lock().unwrap().up
    }

    fn wall_ms(&self) -> i64 {
        START_MS + self.0.lock().unwrap().wall_ms
    }
}

#[derive(Clone, Default)]
pub struct TestPerson(pub Arc<Mutex<Seen>>);

impl Person for TestPerson {
    fn ask(&mut self, id: QuestionId, question: &Question, silence: Silence) -> bool {
        let mut seen = self.0.lock().unwrap();
        if !seen.nowhere {
            seen.asked.push((id, question.clone(), silence));
        }
        !seen.nowhere
    }

    fn withdraw(&mut self, id: QuestionId) {
        self.0.lock().unwrap().withdrawn.push(id);
    }

    fn tell(&mut self, notice: Notice) {
        self.0.lock().unwrap().told.push(notice);
    }
}

pub struct Computer {
    pub share: Share,
    pub clock: TestClock,
    pub person: TestPerson,
    pub actions: Vec<Action>,
}

pub fn seconds(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

pub fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

impl Computer {
    pub fn new() -> Self {
        let (clock, person) = (TestClock::default(), TestPerson::default());
        let host = Host {
            user: "pat".into(),
            name: "desk".into(),
        };
        let mut share = Share::new(Box::new(clock.clone()), Box::new(person.clone()), host);
        share.set_site(SITE, "Acme Test", DEVICE);
        Self {
            share,
            clock,
            person,
            actions: Vec::new(),
        }
    }

    /// Time in which the machine runs. The service wakes up whenever something is due.
    pub fn pass(&mut self, time: Duration) {
        let mut left = time;
        while let Some(due) = self.share.next_due().filter(|due| *due <= left) {
            self.jump(due);
            left -= due;
            self.run();
            assert_ne!(
                self.share.next_due(),
                Some(Duration::ZERO),
                "it does not get done"
            );
        }
        self.jump(left);
        self.run();
    }

    /// Time in which nobody looks at the clock.
    pub fn jump(&self, time: Duration) {
        let mut times = self.clock.0.lock().unwrap();
        times.awake += time;
        times.up += time;
        times.wall_ms += i64::try_from(time.as_millis()).unwrap();
    }

    pub fn sleep(&self, time: Duration) {
        self.jump(time);
        self.clock.0.lock().unwrap().awake -= time;
    }

    pub fn run(&mut self) {
        self.share.run_due();
        self.collect();
    }

    pub fn collect(&mut self) {
        self.actions.extend(self.share.take_actions());
    }

    pub fn from(&mut self, peer: &str, request: &str, message: &Value) {
        let bytes = message.to_string();
        self.share.receive(SITE, peer, request, bytes.as_bytes());
        self.collect();
    }

    /// From the usual viewer.
    pub fn viewer(&mut self, message: &Value) {
        self.from("peer", "request", message);
    }

    pub fn say(&mut self, kind: &str) {
        self.viewer(&json!({"type": kind}));
    }

    pub fn media(&mut self, media: Media) {
        self.share.media(media);
        self.collect();
    }

    pub fn input(&mut self, message: &Value) {
        self.media(Media::Input(message.to_string().into_bytes()));
    }

    pub fn request(&self) -> Value {
        json!({"type": "sessionRequest", "userName": "Ann", "userRole": "Admin",
            "reason": "help", "durationMinutes": 30, "requestedAt": wire(START_MS),
            "targetDeviceId": DEVICE})
    }

    /// The question that was asked last.
    pub fn question(&self) -> QuestionId {
        self.person
            .0
            .lock()
            .unwrap()
            .asked
            .last()
            .expect("a question")
            .0
    }

    pub fn questions(&self) -> usize {
        self.person.0.lock().unwrap().asked.len()
    }

    pub fn show(&mut self) {
        self.share.shown(self.question());
        self.collect();
    }

    pub fn reply(&mut self, reply: Reply) {
        self.share.answer(self.question(), reply);
        self.collect();
    }

    /// The messages to viewers since the last look, as their types and reasons.
    pub fn sent(&mut self) -> Vec<String> {
        self.collect();
        let (mut found, mut rest) = (Vec::new(), Vec::new());
        for action in self.actions.drain(..) {
            match action {
                Action::Send { message, .. } => found.push(serde_json::from_str(&message).unwrap()),
                other => rest.push(other),
            }
        }
        self.actions = rest;
        found.iter().map(brief).collect()
    }

    /// Everything that was to be done since the last look.
    pub fn take(&mut self) -> Vec<Action> {
        self.collect();
        std::mem::take(&mut self.actions)
    }

    /// Whether the screen was shared or input used in any way since the last look.
    pub fn gave_anything(&self) -> bool {
        self.actions.iter().any(|action| {
            !matches!(
                action,
                Action::Send { .. } | Action::Record(_) | Action::Stop
            )
        })
    }

    pub fn records(&mut self) -> Vec<Record> {
        self.collect();
        let mut records = Vec::new();
        self.actions.retain(|action| match action {
            Action::Record(record) => {
                records.push(record.clone());
                false
            }
            _ => true,
        });
        records
    }

    /// Asks, and has the question in sight.
    pub fn asked(&mut self) {
        let request = self.request();
        self.viewer(&request);
        self.show();
    }

    /// Goes on from a request that was allowed until the picture arrives.
    pub fn connect(&mut self) {
        self.media(Media::Started {
            what: "Screen 1".into(),
            control: true,
        });
        self.media(Media::Offer("offer".into()));
        self.viewer(&json!({"type": "webrtcAnswer", "sdp": "answer"}));
        self.media(Media::Connected);
        self.media(Media::InputOpen(true));
    }

    /// A session that the person allowed, with nothing left to look at.
    pub fn watched() -> Self {
        let mut computer = Self::new();
        computer.asked();
        computer.reply(Reply::Allow);
        computer.connect();
        computer.take();
        computer
    }

    /// The same with control.
    pub fn controlled() -> Self {
        let mut computer = Self::watched();
        computer.say("controlRequest");
        computer.show();
        computer.reply(Reply::Allow);
        computer.pass(ms(250));
        assert_eq!(computer.sent(), ["controlGranted"]);
        computer.take();
        computer
    }
}

/// `type`, then `yes` or `no` and the reason.
fn brief(message: &Value) -> String {
    let mut text = message["type"].as_str().unwrap().to_owned();
    match message["accepted"].as_bool() {
        Some(true) => text += " yes",
        Some(false) => text += " no",
        None => {}
    }
    if let Some(reason) = message["reason"].as_str() {
        text = format!("{text} {reason}");
    }
    text
}

/// A time as the messages write it, for times within an hour of the start.
pub fn wire(wall_ms: i64) -> String {
    let since = wall_ms - (START_MS - 3_600_000);
    let (hours, rest) = (since / 3_600_000, since % 3_600_000);
    let (day, hour) = if hours == 0 {
        ("2026-12-31", 23)
    } else {
        ("2027-01-01", hours - 1)
    };
    let (minutes, rest) = (rest / 60_000, rest % 60_000);
    format!(
        "{day}T{hour:02}:{minutes:02}:{:02}.{:03}Z",
        rest / 1000,
        rest % 1000
    )
}

pub fn allowed_by(records: &[Record]) -> Option<By> {
    records.iter().find_map(|record| match record {
        Record::Session { allowed_by, .. } => Some(*allowed_by),
        _ => None,
    })
}
