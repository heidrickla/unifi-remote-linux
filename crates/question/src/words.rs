//! What the windows say. A name and a reason come from the viewer, so they stand in quotes or alone on
//! their line and cannot pass for words of ours.

use share::{Asker, Question, Silence};

pub fn asker(question: &Question) -> &Asker {
    match question {
        Question::View { asker, .. }
        | Question::Extend { asker, .. }
        | Question::Control { asker } => asker,
    }
}

pub fn title(question: &Question) -> String {
    let name = name(asker(question));
    match question {
        Question::View { .. } => format!("{name} wants to see your screen"),
        Question::Extend { minutes, .. } => {
            format!(
                "{name} wants to see your screen for {} more",
                time(*minutes)
            )
        }
        Question::Control { .. } => format!("{name} wants to use your mouse and keyboard"),
    }
}

pub fn details(question: &Question) -> String {
    let asker = asker(question);
    let mut lines = vec![match asker.role.as_str() {
        "" => format!("From: {}", asker.site),
        role => format!("From: {} ({role})", asker.site),
    }];
    if let Question::View {
        reason, minutes, ..
    } = question
    {
        let reason = if reason.is_empty() {
            "not given"
        } else {
            reason
        };
        lines.push(format!("Reason: {reason}"));
        lines.push(format!("For: {}", time(*minutes)));
    }
    if matches!(question, Question::Control { .. }) {
        lines.push("You can take it back at any time.".into());
    }
    lines.join("\n")
}

/// What happens if nobody answers.
pub fn silence(question: &Question, silence: Silence, seconds: u64) -> String {
    let what = match (question, silence) {
        (_, Silence::Refuses) => "this is refused".into(),
        (Question::View { asker, .. }, _) => format!("{} sees your screen", name(asker)),
        (Question::Extend { asker, .. }, _) => format!("{} goes on seeing it", name(asker)),
        (Question::Control { asker }, _) => format!("{} can use them", name(asker)),
    };
    let seconds = match seconds {
        1 => "1 second".into(),
        many => format!("{many} seconds"),
    };
    format!("If you do not answer, {what} in {seconds}.")
}

pub fn name(asker: &Asker) -> String {
    match asker.name.as_str() {
        "" => "Someone".into(),
        name => format!("“{name}”"),
    }
}

fn time(minutes: u32) -> String {
    match (minutes / 60, minutes % 60) {
        (0, 1) => "1 minute".into(),
        (0, minutes) => format!("{minutes} minutes"),
        (1, 0) => "1 hour".into(),
        (hours, 0) => format!("{hours} hours"),
        (hours, minutes) => format!("{hours} h {minutes} min"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ann(role: &str) -> Asker {
        Asker {
            name: "Ann".into(),
            role: role.into(),
            site: "Acme".into(),
        }
    }

    #[test]
    fn a_question_says_who_why_and_for_how_long() {
        let question = Question::View {
            asker: ann("Admin"),
            reason: "printer".into(),
            minutes: 90,
        };
        assert_eq!(title(&question), "“Ann” wants to see your screen");
        assert_eq!(
            details(&question),
            "From: Acme (Admin)\nReason: printer\nFor: 1 h 30 min"
        );
        assert_eq!(
            silence(&question, Silence::Allows, 30),
            "If you do not answer, “Ann” sees your screen in 30 seconds."
        );
        assert_eq!(
            silence(&question, Silence::Refuses, 1),
            "If you do not answer, this is refused in 1 second."
        );
    }

    #[test]
    fn control_and_more_time_have_their_own_words() {
        let control = Question::Control { asker: ann("") };
        assert!(title(&control).contains("mouse and keyboard"));
        assert!(details(&control).starts_with("From: Acme\n"));
        let more = Question::Extend {
            asker: ann(""),
            minutes: 60,
        };
        assert_eq!(
            title(&more),
            "“Ann” wants to see your screen for 1 hour more"
        );
    }
}
