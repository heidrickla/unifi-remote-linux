//! One request, from the question to its end. The picture is someone else's: this says when to
//! start, offer and stop, and is told what became of it.

use crate::{
    ask::{Allowed, Asker, By, Desk, Notice, Open, Question, Settled},
    clock::{self, Now},
    message::{Candidate, Input, read_input},
    record::{ControlEnd, End, Pause, Record, Viewer},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeSet, time::Duration};

const PICKER: Duration = Duration::from_secs(180);
const ANSWER: Duration = Duration::from_secs(30);
const RECOVERY: Duration = Duration::from_secs(3);
/// So long a session goes on while its viewer cannot be told anything.
const WITHOUT_SIGNAL: Duration = Duration::from_secs(30);
const LONGEST: Duration = Duration::from_secs(24 * 60 * 60);
/// After a refusal the same viewer is not heard for so long.
pub(crate) const QUIET: Duration = Duration::from_secs(60);
const RETRIES: u32 = 2;
const AFTER_LOCAL_INPUT: Duration = Duration::from_secs(1);
const AFTER_DIALOG: Duration = Duration::from_millis(250);
/// More would be a viewer that only sends and a broker that never comes back.
const MAX_UNSENT: usize = 64;
const MAX_HELD: usize = 32;

/// What the service has to do, in this order.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Send to the viewer over the site's connection.
    Send {
        to: Viewer,
        message: String,
    },
    /// Begin to show the screen, then report [`Media::Started`]. A locked screen stays locked: the
    /// password page is shown instead, with [`Media::Page`].
    Start {
        by: By,
    },
    /// Make a new connection for the picture, in place of one there may be, and report its offer.
    Offer,
    Answer(String),
    Candidate(Candidate),
    /// Use this on the desktop. Only control that the person allowed gives this.
    Input(Input),
    /// Give this to the password page and to nothing else.
    PageInput(Input),
    /// Let go of every key and button that is held for the viewer.
    ReleaseAll,
    /// Stop capturing and close the connection.
    Stop,
    Record(Record),
}

/// What became of the picture and its connection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Media {
    /// Something was picked. `control` says whether the desktop also takes input for it.
    Started {
        what: String,
        control: bool,
    },
    /// The person closed the desktop's picker.
    Canceled,
    /// Capturing cannot start or go on.
    Unavailable,
    Offer(String),
    Candidate(Candidate),
    Connected,
    /// It may come back by itself.
    Disconnected,
    Failed,
    InputOpen(bool),
    /// A message on the input channel.
    Input(Vec<u8>),
    /// The person moved the mouse or typed.
    LocalInput,
    Pointer(Pointer),
    /// Whether the password page is shown instead of the desktop.
    Page(bool),
}

/// Where the pointer is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Pointer {
    #[default]
    Shared,
    OtherWindow,
    OtherMonitor,
}

/// Where a session puts what it wants done.
pub(crate) struct Around<'a> {
    pub desk: &'a mut Desk,
    pub out: &'a mut Vec<Action>,
    /// What `sessionStart` says about this computer.
    pub user: &'a str,
    pub host: &'a str,
    /// Another window of ours asks the person something.
    pub dialog: bool,
}

/// A session is over, or a request was refused.
#[must_use]
#[derive(Debug, PartialEq)]
pub(crate) struct Over {
    pub why: Option<End>,
    /// The person said no, so this viewer has to wait.
    pub refused: bool,
}

type Step = Result<(), Over>;

pub(crate) struct Session {
    pub viewer: Viewer,
    asker: Asker,
    reason: String,
    minutes: u32,
    lost_until: Option<Duration>,
    unsent: Vec<String>,
    phase: Phase,
}

enum Phase {
    Asking(Open),
    Allowed(Box<Running>),
    /// While a question is being settled, and after the end.
    None,
}

struct Running {
    allowed: Allowed,
    picker_until: Duration,
    source: Option<Source>,
    connection: Connection,
    /// Found before the offer went out.
    held_back: Vec<Candidate>,
    told_start: bool,
    extension: Option<(Open, u32)>,
    /// The last one that was allowed, and its minutes, should a refusal still come.
    extended: Option<(crate::QuestionId, u32)>,
    input_open: bool,
    page: bool,
    keys: BTreeSet<String>,
    dropped: u64,
    control: Control,
    control_quiet: Option<Duration>,
    local_until: Option<Duration>,
    dialog_until: Option<Duration>,
    pointer: Pointer,
}

