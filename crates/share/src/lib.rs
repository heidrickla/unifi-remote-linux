//! Screen sharing that a person can refuse, as a state machine: messages, answers, events and time
//! go in, and what to do comes out as [`Action`]s. There is no window, no picture, no thread and no
//! network here. How the service uses it is in docs/cloud-share-trust-api.md; the behavior follows
//! the specification and "Approval for screen sharing" in docs/design.md.
//!
//! Nothing is shared and nobody gets control except through a question to the person, see
//! [`Person`]. Seeing the screen and controlling it are two questions.

mod ask;
mod clock;
mod message;
mod record;
mod session;
mod share;

pub use ask::{
    Asker, By, COUNTDOWN, FromWindow, Notice, Person, Question, QuestionId, Reply, Silence,
    TO_SHOW, ToWindow,
};
pub use clock::Clock;
pub use message::{Button, Candidate, Input, WheelUnit};
pub use record::{ControlEnd, End, Pause, Record, Viewer};
pub use session::{Action, Media, Pointer};
pub use share::{Able, Host, Share};

/// The parsers that read what a viewer sends, for tests with random input.
#[doc(hidden)]
pub fn fuzz(bytes: &[u8]) {
    let _ = message::read(bytes);
    if let Some(message::Typed {
        input: Input::Move { x, y },
        ..
    }) = message::read_input(bytes)
    {
        assert!((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y));
    }
}
