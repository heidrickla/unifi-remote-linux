//! The service: what it knows, and what a person may ask it to do.

#[cfg(target_os = "macos")]
use crate::Refusal;
use crate::{
    backend::{Backend, Problem},
    link, machine,
    screen::Sources,
    store::{Pairing, Settings, Store},
};
#[cfg(not(target_os = "macos"))]
use connect::caller::Refusal;
use proto::{
    Secret,
    access::{AccessKey, Password, Typed},
    setup::setup_code,
};
use rustls::ClientConfig;
use serde::{Deserialize, Serialize};
use std::{
    io,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{Mutex, mpsc, oneshot, watch},
    task::{JoinHandle, spawn_blocking},
};

/// How long `stop` keeps viewers out.
pub const STOPPED_FOR: Duration = Duration::from_secs(300);
/// How long a redeemed code may wait for the person to choose a password.
const PENDING_FOR: Duration = Duration::from_secs(14 * 60);

/// Everything there is to show about the service.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub version: String,
    pub connection: Connection,
    /// Why the connection is not there, in plain words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    pub password: bool,
    #[serde(flatten)]
    pub settings: Settings,
    /// Until when `stop` keeps viewers out, in seconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_until: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionStatus>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Connection {
    Unpaired,
    Connecting,
    Online,
    Offline,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStatus {
    pub viewer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    pub source: String,
    /// Seconds since 1970.
    pub since: u64,
}

pub fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs())
}

/// What the relay connection is told to do.
#[derive(Debug)]
pub enum Order {
    /// The pairing changed.
    Reload,
    Stop,
    Close,
    Open,
    /// The service ends; answered when the session and the connection are closed.
    Quit(oneshot::Sender<()>),
}

impl From<Problem> for Refusal {
    fn from(problem: Problem) -> Self {
        Self::new(problem.code(), problem.to_string())
    }
}

/// A code that was redeemed and waits for a connection password before it can be used.
struct Pending {
    token: Secret,
    addresses: Vec<String>,
    password_required: bool,
    /// A password typed before there was a device id to make its key with.
    password: Option<Password>,
    since: Instant,
}

pub struct Service {
    pub store: Store,
    pub sources: Sources,
    pub tls: Arc<ClientConfig>,
    backend: Backend,
    status: watch::Sender<Status>,
    orders: mpsc::Sender<Order>,
    /// Held while pairing, so that two people cannot pair at once.
    pending: Mutex<Option<Pending>>,
}

impl Service {
    /// The service and the task that keeps it connected.
    pub fn start(
        store: Store,
        backend: Backend,
        sources: Sources,
        tls: Arc<ClientConfig>,
    ) -> io::Result<(Arc<Self>, JoinHandle<()>)> {
        let settings = store.settings()?;
        let status = Status {
            version: machine::VERSION.into(),
            connection: Connection::Unpaired,
            problem: None,
            device_id: None,
            password: store.password()?.is_some(),
            settings,
            stopped_until: None,
            session: None,
        };
        let (orders, inbox) = mpsc::channel(16);
        let service = Arc::new(Self {
            store,
            sources,
            tls,
            backend,
            status: watch::channel(status).0,
            orders,
            pending: Mutex::new(None),
        });
        let task = tokio::spawn(link::run(Arc::clone(&service), inbox));
        Ok((service, task))
    }

    pub fn status(&self) -> Status {
        self.status.borrow().clone()
    }

    pub fn watch(&self) -> watch::Receiver<Status> {
        self.status.subscribe()
    }

    pub fn show(&self, change: impl FnOnce(&mut Status)) {
        self.status.send_if_modified(|status| {
            let before = status.clone();
            change(status);
            *status != before
        });
    }

    pub async fn order(&self, order: Order) {
        if self.orders.send(order).await.is_err() {
            log::error!("the relay task has ended");
        }
    }

    /// Pairs with a new code, or goes on with the code that waited for a password.
    pub async fn pair(self: &Arc<Self>, code: Option<&str>) -> Result<(), Refusal> {
        let mut pending = self
            .pending
            .try_lock()
            .map_err(|_| Refusal::new("busy", "Pairing is already under way."))?;
        if self.store.pairing()?.is_some() {
            return Err(Refusal::new(
                "alreadyPaired",
                "This computer is already paired. Unpair it first to pair it again.",
            ));
        }
        if let Some(code) = code {
            let code = setup_code(code).map_err(|_| {
                Refusal::new(
                    "badCode",
                    "This is not a setup code or link from Site Manager. Copy the whole code and try again.",
                )
            })?;
            *pending = None;
            let redeemed = self
                .ask(move |backend| {
                    let addresses = machine::mac_addresses();
                    let redeemed = backend.redeem(&code, &addresses)?;
                    Ok(Pending {
                        token: redeemed.registration_token,
                        addresses,
                        password_required: redeemed.access_key_required,
                        password: None,
                        since: Instant::now(),
                    })
                })
                .await?;
            *pending = Some(redeemed);
        }
        pending.take_if(|p| p.since.elapsed() > PENDING_FOR);
        let ready = pending
            .as_ref()
            .ok_or_else(|| Refusal::new("noCode", "Enter a setup code from Site Manager."))?;
        let typed = ready.password.clone();
        let password = typed.is_some() || self.store.password()?.is_some();
        if ready.password_required && !password {
            return Err(Refusal::new(
                "passwordRequired",
                "Site Manager asked for a connection password on this computer. Set one, then finish pairing.",
            ));
        }
        let (token, addresses) = (ready.token.clone(), ready.addresses.clone());
        let registered = self
            .ask(move |backend| backend.register(&token, &addresses, password))
            .await;
        // Only an attempt that may still succeed keeps its token.
        if !matches!(&registered, Err(refusal) if refusal.code == "tryLater") {
            *pending = None;
        }
        let registered = registered?;
        if let Some(typed) = typed {
            // Before the pairing: there must be no moment in which the computer is open.
            let key = derive(typed, registered.device_id.clone()).await?;
            self.store.set_password(Some(&key), true)?;
            self.show(|status| status.password = true);
        }
        self.store.set_pairing(Some(&Pairing {
            device_id: registered.device_id,
            token: registered.credential.token,
            relay: registered.relay.url,
            ice_servers: registered.ice_servers,
            password_reported: None,
        }))?;
        log::info!("paired");
        self.report_password().await;
        self.order(Order::Reload).await;
        Ok(())
    }