struct Source {
    what: String,
    control: bool,
    started: Duration,
    started_ms: i64,
    ends: Duration,
}

/// The way of the picture to the viewer.
enum Connection {
    None,
    /// Waits for our offer, then for the viewer's answer.
    Offered {
        tries: u32,
        sent: bool,
        until: Duration,
    },
    Answered {
        tries: u32,
        until: Duration,
    },
    Up,
    Broken {
        until: Duration,
    },
}

enum Control {
    None,
    Asked(Open),
    Given(Given),
}

struct Given {
    allowed: Allowed,
    started: String,
    /// `None` while input is used.
    paused: Option<Pause>,
    dropped: u64,
}

fn minutes(minutes: u32) -> Duration {
    Duration::from_secs(u64::from(minutes) * 60)
}

fn left(until: Duration, now: Now) -> Duration {
    until.saturating_sub(now.up)
}

const fn over(why: End) -> Over {
    Over {
        why: Some(why),
        refused: false,
    }
}

impl Session {
    /// Asks the person. Gives nothing when there is nowhere to ask.
    pub fn ask(
        now: Now,
        viewer: Viewer,
        asker: Asker,
        reason: String,
        minutes: u32,
        around: &mut Around,
    ) -> Option<Self> {
        let question = Question::View {
            asker: asker.clone(),
            reason: reason.clone(),
            minutes,
        };
        let open = around.desk.ask(now, &question)?;
        Some(Self {
            viewer,
            asker,
            reason,
            minutes,
            lost_until: None,
            unsent: Vec::new(),
            phase: Phase::Asking(open),
        })
    }

    pub fn is_asking(&self) -> bool {
        matches!(self.phase, Phase::Asking(_))
    }

    fn running(&mut self) -> Option<&mut Running> {
        match &mut self.phase {
            Phase::Allowed(running) => Some(running),
            _ => None,
        }
    }

    fn send(&mut self, around: &mut Around, message: Value) {
        let message = message.to_string();
        if self.lost_until.is_none() {
            let to = self.viewer.clone();
            around.out.push(Action::Send { to, message });
        } else if self.unsent.len() < MAX_UNSENT {
            self.unsent.push(message);
        }
    }

    /// The site's connection came or went.
    pub fn signal(&mut self, now: Now, up: bool, around: &mut Around) {
        if !up {
            self.lost_until.get_or_insert(now.up + WITHOUT_SIGNAL);
            return;
        }
        self.lost_until = None;
        for message in std::mem::take(&mut self.unsent) {
            let to = self.viewer.clone();
            around.out.push(Action::Send { to, message });
        }
    }

    // ---- Questions ----

    pub fn shown(&mut self, now: Now, id: crate::QuestionId) {
        let open = match &mut self.phase {
            Phase::Asking(open) => Some(open),
            Phase::Allowed(running) => match (&mut running.extension, &mut running.control) {
                (Some((open, _)), _) | (None, Control::Asked(open)) => Some(open),
                _ => None,
            },
            Phase::None => None,
        };
        if let Some(open) = open.filter(|open| open.id() == id) {
            open.show(now);
        }
    }

    /// Settles the question of that name, if it is still open.
    pub fn answer(
        &mut self,
        now: Now,
        id: crate::QuestionId,
        reply: crate::Reply,
        around: &mut Around,
    ) -> Step {
        let refuses = reply == crate::Reply::Refuse;
        match std::mem::replace(&mut self.phase, Phase::None) {
            Phase::Asking(open) if open.id() == id => {
                return self.settle(now, open.id(), open.replied(reply), around);
            }
            other => self.phase = other,
        }
        let Some(running) = self.running() else {
            return Ok(());
        };
        if let Some((open, minutes)) = running.extension.take_if(|(open, _)| open.id() == id) {
            self.settle_extension(now, minutes, open.id(), open.replied(reply), around);
        } else if let Control::Asked(open) = &running.control
            && open.id() == id
        {
            if let Control::Asked(open) = std::mem::replace(&mut running.control, Control::None) {
                self.settle_control(now, open.id(), open.replied(reply), around);
            }
        } else if refuses && running.allowed.id() == id {
            // The countdown was over a moment before. A refusal wins all the same.
            return Err(Over {
                why: Some(End::UserStopped),
                refused: true,
            });
        } else if refuses
            && let Control::Given(given) = &running.control
            && given.allowed.id() == id
        {
            self.revoke_control(now, around);
        } else if refuses
            && let Some((_, more)) = running.extended.take_if(|(asked, _)| *asked == id)
            && let Some(source) = &mut running.source
        {
            source.ends = source.ends.saturating_sub(minutes(more));
        }
        Ok(())
    }

