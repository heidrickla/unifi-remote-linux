//! Questions to the person, and the only place where an [`Allowed`] comes from. A question allows
//! something in two ways: the person says yes, or the question was on the screen for its whole
//! countdown, nobody answered, and silence means yes in the settings.

use crate::clock::Now;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// How long the person has. It counts from when the question is on the screen.
pub const COUNTDOWN: Duration = Duration::from_secs(30);
/// A question that is not on the screen after so long was never shown. The first window after the
/// computer started can take more than five seconds.
pub const TO_SHOW: Duration = Duration::from_secs(15);

/// What it means when nobody answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Silence {
    #[default]
    #[serde(rename = "allow")]
    Allows,
    #[serde(rename = "refuse")]
    Refuses,
}

/// Names one question. No two questions ever have the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct QuestionId(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Reply {
    Allow,
    Refuse,
    /// The window or notification is gone, and with it the question.
    Gone,
}

/// Who asks. The names are what the viewer calls itself; nothing proves them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asker {
    pub name: String,
    pub role: String,
    /// The workspace the request came through.
    pub site: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Question {
    /// To see the screen. This never includes control.
    View {
        asker: Asker,
        reason: String,
        minutes: u32,
    },
    /// To go on seeing it for longer.
    Extend { asker: Asker, minutes: u32 },
    /// To use the mouse and the keyboard as well.
    Control { asker: Asker },
}

/// What the question's window is told, where it runs in a process of its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ToWindow {
    Ask {
        id: QuestionId,
        question: Question,
        silence: Silence,
    },
    Withdraw(QuestionId),
    Tell(Notice),
}

/// What the window says back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FromWindow {
    Shown(QuestionId),
    Answer(QuestionId, Reply),
    Stop,
    RevokeControl,
}

/// Shows questions: a window, a notification, whatever the desktop has. Every question has Allow,
/// Refuse and the countdown in sight.
pub trait Person: Send {
    /// Begins to show a question and does not wait. Once it is really in sight (or would be, but
    /// for the lock screen), the service calls `Share::shown`; only then does the countdown run.
    /// False when there is nowhere to show it.
    fn ask(&mut self, id: QuestionId, question: &Question, silence: Silence) -> bool;
    /// The question is settled: take it away.
    fn withdraw(&mut self, id: QuestionId);
    /// Something the person should know, without an answer.
    fn tell(&mut self, notice: Notice);
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Notice {
    /// Someone wanted to see the screen, and it cannot work here for this reason. Told once.
    CannotShare(String),
    /// The screen is shared from now on. Keep this in sight, with a button to stop.
    Shared {
        asker: Asker,
        by: By,
    },
    /// Someone uses the mouse and the keyboard from now on.
    Controlled {
        asker: Asker,
        by: By,
    },
    ControlEnded,
    Ended,
}

/// Who said yes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum By {
    Person,
    Countdown,
}

/// Proof that a question was settled with yes. Nothing is shared and no control is given without
/// one, and none can be made or copied outside this file. It names the question it answers, so that
/// a refusal which comes a moment after the countdown still finds what it refuses.
#[derive(Debug)]
pub(crate) struct Allowed {
    by: By,
    id: QuestionId,
}

impl Allowed {
    pub fn by(&self) -> By {
        self.by
    }

    pub fn id(&self) -> QuestionId {
        self.id
    }
}

#[derive(Debug)]
pub(crate) enum Settled {
    Allowed(Allowed),
    Refused,
    /// Nobody answered, and that is no yes.
    Unanswered,
    /// It could not be shown, or not to the end.
    NotShown,
}

/// A question without an answer.
#[derive(Debug)]
pub(crate) struct Open {
    id: QuestionId,
    silence: Silence,
    /// When it came into sight, or since when it should.
    since: Duration,
    shown: bool,
}

impl Open {
    pub fn id(&self) -> QuestionId {
        self.id
    }

    /// The countdown begins. A second time changes nothing.
    pub fn show(&mut self, now: Now) {
        if !self.shown {
            self.shown = true;
            self.since = now.awake;
        }
    }

    fn until(&self) -> Duration {
        self.since + if self.shown { COUNTDOWN } else { TO_SHOW }
    }

    pub fn left(&self, now: Now) -> Duration {
        self.until().saturating_sub(now.awake)
    }

    pub fn replied(self, reply: Reply) -> Settled {
        match reply {
            Reply::Allow => Settled::Allowed(Allowed {
                by: By::Person,
                id: self.id,
            }),
            Reply::Refuse => Settled::Refused,
            Reply::Gone => Settled::NotShown,
        }
    }

    /// What the end of the time means. `silence` is the setting now: a person who was told that
    /// silence refuses is held to that, and so is one who chose it while the question was open.
    pub fn expired(self, silence: Silence) -> Settled {
        match (self.shown, self.silence, silence) {
            (false, ..) => Settled::NotShown,
            (true, Silence::Allows, Silence::Allows) => Settled::Allowed(Allowed {
                by: By::Countdown,
                id: self.id,
            }),
            (true, ..) => Settled::Unanswered,
        }
    }
}

/// Asks, and makes sure that no two questions are taken for each other.
pub(crate) struct Desk {
    pub person: Box<dyn Person>,
    pub silence: Silence,
    last: u64,
}

impl Desk {
    pub fn new(person: Box<dyn Person>) -> Self {
        Self {
            person,
            silence: Silence::default(),
            last: 0,
        }
    }

    pub fn ask(&mut self, now: Now, question: &Question) -> Option<Open> {
        self.last += 1;
        let id = QuestionId(self.last);
        let shows = self.person.ask(id, question, self.silence);
        shows.then_some(Open {
            id,
            silence: self.silence,
            since: now.awake,
            shown: false,
        })
    }
}
