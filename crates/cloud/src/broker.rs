//! One connection to the message broker, from the signed address to the last message.

use crate::{
    CLIENT,
    error::{Error, Result},
    mqtt::{self, Packet},
    pass::Pass,
    sign::hex,
    wake::Waiter,
};
use account::{Line, Messages, Platform};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use std::{
    os::fd::{AsFd, BorrowedFd},
    time::{Duration, Instant},
};

/// Every topic of ours begins with this one, and the broker allows no other.
const ROOT: &str = "client";
const HANDSHAKE: Duration = Duration::from_secs(15);
/// After so long without a word the broker is asked whether it is still there.
const QUIET: Duration = Duration::from_secs(30);
const ANSWER: Duration = Duration::from_secs(10);
/// What the broker is told; it waits half as long again.
const KEEP_ALIVE: u16 = 60;

pub(crate) struct Message {
    pub topic: String,
    pub payload: Vec<u8>,
}

pub(crate) struct Broker {
    messages: Messages,
    arrived: Vec<u8>,
    pub pass: Pass,
    /// When the other end last said something, and since when it owes an answer.
    heard: Duration,
    asked: Option<Duration>,
}

impl Broker {
    /// Connects and subscribes to `client/<identity>/<topic>`. Blocks for at most a minute.
    pub fn connect(
        line: &Line,
        platform: &dyn Platform,
        pass: Pass,
        name: &str,
        topic: &str,
    ) -> Result<Self> {
        let path = pass.path(platform.wall_ms());
        let messages = line
            .messages(&pass.broker, &path, "mqtt", mqtt::MAX_PACKET)
            .map_err(|error| match error {
                // The keys are a minute old at most, so it is not they that are refused.
                account::Error::Server { status: 403, .. } => Error::AppRefused,
                other => other.into(),
            })?;
        let mut new = Self {
            messages,
            arrived: Vec::new(),
            heard: platform.uptime(),
            asked: None,
            pass,
        };
        let client = format!("{CLIENT}-{name}-{}", random_name()?);
        let topic = format!("{ROOT}/{}/{topic}", new.pass.identity);
        let end = Instant::now() + HANDSHAKE;
        new.messages.send(mqtt::connect(&client, KEEP_ALIVE))?;
        if new.answer(end)? != Packet::Connected(true) {
            return Err(Error::AppRefused);
        }
        new.messages.send(mqtt::subscribe(&topic))?;
        if new.answer(end)? != Packet::Subscribed(true) {
            return Err(Error::AppRefused);
        }
        Ok(new)
    }

    /// The answer to what was just sent. It comes before any message.
    fn answer(&mut self, end: Instant) -> Result<Packet> {
        let mut waiter = Waiter::new()?;
        loop {
            if let Some(packet) = self.next_packet()? {
                return Ok(packet);
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::Lost);
            }
            waiter.wait(Some(self.as_fd()), left);
        }
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            if let Some(packet) = mqtt::take(&mut self.arrived).map_err(|_| Error::Lost)? {
                return Ok(Some(packet));
            }
            match self.messages.receive()? {
                Some(bytes) => self.arrived.extend(bytes),
                None => return Ok(None),
            }
        }
    }

    /// The next message that has arrived, without waiting.
    pub fn receive(&mut self, now: Duration) -> Result<Option<Message>> {
        while let Some(packet) = self.next_packet()? {
            self.heard = now;
            self.asked = None;
            match packet {
                Packet::Message { topic, payload } => return Ok(Some(Message { topic, payload })),
                Packet::Pong => {}
                Packet::Connected(_) | Packet::Subscribed(_) => return Err(Error::Lost),
            }
        }
        Ok(None)
    }

    /// Publishes to `client/<identity>/<topic>`.
    pub fn publish(&mut self, topic: &str, payload: &[u8]) -> Result<()> {
        let topic = format!("{ROOT}/{}/{topic}", self.pass.identity);
        Ok(self.messages.send(mqtt::publish(&topic, payload))?)
    }

    /// Asks a quiet broker whether it is there. Fails when it does not say so in time.
    pub fn check(&mut self, now: Duration) -> Result<()> {
        match self.asked {
            Some(asked) if now >= asked + ANSWER => Err(Error::Lost),
            None if now >= self.heard + QUIET => {
                self.asked = Some(now);
                Ok(self.messages.send(mqtt::PING.to_vec())?)
            }
            _ => Ok(()),
        }
    }

    /// When `check` has something to do again.
    pub fn next_check(&self) -> Duration {
        match self.asked {
            Some(asked) => asked + ANSWER,
            None => self.heard + QUIET,
        }
    }
}

impl AsFd for Broker {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.messages.as_fd()
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        let _ = self.messages.send(mqtt::DISCONNECT.to_vec());
    }
}

pub(crate) fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Error::Internal("no random numbers"))?;
    Ok(bytes)
}

fn random_name() -> Result<String> {
    Ok(hex(&random::<4>()?))
}