    fn settle(
        &mut self,
        now: Now,
        id: crate::QuestionId,
        settled: Settled,
        around: &mut Around,
    ) -> Step {
        around.desk.person.withdraw(id);
        let refusal = match settled {
            Settled::Allowed(allowed) => {
                self.send(around, json!({"type": "sessionResponse", "accepted": true}));
                around.out.push(Action::Start { by: allowed.by() });
                self.phase = Phase::Allowed(Box::new(Running::new(now, allowed)));
                return Ok(());
            }
            Settled::Refused => "declined",
            Settled::Unanswered => "timeout",
            Settled::NotShown => "error",
        };
        self.send(around, refused(refusal));
        Err(Over {
            why: None,
            refused: refusal == "declined",
        })
    }

    fn settle_extension(
        &mut self,
        now: Now,
        more: u32,
        id: crate::QuestionId,
        settled: Settled,
        around: &mut Around,
    ) {
        around.desk.person.withdraw(id);
        let answer = match settled {
            Settled::Allowed(_) => {
                let Some(running) = self.running() else {
                    return;
                };
                let Some(source) = &mut running.source else {
                    return;
                };
                source.ends += minutes(more);
                running.extended = Some((id, more));
                let ends = clock::write(now.wall_in(left(source.ends, now)));
                json!({"type": "sessionResponse", "accepted": true, "expiresAt": ends})
            }
            Settled::Refused => refused("declined"),
            Settled::Unanswered => refused("timeout"),
            Settled::NotShown => refused("error"),
        };
        self.send(around, answer);
        self.dialog_closed(now);
    }

    fn settle_control(
        &mut self,
        now: Now,
        id: crate::QuestionId,
        settled: Settled,
        around: &mut Around,
    ) {
        around.desk.person.withdraw(id);
        self.dialog_closed(now);
        let asker = self.asker.clone();
        let Some(running) = self.running() else {
            return;
        };
        let refusal = match settled {
            Settled::Allowed(allowed) => {
                let by = allowed.by();
                around.desk.person.tell(Notice::Controlled { asker, by });
                running.control = Control::Given(Given {
                    allowed,
                    started: clock::write(now.wall_ms),
                    // The question's own window has just closed; the viewer hears when that is over.
                    paused: Some(Pause::ConsentDialogOpen),
                    dropped: 0,
                });
                return;
            }
            Settled::Refused => {
                running.control_quiet = Some(now.up + QUIET);
                "user_declined"
            }
            Settled::Unanswered => "approval_timeout",
            Settled::NotShown => "error",
        };
        self.send(around, json!({"type": "controlDenied", "reason": refusal}));
    }

    fn dialog_closed(&mut self, now: Now) {
        if let Some(running) = self.running() {
            running.dialog_until = Some(now.up + AFTER_DIALOG);
        }
    }

    // ---- The viewer's messages ----

    pub fn cancel_request(&mut self) -> Step {
        // After a yes the viewer that no longer wants it has stopped it.
        let why = (!self.is_asking()).then_some(End::ViewerStopped);
        Err(Over {
            why,
            refused: false,
        })
    }

    pub fn cancel_extension(&mut self, now: Now, around: &mut Around) {
        let open = self.running().and_then(|running| running.extension.take());
        if let Some((open, _)) = open {
            around.desk.person.withdraw(open.id());
            self.dialog_closed(now);
        }
    }

    pub fn cancel_control(&mut self, now: Now, around: &mut Around) {
        let Some(running) = self.running() else {
            return;
        };
        if let Control::Asked(open) = &running.control {
            around.desk.person.withdraw(open.id());
            running.control = Control::None;
            self.dialog_closed(now);
        }
    }