    pub async fn unpair(&self) -> Result<(), Refusal> {
        if self.store.pairing()?.is_none() {
            return Err(Refusal::new("notPaired", "This computer is not paired."));
        }
        self.forget_pairing()?;
        log::info!("unpaired");
        self.order(Order::Reload).await;
        Ok(())
    }

    /// Forgets the pairing and what only made sense with it.
    pub fn forget_pairing(&self) -> io::Result<()> {
        self.store.forget_pairing()?;
        let password = self.store.password()?.is_some();
        self.show(|status| status.password = password);
        Ok(())
    }

    /// Sets what a person typed as the connection password, and gives its key. There is none yet
    /// while a pairing that waits for the password has not given this computer its device id.
    pub async fn type_password(
        self: &Arc<Self>,
        typed: &str,
    ) -> Result<Option<AccessKey>, Refusal> {
        let typed =
            Typed::read(typed).map_err(|error| Refusal::new("badPassword", sentence(&error.0)))?;
        let password = match typed {
            Typed::Key(key) => {
                self.set_password(Some(&key), false).await?;
                return Ok(Some(key));
            }
            Typed::Password(password) => password,
        };
        if let Some(pairing) = self.store.pairing()? {
            let key = derive(password, pairing.device_id).await?;
            self.set_password(Some(&key), true).await?;
            return Ok(Some(key));
        }
        match self.pending.lock().await.as_mut() {
            Some(pending) => {
                pending.password = Some(password);
                Ok(None)
            }
            None => Err(Refusal::new(
                "notPaired",
                "Pair this computer first. A password of your own is tied to the pairing.",
            )),
        }
    }

    /// Sets or removes the connection password and tells UniFi which.
    pub async fn set_password(
        self: &Arc<Self>,
        key: Option<&AccessKey>,
        typed: bool,
    ) -> Result<(), Refusal> {
        self.store.set_password(key, typed)?;
        let set = key.is_some();
        self.show(|status| status.password = set);
        log::info!(
            "connection password {}",
            if set { "set" } else { "removed" }
        );
        self.report_password().await;
        Ok(())
    }

    /// Tells UniFi whether there is a password, unless it knows. What fails is tried again after
    /// the next connection to the relay.
    pub async fn report_password(self: &Arc<Self>) {
        let (Ok(Some(pairing)), Ok(password)) = (self.store.pairing(), self.store.password())
        else {
            return;
        };
        let set = password.is_some();
        if pairing.password_reported == Some(set) {
            return;
        }
        let token = pairing.token.clone();
        match self.ask(move |b| b.report_password(&token, set)).await {
            Ok(recorded) => {
                // The pairing may have changed while the answer was on its way.
                if let Ok(Some(current)) = self.store.pairing()
                    && current.token == pairing.token
                {
                    let saved = self.store.set_pairing(Some(&Pairing {
                        password_reported: Some(recorded),
                        ..current
                    }));
                    if let Err(error) = saved {
                        log::warn!("saving the pairing: {error}");
                    }
                }
            }
            Err(error) => log::warn!("reporting the connection password: {error}"),
        }
    }

    pub async fn close(&self, closed: bool) -> Result<(), Refusal> {
        self.change(|settings| settings.closed = closed)?;
        self.order(if closed { Order::Close } else { Order::Open })
            .await;
        Ok(())
    }

    /// Changes the settings. A running session follows only what `session` says it does.
    pub fn change(&self, change: impl FnOnce(&mut Settings)) -> Result<(), Refusal> {
        let mut settings = self.store.settings()?;
        change(&mut settings);
        self.store.set_settings(&settings)?;
        self.show(|status| status.settings = settings);
        Ok(())
    }

    /// Calls the backend without holding up the rest of the service.
    async fn ask<T: Send + 'static>(
        self: &Arc<Self>,
        call: impl FnOnce(&Backend) -> Result<T, Problem> + Send + 'static,
    ) -> Result<T, Refusal> {
        let service = Arc::clone(self);
        spawn_blocking(move || call(&service.backend))
            .await
            .map_err(|_| Refusal::new("internal", "The service failed. Its journal says more."))?
            .map_err(Refusal::from)
    }
}

/// Makes the key of a password, which takes a good part of a second by design.
async fn derive(password: Password, device: String) -> Result<AccessKey, Refusal> {
    spawn_blocking(move || password.key(&device))
        .await
        .map_err(|_| Refusal::new("internal", "The service failed. Its journal says more."))
}

fn sentence(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters.next().map(|c| c.to_ascii_uppercase());
    first.into_iter().chain(letters).chain(['.']).collect()
}
