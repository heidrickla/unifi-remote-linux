//! Calls to NetworkManager and signals from it, without waiting longer than asked.

use crate::error::{Error, Result};
use std::{
    pin::Pin,
    task::{Context, Poll, Waker},
    time::Duration,
};
use zbus::{
    Connection, MatchRule, Message, MessageStream, OwnedVariant, export::futures_core::Stream,
    message::Type,
};

pub const MANAGER: &str = "org.freedesktop.NetworkManager";
pub const ROOT: &str = "/org/freedesktop/NetworkManager";
pub const SETTINGS: &str = "/org/freedesktop/NetworkManager/Settings";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const SUPPLICANT: &str = "fi.w1.wpa_supplicant1";

pub struct Bus(Connection);

/// The error's name only: its text can quote what was sent.
fn refused(error: zbus::Error) -> Error {
    let name = match &error {
        zbus::Error::MethodError(name, ..) => name.as_str().to_owned(),
        zbus::Error::FDO(error) => {
            use zbus::fdo::Error as Fdo;
            match **error {
                Fdo::ServiceUnknown(_) | Fdo::NameHasNoOwner(_) => return Error::NoNetworkManager,
                Fdo::UnknownObject(_) | Fdo::UnknownMethod(_) => GONE.to_owned(),
                Fdo::AccessDenied(_) => "AccessDenied".to_owned(),
                Fdo::NoReply(_) | Fdo::TimedOut(_) => return Error::TimedOut,
                _ => "D-Bus error".to_owned(),
            }
        }
        zbus::Error::InputOutput(_) => return Error::NoNetworkManager,
        _ => "unexpected answer".to_owned(),
    };
    let short = name.strip_prefix(MANAGER).unwrap_or(&name);
    Error::NetworkManager(short.trim_start_matches('.').to_owned())
}

/// What a call to an object that no longer exists fails with.
pub const GONE: &str = "UnknownObject";

impl Bus {
    /// Asks the bus first, so that a NetworkManager someone turned off is not started.
    pub fn open() -> Result<Self> {
        zbus::block_on(async {
            let bus = zbus::connection::Builder::system()
                .method_timeout(Duration::from_secs(25))
                .build()
                .await
                .map_err(|_| Error::NoNetworkManager)?;
            let names = zbus::fdo::DBusProxy::new(&bus).await.map_err(refused)?;
            let name =
                zbus::names::BusName::try_from(MANAGER).map_err(|_| Error::NoNetworkManager)?;
            match names.name_has_owner(name).await {
                Ok(true) => Ok(Self(bus)),
                _ => Err(Error::NoNetworkManager),
            }
        })
    }

    /// `part` is the interface's name after NetworkManager's own.
    pub fn call<B, R>(&self, path: &str, part: &str, method: &str, body: &B) -> Result<R>
    where
        B: serde::Serialize + zbus::DynamicType,
        R: for<'d> zbus::wire::DynamicDeserialize<'d>,
    {
        let interface = format!("{MANAGER}{part}");
        let call = self
            .0
            .call_method(Some(MANAGER), path, Some(interface.as_str()), method, body);
        let answer = zbus::block_on(call).map_err(refused)?;
        answer.body().deserialize().map_err(refused)
    }

    pub fn get<T: TryFrom<OwnedVariant>>(&self, path: &str, part: &str, name: &str) -> Result<T> {
        self.property(MANAGER, path, &format!("{MANAGER}{part}"), name)
    }

    pub fn set(&self, path: &str, part: &str, name: &str, value: bool) -> Result<()> {
        let body = (format!("{MANAGER}{part}"), name, zbus::Variant::from(value));
        let call = self
            .0
            .call_method(Some(MANAGER), path, Some(PROPERTIES), "Set", &body);
        zbus::block_on(call).map(|_| ()).map_err(refused)
    }

    fn property<T: TryFrom<OwnedVariant>>(
        &self,
        service: &str,
        path: &str,
        interface: &str,
        name: &str,
    ) -> Result<T> {
        let body = (interface, name);
        let call = self
            .0
            .call_method(Some(service), path, Some(PROPERTIES), "Get", &body);
        let answer = zbus::block_on(call).map_err(refused)?;
        let value: OwnedVariant = answer.body().deserialize().map_err(refused)?;
        T::try_from(value).map_err(|_| refused(zbus::Error::IncorrectType))
    }

    fn signals(&self, rule: zbus::Result<MatchRule>) -> Result<Signals> {
        let rule = rule.map_err(refused)?;
        zbus::block_on(MessageStream::for_match_rule(rule, &self.0, None))
            .map(Signals)
            .map_err(refused)
    }

    /// A device's `StateChanged`: new state, old state, reason.
    pub fn device_states(&self, device: &str) -> Result<Signals> {
        self.signals(
            MatchRule::builder()
                .msg_type(Type::Signal)
                .sender(MANAGER)
                .path(device)
                .interface("org.freedesktop.NetworkManager.Device")
                .member("StateChanged")
                .build(),
        )
    }

    /// What NetworkManager itself reports: adapters that come and go, and its state.
    pub fn changes(&self) -> Result<Signals> {
        self.signals(
            MatchRule::builder()
                .msg_type(Type::Signal)
                .sender(MANAGER)
                .path(ROOT)
                .interface(MANAGER)
                .build(),
        )
    }

    /// How sign-ins go on, from the program that does them: NetworkManager passes on only that one
    /// failed, not that the server's certificate was the wrong one.
    pub fn sign_ins(&self) -> Result<Signals> {
        self.signals(
            MatchRule::builder()
                .msg_type(Type::Signal)
                .sender(SUPPLICANT)
                .interface("fi.w1.wpa_supplicant1.Interface")
                .member("EAP")
                .build(),
        )
    }

    /// Whether a message of [`Bus::sign_ins`] is about this interface. True when that can no longer
    /// be asked.
    pub fn is_about(&self, message: &Message, interface: &str) -> bool {
        let header = message.header();
        let Some(path) = header.path() else {
            return false;
        };
        let kind = "fi.w1.wpa_supplicant1.Interface";
        match self.property::<String>(SUPPLICANT, path.as_str(), kind, "Ifname") {
            Ok(name) => name == interface,
            Err(_) => true,
        }
    }
}

pub struct Signals(MessageStream);

impl Iterator for Signals {
    type Item = Message;

    /// A message that has already come, without waiting for one.
    fn next(&mut self) -> Option<Message> {
        let mut context = Context::from_waker(Waker::noop());
        match Pin::new(&mut self.0).poll_next(&mut context) {
            Poll::Ready(Some(message)) => message.ok(),
            _ => None,
        }
    }
}