    pub fn answered(&mut self, now: Now, sdp: String, around: &mut Around) {
        let Some(running) = self.running() else {
            return;
        };
        // One answer for each offer, and none before it.
        if let Connection::Offered {
            tries, sent: true, ..
        } = running.connection
        {
            running.connection = Connection::Answered {
                tries,
                until: now.up + ANSWER,
            };
            around.out.push(Action::Answer(sdp));
        }
    }

    pub fn candidate(&mut self, candidate: Candidate, around: &mut Around) {
        let wanted = self.running().is_some_and(|running| {
            !matches!(
                running.connection,
                Connection::None | Connection::Offered { sent: false, .. }
            )
        });
        if wanted {
            around.out.push(Action::Candidate(candidate));
        }
    }

    pub fn extend(&mut self, now: Now, more: u32, around: &mut Around) {
        let asker = self.asker.clone();
        let Some(running) = self.running() else {
            return;
        };
        let Some(source) = &running.source else {
            return;
        };
        if running.extension.is_some() {
            return;
        }
        let answer = if source.ends + minutes(more) > source.started + LONGEST {
            "declined"
        } else if matches!(running.control, Control::Asked(_)) {
            // One question at a time, so that nobody answers the wrong one.
            "busy"
        } else {
            let minutes = more;
            let question = Question::Extend { asker, minutes };
            if let Some(open) = around.desk.ask(now, &question) {
                running.extension = Some((open, more));
                return;
            }
            "error"
        };
        self.send(around, refused(answer));
    }

    pub fn request_control(&mut self, now: Now, around: &mut Around) {
        let asker = self.asker.clone();
        let Some(running) = self.running() else {
            return;
        };
        let quiet = running.control_quiet.is_some_and(|until| now.up < until);
        let busy = quiet
            || around.dialog
            || running.extension.is_some()
            || !matches!(running.control, Control::None);
        let rights = running.source.as_ref().is_some_and(|source| source.control);
        let denied = if busy {
            json!({"type": "controlDenied", "reason": "busy"})
        } else if !running.input_open {
            json!({"type": "controlDenied"})
        } else if rights && let Some(open) = around.desk.ask(now, &Question::Control { asker }) {
            running.control = Control::Asked(open);
            return;
        } else {
            json!({"type": "controlDenied", "reason": "error"})
        };
        self.send(around, denied);
    }

    /// The viewer gives control back.
    pub fn release_control(&mut self, now: Now, around: &mut Around) {
        self.end_control(now, ControlEnd::Released, None, around);
    }

    /// The person takes control back, and is not asked again at once.
    pub fn revoke_control(&mut self, now: Now, around: &mut Around) {
        let told = json!({"type": "controlRevoked", "reason": "user_toggle"});
        self.end_control(now, ControlEnd::UserToggle, Some(told), around);
        if let Some(running) = self.running() {
            running.control_quiet = Some(now.up + QUIET);
        }
    }

    fn end_control(&mut self, now: Now, why: ControlEnd, told: Option<Value>, around: &mut Around) {
        self.cancel_control(now, around);
        let (viewer, name) = (self.viewer.clone(), self.asker.name.clone());
        let Some(running) = self.running() else {
            return;
        };
        let Control::Given(given) = std::mem::replace(&mut running.control, Control::None) else {
            return;
        };
        running.keys.clear();
        around.out.push(Action::ReleaseAll);
        around.out.push(Action::Record(Record::Control {
            viewer,
            name,
            allowed_by: given.allowed.by(),
            started: given.started,
            ended: clock::write(now.wall_ms),
            why,
            dropped_input: given.dropped,
        }));
        around.desk.person.tell(Notice::ControlEnded);
        if let Some(told) = told {
            self.send(around, told);
        }
    }

    // ---- The picture and the input ----

