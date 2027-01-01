#[path = "../../agent/src/remote/mod.rs"]
mod remote;
use remote::{backend, codec, link, network, peer, rate, service, session, shortcut, store, tls, video};
pub use store::Priority;
mod machine;
mod screen;
mod logind {
    #[derive(Clone, Debug)]
    pub struct Desktop;
}
#[derive(Debug)]
pub struct Refusal {
    code: String,
    words: String,
}
impl Refusal {
    fn new(code: &str, words: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            words: words.into(),
        }
    }
}
impl From<std::io::Error> for Refusal {
    fn from(e: std::io::Error) -> Self {
        Self::new("storage", e.to_string())
    }
}
impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.words)
    }
}
use serde::Deserialize;
use serde_json::json;
use service::{Order, Service};
use std::{
    io::{self, BufRead},
    path::PathBuf,
    sync::Arc,
};
use tokio::sync::{mpsc, oneshot};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
enum Action {
    Pair { code: String },
    Password { password: String },
    Unpair,
    Stop,
    Pause,
    Resume,
    ViewOnly { enabled: bool },
}
async fn act(service: &Arc<Service>, action: Action) -> Result<(), Refusal> {
    match action {
        Action::Pair { code } => service.pair(Some(&code)).await,
        Action::Password { password } => {
            if service.type_password(&password).await?.is_none() {
                service.pair(None).await?;
            }
            Ok(())
        }
        Action::Unpair => service.unpair().await,
        Action::Stop => {
            service.order(Order::Stop).await;
            Ok(())
        }
        Action::Pause => service.close(true).await,
        Action::Resume => service.close(false).await,
        // Running::follow replaces the desktop helper when its input grant changes.
        // Order::Stop is reserved for an explicit five-minute access cooldown.
        Action::ViewOnly { enabled } => service.change(|s| s.view_only = enabled),
    }
}

#[tokio::main(worker_threads = 2)]
async fn main() -> io::Result<()> {
    let path = PathBuf::from(std::env::var_os("HOME").ok_or(io::ErrorKind::NotFound)?)
        .join("Library/Application Support/Northstar");
    let store = store::Store::open(&path)?;
    // Hold the directory lock for the whole process to prevent competing relay registrations.
    let _lock = std::fs::File::open(&path)?;
    _lock.try_lock().map_err(io::Error::other)?;
    let backend = backend::Backend::new(backend::PRODUCTION).map_err(io::Error::other)?;
    let (service, mut task) = Service::start(store, backend, screen::Sources, tls::client(None)?)?;
    let mut status = service.watch();
    let (tx, mut rx) = mpsc::channel(8);
    // Read the blocking UI pipe off the async runtime so relay heartbeats continue while idle.
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            if line.len() > 4096 {
                break;
            }
            if let Ok(a) = serde_json::from_str::<Action>(&line)
                && tx.blocking_send(a).is_err()
            {
                break;
            }
        }
    });
    println!("{}", json!({"state":service.status()}));
    loop {
        tokio::select! {
            _ = &mut task => return Err(io::Error::other("relay stopped")),
            changed = status.changed() => {
                if changed.is_err() { break; }
                println!("{}", json!({"state": *status.borrow_and_update()}));
            },
            command = rx.recv() => {
                let Some(command) = command else { break };
                match act(&service, command).await {
                    Ok(()) => println!("{}", json!({"ok": true})),
                    Err(e) => println!("{}", json!({"error": e.code, "message": e.words})),
                }
            }
        }
    }
    let (tx, rx) = oneshot::channel();
    service.order(Order::Quit(tx)).await;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(11), rx).await;
    Ok(())
}

#[cfg(test)]
mod native_tests {
    use super::*;
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn local_pairing_and_relay() {
        let mock = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/mock");
        let mut child = tokio::process::Command::new(mock)
            .kill_on_drop(true)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("build mock with cargo build -p mock --bin mock first");
        use tokio::io::AsyncBufReadExt;
        let url = tokio::io::BufReader::new(child.stdout.take().unwrap())
            .lines()
            .next_line()
            .await
            .unwrap()
            .unwrap();
        assert!(url.starts_with("http://127.0.0.1:"));
        let post = |path: &str| {
            std::process::Command::new("/usr/bin/curl")
                .args([
                    "--noproxy",
                    "*",
                    "-fsS",
                    "--max-time",
                    "5",
                    "-X",
                    "POST",
                    &format!("{url}/test/{path}"),
                ])
                .output()
                .unwrap()
                .stdout
        };
        let dir = std::env::temp_dir().join(format!(
            "northstar-test-{}-{}",
            std::process::id(),
            service::now()
        ));
        std::fs::create_dir(&dir).unwrap();
        let (s, _) = Service::start(
            store::Store::open(&dir).unwrap(),
            backend::Backend::new(&url).unwrap(),
            screen::Sources,
            tls::client(None).unwrap(),
        )
        .unwrap();
        let code = String::from_utf8(post("code")).unwrap();
        assert_eq!(
            s.pair(Some("wrong-device-code")).await.unwrap_err().code,
            "wrongDevice"
        );
        s.pair(Some(&code)).await.unwrap();
        let mut watcher = s.watch();
        tokio::time::timeout(
            std::time::Duration::from_secs(8),
            watcher.wait_for(|s| s.connection == service::Connection::Online),
        )
        .await
        .unwrap()
        .unwrap();
        let report: serde_json::Value = serde_json::from_slice(&post("record")).unwrap();
        assert_eq!(report["faults"], json!([]));
        assert_eq!(report["online"], true);
        // A loopback viewer receives a real WebRTC offer. No answer is sent, so
        // this check cannot start screen capture or request input privileges.
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::{connect_async, tungstenite::Message};
        let (mut viewer, _) = connect_async(format!("ws://{}/viewer", &url[7..]))
            .await
            .unwrap();
        let _hello = viewer.next().await.unwrap().unwrap();
        viewer
            .send(Message::text(
                json!({"type":"request","ops":["view"]}).to_string(),
            ))
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(12), async {
            while let Some(Ok(msg)) = viewer.next().await {
                if !msg.is_text() {
                    continue;
                }
                let obj: serde_json::Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
                assert_ne!(obj["type"], "declined");
                if obj["type"] == "offer" {
                    assert!(
                        obj["sdp"]
                            .as_str()
                            .unwrap()
                            .to_lowercase()
                            .contains("h264/90000")
                    );
                    return;
                }
            }
            panic!("Viewer disconnected before offer");
        })
        .await
        .unwrap();
        viewer.close(None).await.unwrap();
        act(&s, Action::Pause).await.unwrap();
        assert!(s.status().settings.closed);
        act(&s, Action::Resume).await.unwrap();
        // An active session follows the live view-only policy without invoking
        // the explicit Stop cooldown. A synthetic status avoids screen capture.
        s.show(|status| {
            status.session = Some(service::SessionStatus {
                viewer: "mock viewer".into(),
                address: None,
                source: "desktop".into(),
                since: service::now(),
            });
        });
        act(&s, Action::ViewOnly { enabled: true }).await.unwrap();
        assert!(s.status().settings.view_only);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(s.status().stopped_until.is_none());
        act(&s, Action::ViewOnly { enabled: false }).await.unwrap();
        assert!(!s.status().settings.view_only);
        s.unpair().await.unwrap();
        assert!(s.store.pairing().unwrap().is_none());
        child.kill().await.unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
