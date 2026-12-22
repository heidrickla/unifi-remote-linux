//! The two windows on the person's desktop, each a process of its own: a question that crashes takes
//! nothing with it, and killing it is no answer.

use share::{FromWindow, Notice, QuestionId, Reply, ToWindow};
use std::{
    io,
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
    sync::mpsc,
};

/// From the window with this number: what it said, or `None` when it ended.
pub struct Heard {
    number: u32,
    said: Option<FromWindow>,
}

pub enum Lost {
    Question,
    Shared(String),
}

struct Window {
    number: u32,
    to: ChildStdin,
    /// Killed when it is let go of.
    _child: Child,
}

impl Window {
    async fn tell(&mut self, message: &ToWindow) -> io::Result<()> {
        let mut line = serde_json::to_vec(message)?;
        line.push(b'\n');
        self.to.write_all(&line).await
    }
}

pub struct Windows {
    program: PathBuf,
    to: mpsc::Sender<Heard>,
    opened: u32,
    question: Option<(Window, QuestionId)>,
    /// The question before. A refusal that was on its way when it was settled still counts.
    settled: Option<(u32, QuestionId)>,
    shared: Option<Window>,
    /// What the window of the session was told, for another one in its place.
    told: Vec<Notice>,
    again: bool,
}

impl Windows {
    pub fn new(program: PathBuf, to: mpsc::Sender<Heard>) -> Self {
        Self {
            program,
            to,
            opened: 0,
            question: None,
            settled: None,
            shared: None,
            told: Vec::new(),
            again: false,
        }
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    fn open(&mut self, arguments: &[&str]) -> io::Result<Window> {
        self.opened += 1;
        let mut child = Command::new(&self.program)
            .args(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let pipes = child.stdin.take().zip(child.stdout.take());
        let (to, from) = pipes.ok_or(io::ErrorKind::BrokenPipe)?;
        let (number, heard) = (self.opened, self.to.clone());
        tokio::spawn(async move {
            let mut lines = BufReader::new(from).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(said) = serde_json::from_str(&line) else {
                    break;
                };
                let said = Some(said);
                if heard.send(Heard { number, said }).await.is_err() {
                    return;
                }
            }
            let _ = heard.send(Heard { number, said: None }).await;
        });
        Ok(Window {
            number,
            to,
            _child: child,
        })
    }

    pub async fn ask(&mut self, ask: &ToWindow, id: QuestionId, locked: bool) -> io::Result<()> {
        self.question = None;
        let arguments: &[&str] = if locked { &["--behind-lock"] } else { &[] };
        let mut window = self.open(arguments)?;
        window.tell(ask).await?;
        self.question = Some((window, id));
        Ok(())
    }

    pub fn is_asking(&self) -> bool {
        self.question.is_some()
    }

    pub fn end_question(&mut self) {
        let ended = self.question.take();
        self.settled = ended.map(|(window, id)| (window.number, id));
    }

    /// The same for one that was not answered yet: gives its number.
    pub fn end_question_early(&mut self) -> Option<QuestionId> {
        self.question.take().map(|(_, id)| id)
    }

    /// Keeps the window that says who sees the screen as true as the session.
    pub async fn tell(&mut self, notice: &Notice) -> io::Result<()> {
        match notice {
            Notice::Shared { .. } => {
                self.told = vec![notice.clone()];
                self.again = true;
                self.open_shared().await
            }
            Notice::Controlled { .. } | Notice::ControlEnded => {
                self.told.truncate(1);
                self.told.push(notice.clone());
                match &mut self.shared {
                    // One that has just died is replaced, and hears it then.
                    Some(window) => window
                        .tell(&ToWindow::Tell(notice.clone()))
                        .await
                        .or(Ok(())),
                    None => Ok(()),
                }
            }
            Notice::Ended => {
                self.end_shared();
                Ok(())
            }
            Notice::CannotShare(_) => Ok(()),
        }
    }

    async fn open_shared(&mut self) -> io::Result<()> {
        self.shared = None;
        let mut window = self.open(&[])?;
        for notice in &self.told {
            window.tell(&ToWindow::Tell(notice.clone())).await?;
        }
        self.shared = Some(window);
        Ok(())
    }

    pub fn end_shared(&mut self) {
        self.shared = None;
        self.told.clear();
    }

    pub fn close(&mut self) {
        self.end_question();
        self.end_shared();
    }

    /// What the service should hear of it. A window that is not open any more says nothing.
    pub async fn hear(&mut self, heard: Heard) -> Result<Option<FromWindow>, Lost> {
        let Heard { number, said } = heard;
        if let Some((window, id)) = &self.question
            && window.number == number
        {
            return match said {
                Some(FromWindow::Shown(_)) => Ok(Some(FromWindow::Shown(*id))),
                Some(FromWindow::Answer(_, reply)) if reply != Reply::Gone => {
                    Ok(Some(FromWindow::Answer(*id, reply)))
                }
                Some(_) => Ok(None),
                None => Err(Lost::Question),
            };
        }
        if let (Some((settled, id)), Some(FromWindow::Answer(_, Reply::Refuse))) =
            (self.settled, &said)
            && settled == number
        {
            return Ok(Some(FromWindow::Answer(id, Reply::Refuse)));
        }
        if self
            .shared
            .as_ref()
            .is_none_or(|open| open.number != number)
        {
            return Ok(None);
        }
        match said {
            Some(said @ (FromWindow::Stop | FromWindow::RevokeControl)) => Ok(Some(said)),
            Some(_) => Ok(None),
            None if std::mem::take(&mut self.again) => {
                let opened = self.open_shared().await;
                opened.map_or_else(|error| Err(Lost::Shared(error.to_string())), |()| Ok(None))
            }
            None => Err(Lost::Shared("it ended twice".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use share::{Asker, By, Question, Silence};
    use std::os::unix::fs::PermissionsExt;

    /// A stand-in for the window's program, which repeats the lines of its script.
    fn windows(name: &str, script: &str) -> (Windows, mpsc::Receiver<Heard>, PathBuf) {
        let path = std::env::temp_dir().join(format!("uur-window-{name}-{}", std::process::id()));
        std::fs::write(&path, format!("#!/bin/bash\n{script}")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (to, heard) = mpsc::channel(8);
        (Windows::new(path.clone(), to), heard, path)
    }

    fn ann() -> Asker {
        Asker {
            name: "Ann".into(),
            role: String::new(),
            site: "Acme".into(),
        }
    }

    fn question() -> (ToWindow, QuestionId) {
        let id: QuestionId = serde_json::from_str("7").unwrap();
        let asker = ann();
        let question = Question::Control { asker };
        let silence = Silence::Allows;
        (
            ToWindow::Ask {
                id,
                question,
                silence,
            },
            id,
        )
    }

    #[tokio::test]
    async fn a_question_is_answered_by_its_own_window_and_a_dead_one_is_no_answer() {
        let script = r#"read -r line; [ "$1" = --behind-lock ] && echo '{"shown":7}'
echo '"stop"'; echo '{"answer":[99,"refuse"]}'; [[ $line == *control* ]] || echo wrong"#;
        let (mut windows, mut heard, path) = windows("ask", script);
        let (ask, id) = question();
        windows.ask(&ask, id, true).await.unwrap();
        let mut said = Vec::new();
        for _ in 0..3 {
            let next = heard.recv().await.unwrap();
            said.push(windows.hear(next).await.ok().flatten());
        }
        // It stops no session, and it answers only what it was asked.
        assert_eq!(
            said,
            [
                Some(FromWindow::Shown(id)),
                None,
                Some(FromWindow::Answer(id, Reply::Refuse))
            ]
        );
        let ended = heard.recv().await.unwrap();
        assert!(matches!(windows.hear(ended).await, Err(Lost::Question)));
        // A window that was withdrawn is not missed, but its refusal counts.
        windows.ask(&ask, id, false).await.unwrap();
        let mut late = Vec::new();
        while late.len() < 3 {
            late.push(heard.recv().await.unwrap());
        }
        windows.end_question();
        let mut said = Vec::new();
        for one in late {
            said.push(windows.hear(one).await.ok().unwrap());
        }
        let refused = Some(FromWindow::Answer(id, Reply::Refuse));
        assert_eq!(said, [None, refused, None]);
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn the_window_of_a_session_comes_back_once() {
        let (mut windows, mut heard, path) = windows("shared", "read -r line; echo '\"stop\"'");
        let notice = Notice::Shared {
            asker: ann(),
            by: By::Person,
        };
        windows.tell(&notice).await.unwrap();
        for last in [false, true] {
            let said = heard.recv().await.unwrap();
            assert_eq!(
                windows.hear(said).await.ok().flatten(),
                Some(FromWindow::Stop)
            );
            let ended = heard.recv().await.unwrap();
            assert_eq!(windows.hear(ended).await.is_err(), last);
        }
        std::fs::remove_file(path).unwrap();
    }
}