    pub fn media(&mut self, now: Now, media: Media, around: &mut Around) -> Step {
        let asker = self.asker.clone();
        let time = minutes(self.minutes);
        let Some(running) = self.running() else {
            return Ok(());
        };
        match media {
            Media::Started { what, control } if running.source.is_none() => {
                running.source = Some(Source {
                    what,
                    control,
                    started: now.up,
                    started_ms: now.wall_ms,
                    ends: now.up + time,
                });
                running.offer(now, 0, around);
                let by = running.allowed.by();
                around.desk.person.tell(Notice::Shared { asker, by });
            }
            Media::Canceled if running.source.is_none() => {
                return Err(Over {
                    why: Some(End::UserStopped),
                    refused: true,
                });
            }
            Media::Unavailable => return Err(over(End::CaptureUnavailable)),
            Media::Offer(sdp) => return self.offered(now, sdp, around),
            Media::Candidate(candidate) => match running.connection {
                Connection::Offered { sent: false, .. } => running.held_back.push(candidate),
                Connection::None => {}
                _ => self.send(around, own_candidate(&candidate)),
            },
            Media::Connected => {
                if !matches!(running.connection, Connection::None) {
                    running.connection = Connection::Up;
                    self.tell_start(around);
                }
            }
            Media::Disconnected | Media::Failed => match running.connection {
                Connection::Up => {
                    let until = now.up + RECOVERY;
                    running.connection = Connection::Broken { until };
                }
                Connection::Offered { tries, .. } | Connection::Answered { tries, .. }
                    if media == Media::Failed =>
                {
                    return running.try_again(now, tries, around);
                }
                _ => {}
            },
            Media::InputOpen(open) => {
                running.input_open = open;
                if !open {
                    let told = Some(json!({"type": "controlRevoked"}));
                    self.end_control(now, ControlEnd::ChannelClosed, told, around);
                }
            }
            Media::Input(bytes) => running.input(&bytes, around),
            Media::LocalInput => running.local_until = Some(now.up + AFTER_LOCAL_INPUT),
            Media::Pointer(pointer) => running.pointer = pointer,
            Media::Page(page) => {
                if running.page != page {
                    running.page = page;
                    running.release(around);
                }
            }
            Media::Started { .. } | Media::Canceled => {}
        }
        Ok(())
    }

    fn offered(&mut self, now: Now, sdp: String, around: &mut Around) -> Step {
        let Some(running) = self.running() else {
            return Ok(());
        };
        let (Some(source), Connection::Offered { sent, until, .. }) =
            (&running.source, &mut running.connection)
        else {
            return Ok(());
        };
        if std::mem::replace(sent, true) {
            return Ok(());
        }
        *until = now.up + ANSWER;
        let ends = clock::write(now.wall_in(left(source.ends, now)));
        let held_back = std::mem::take(&mut running.held_back);
        self.send(
            around,
            json!({"type": "webrtcOffer", "sdp": sdp, "expiresAt": ends}),
        );
        for candidate in &held_back {
            self.send(around, own_candidate(candidate));
        }
        Ok(())
    }

    fn tell_start(&mut self, around: &mut Around) {
        let Some(running) = self.running() else {
            return;
        };
        if std::mem::replace(&mut running.told_start, true) {
            return;
        }
        let started = running.source.as_ref().map(|source| source.started_ms);
        let message = json!({
            "type": "sessionStart",
            "origin": "endpoint",
            "startedAt": started.map(clock::write),
            "endpointUser": around.user,
            "endpointHost": around.host,
        });
        self.send(around, message);
    }

    // ---- Time ----

    /// Does what is due. A session that is over by its own time ends before any question of it is
    /// settled.
    pub fn due(&mut self, now: Now, around: &mut Around) -> Step {
        let past = |until: Duration| now.up >= until;
        let lost = self.lost_until;
        if lost.is_some_and(past) {
            let why = (!self.is_asking()).then_some(End::TransportDisconnected);
            return Err(Over {
                why,
                refused: false,
            });
        }
        let silence = around.desk.silence;
        let late = |open: &Open| open.left(now).is_zero();
        let expired = |open: Open| match open.expired(silence) {
            // The viewer may have taken its request back without our hearing it.
            Settled::Allowed(_) if lost.is_some() => Settled::Unanswered,
            settled => settled,
        };
        match std::mem::replace(&mut self.phase, Phase::None) {
            Phase::Asking(open) if late(&open) => {
                return self.settle(now, open.id(), expired(open), around);
            }
            other => self.phase = other,
        }
        let Some(running) = self.running() else {
            return Ok(());
        };
        match &running.source {
            Some(source) if past(source.ends) => return Err(over(End::DurationExpired)),
            None if past(running.picker_until) => return Err(over(End::CaptureUnavailable)),
            _ => {}
        }
        match running.connection {
            Connection::Offered { until, .. } if past(until) => return Err(over(End::Timeout)),
            Connection::Answered { tries, until } if past(until) => {
                running.try_again(now, tries, around)?;
            }
            Connection::Broken { until } if past(until) => {
                return Err(over(End::TransportDisconnected));
            }
            _ => {}
        }
        if let Some((open, more)) = running.extension.take_if(|(open, _)| late(open)) {
            self.settle_extension(now, more, open.id(), expired(open), around);
        } else if matches!(&running.control, Control::Asked(open) if late(open))
            && let Control::Asked(open) = std::mem::replace(&mut running.control, Control::None)
        {
            self.settle_control(now, open.id(), expired(open), around);
        }
        self.pause_or_go_on(now, around);
        Ok(())
    }

    /// Tells the viewer when its input stops or begins to count.
    fn pause_or_go_on(&mut self, now: Now, around: &mut Around) {
        let viewer = self.viewer.clone();
        let Some(running) = self.running() else {
            return;
        };
        let reason = running.pause(now, around.dialog);
        let Control::Given(given) = &mut running.control else {
            return;
        };
        let before = std::mem::replace(&mut given.paused, reason);
        let message = match (before, reason) {
            (None, Some(why)) => {
                running.release(around);
                let at = clock::write(now.wall_ms);
                around
                    .out
                    .push(Action::Record(Record::Paused { viewer, at, why }));
                json!({"type": "controlRevoked", "reason": why.for_viewer()})
            }
            (Some(_), None) => json!({"type": "controlGranted"}),
            _ => return,
        };
        self.send(around, message);
    }

    /// How long until [`Session::due`] has something to do.
    pub fn next_due(&self, now: Now, dialog: bool) -> Duration {
        let mut all = vec![LONGEST];
        all.extend(self.lost_until.map(|until| left(until, now)));
        match &self.phase {
            Phase::Asking(open) => all.push(open.left(now)),
            Phase::Allowed(running) => {
                all.push(match &running.source {
                    Some(source) => left(source.ends, now),
                    None => left(running.picker_until, now),
                });
                match running.connection {
                    Connection::Offered { until, .. }
                    | Connection::Answered { until, .. }
                    | Connection::Broken { until } => all.push(left(until, now)),
                    Connection::None | Connection::Up => {}
                }
                all.extend(running.extension.iter().map(|(open, _)| open.left(now)));
                match &running.control {
                    Control::None => {}
                    Control::Asked(open) => all.push(open.left(now)),
                    Control::Given(given) if given.paused != running.pause(now, dialog) => {
                        all.push(Duration::ZERO);
                    }
                    Control::Given(_) => {
                        let pauses = running.local_until.iter().chain(&running.dialog_until);
                        let coming = pauses.filter(|until| **until > now.up);
                        all.extend(coming.map(|until| left(*until, now)));
                    }
                }
            }
            Phase::None => {}
        }
        all.into_iter().min().unwrap_or_default()
    }

    // ---- The end ----

    /// Ends everything there is. `why` is `None` when nothing had begun.
    pub fn end(mut self, now: Now, why: Option<End>, around: &mut Around) {
        if let Phase::Asking(open) = &self.phase {
            around.desk.person.withdraw(open.id());
        }
        let Some(why) = why else { return };
        self.cancel_extension(now, around);
        // A viewer that stopped needs no word about it.
        let tell = why != End::ViewerStopped;
        let told = tell.then(|| json!({"type": "controlRevoked", "reason": "session_ending"}));
        self.end_control(now, ControlEnd::SessionEnding, told, around);
        if tell {
            let reason = why.for_viewer();
            self.send(around, json!({"type": "sessionEnd", "reason": reason}));
        }
        around.out.push(Action::Stop);
        let Phase::Allowed(running) = self.phase else {
            return;
        };
        let source = running.source.as_ref();
        around.out.push(Action::Record(Record::Session {
            viewer: self.viewer,
            name: self.asker.name,
            role: self.asker.role,
            reason: self.reason,
            allowed_by: running.allowed.by(),
            what: source.map_or(String::new(), |source| source.what.clone()),
            started: source.map(|source| clock::write(source.started_ms)),
            ended: clock::write(now.wall_ms),
            why,
            dropped_input: running.dropped,
        }));
        around.desk.person.tell(Notice::Ended);
    }
}

impl Running {
    fn new(now: Now, allowed: Allowed) -> Self {
        Self {
            allowed,
            picker_until: now.up + PICKER,
            source: None,
            connection: Connection::None,
            held_back: Vec::new(),
            told_start: false,
            extension: None,
            extended: None,
            input_open: false,
            page: false,
            keys: BTreeSet::new(),
            dropped: 0,
            control: Control::None,
            control_quiet: None,
            local_until: None,
            dialog_until: None,
            pointer: Pointer::default(),
        }
    }

    fn offer(&mut self, now: Now, tries: u32, around: &mut Around) {
        self.held_back.clear();
        self.connection = Connection::Offered {
            tries,
            sent: false,
            until: now.up + ANSWER,
        };
        around.out.push(Action::Offer);
    }

    /// The connection failed before it was ever up.
    fn try_again(&mut self, now: Now, tries: u32, around: &mut Around) -> Step {
        if tries == RETRIES {
            return Err(over(End::TransportDisconnected));
        }
        self.offer(now, tries + 1, around);
        Ok(())
    }

    fn pause(&self, now: Now, dialog: bool) -> Option<Pause> {
        let soon = |until: Option<Duration>| until.is_some_and(|until| now.up < until);
        if soon(self.local_until) {
            return Some(Pause::LocalInput);
        }
        if dialog || self.extension.is_some() || soon(self.dialog_until) {
            return Some(Pause::ConsentDialogOpen);
        }
        match self.pointer {
            Pointer::Shared => None,
            Pointer::OtherWindow => Some(Pause::WrongWindow),
            Pointer::OtherMonitor => Some(Pause::WrongMonitor),
        }
    }

    fn release(&mut self, around: &mut Around) {
        self.keys.clear();
        around.out.push(Action::ReleaseAll);
    }

    /// Passes input on, if there is somewhere it may go.
    fn input(&mut self, bytes: &[u8], around: &mut Around) {
        let typed = read_input(bytes);
        let page = self.page && self.source.is_some();
        let given = match &self.control {
            Control::Given(given) => given.paused.is_none(),
            _ => false,
        };
        let action = match typed {
            // The page asks for the password, which is no control of the desktop.
            Some(typed) if page => Some(Action::PageInput(typed.input)),
            Some(typed) if given && !self.is_blocked(&typed) => {
                self.remember(&typed.input);
                Some(Action::Input(typed.input))
            }
            _ => None,
        };
        if let Some(action) = action {
            around.out.push(action);
            return;
        }
        self.dropped += 1;
        if let Control::Given(given) = &mut self.control {
            given.dropped += 1;
        }
    }

    /// Super+L would lock the screen and Ctrl+Alt+F1 to F12 leave the desktop. What the viewer says
    /// about held keys counts as well as what it pressed.
    fn is_blocked(&self, typed: &crate::message::Typed) -> bool {
        let Input::Key {
            code, down: true, ..
        } = &typed.input
        else {
            return false;
        };
        let held = |name: &str| {
            [format!("{name}Left"), format!("{name}Right")]
                .iter()
                .any(|key| self.keys.contains(key))
        };
        let function = code.strip_prefix('F').and_then(|n| n.parse().ok());
        let function = function.is_some_and(|n: u8| (1..=12).contains(&n));
        (code == "KeyL" && (typed.meta || held("Meta")))
            || (function && (typed.ctrl_alt || (held("Control") && held("Alt"))))
    }

    fn remember(&mut self, input: &Input) {
        match input {
            Input::Key {
                code, down: true, ..
            } if self.keys.len() < MAX_HELD => {
                self.keys.insert(code.clone());
            }
            Input::Key {
                code, down: false, ..
            } => {
                self.keys.remove(code);
            }
            _ => {}
        }
    }
}

pub(crate) fn refused(reason: &str) -> Value {
    json!({"type": "sessionResponse", "accepted": false, "reason": reason})
}

fn own_candidate(candidate: &Candidate) -> Value {
    json!({
        "type": "webrtcIceCandidate",
        "candidate": candidate.candidate,
        "sdpMid": candidate.mid,
        "sdpMLineIndex": candidate.line,
    })
}
