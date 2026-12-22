//! The HTTPS calls that pair this machine and report whether it has a connection password.

use crate::{machine, tls};
use proto::{
    Secret,
    setup::{
        AccessKeyRequired, Capabilities, PLATFORM, Redeem, Redeemed, Refusal, Register, Registered,
        is_loopback,
    },
    strict,
};
use serde::{Serialize, de::DeserializeOwned};
use std::{fmt, thread, time::Duration};
use ureq::{
    Agent,
    http::{HeaderMap, Method, Request, header::RETRY_AFTER},
    tls::{RootCerts, TlsConfig, TlsProvider},
};

pub const PRODUCTION: &str = "https://remote-agent-be.unifi-ur.svc.ui.com";
const LIMIT: Duration = Duration::from_secs(30);
const TRIES: u32 = 3;

pub struct Backend {
    http: Agent,
    base: String,
    /// The backend is on this machine, as in tests, so its relay may be too.
    pub loopback: bool,
}

/// Why pairing or reporting did not work, in words for the person who asked.
#[derive(Debug, PartialEq, Eq)]
pub enum Problem {
    Code,
    WrongDevice,
    TooMany { seconds: Option<u64> },
    Revoked,
    Refused(String),
    Later(String),
}

impl Problem {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Code => "codeRefused",
            Self::WrongDevice => "wrongDevice",
            Self::TooMany { .. } => "tooManyTries",
            Self::Revoked => "revoked",
            Self::Refused(_) => "refused",
            Self::Later(_) => "tryLater",
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Code => f.write_str(
                "UniFi does not accept this setup code. It may have expired or been used already. Make a new one in Site Manager and try again.",
            ),
            Self::WrongDevice => f.write_str(
                "This setup code was made for another computer. In Site Manager, open this computer under Clients and make the code there.",
            ),
            Self::TooMany {
                seconds: Some(seconds),
            } => write!(f, "Too many tries. Wait {seconds} seconds and try again."),
            Self::TooMany { seconds: None } => {
                f.write_str("Too many tries. Wait a few minutes and try again.")
            }
            Self::Revoked => f.write_str(
                "UniFi no longer accepts this computer. Remove it in Site Manager, make a new setup code and pair again.",
            ),
            Self::Refused(why) => write!(f, "UniFi refused the request ({why})."),
            Self::Later(why) => write!(
                f,
                "UniFi could not be reached or could not answer ({why}). Check the internet connection and try again later."
            ),
        }
    }
}

struct Answer {
    status: u16,
    headers: HeaderMap,
    body: String,
}

impl Answer {
    fn read<T: DeserializeOwned>(&self) -> Result<T, Problem> {
        strict::parse(&self.body).map_err(|error| Problem::Later(error.to_string()))
    }

    fn error(&self) -> String {
        strict::parse::<Refusal>(&self.body).map_or_else(|_| String::new(), |r| r.error)
    }

    fn problem(&self) -> Problem {
        match (self.status, self.error().as_str()) {
            (429, _) | (_, "tooManyRequests") => Problem::TooMany {
                seconds: self
                    .headers
                    .get(RETRY_AFTER)
                    .and_then(|value| value.to_str().ok()?.trim().parse().ok()),
            },
            (_, "wrongDevice") => Problem::WrongDevice,
            (_, "tokenNotRedeemable") => Problem::Code,
            (401, _) | (_, "deviceRevoked") => Problem::Revoked,
            (408 | 425 | 500.., _) => Problem::Later(format!("answer {}", self.status)),
            (status, "malformed") => Problem::Refused(format!("{status}, malformed")),
            (status @ 400..500, _) => Problem::Refused(status.to_string()),
            (status, _) => Problem::Later(format!("answer {status}")),
        }
    }
}

impl Backend {
    pub fn new(address: &str) -> Result<Self, String> {
        let base = address.trim_end_matches('/').to_owned();
        let loopback = match base.split_once("://") {
            Some(("https", _)) => false,
            Some(("http", host)) if is_loopback(host) => true,
            _ => return Err("the backend address must start with https://".into()),
        };
        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .unversioned_rustls_crypto_provider(tls::provider())
            .root_certs(RootCerts::WebPki)
            .build();
        let http = Agent::config_builder()
            .tls_config(tls)
            .https_only(!loopback)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false)
            .timeout_global(Some(LIMIT))
            .user_agent(machine::user_agent())
            .build()
            .into();
        Ok(Self {
            http,
            base,
            loopback,
        })
    }

    pub fn redeem(&self, code: &Secret, addresses: &[String]) -> Result<Redeemed, Problem> {
        let body = Redeem {
            code,
            platform: PLATFORM,
            mac_addresses: addresses,
        };
        let answer = self.send(Method::POST, "/v1/setup/redeem", None, &body)?;
        match answer.status {
            200 => answer
                .read::<Redeemed>()?
                .check()
                .map_err(|error| Problem::Later(error.to_string())),
            400 | 404 | 410 => Err(Problem::Code),
            _ => Err(answer.problem()),
        }
    }

    pub fn register(
        &self,
        token: &Secret,
        addresses: &[String],
        password: bool,
    ) -> Result<Registered, Problem> {
        let body = Register {
            registration_token: token,
            agent: machine::agent(),
            capabilities: Capabilities {
                desktop: true,
                input: true,
                clipboard: true,
                privileged_control: true,
            },
            mac_addresses: addresses,
            access_key_required: password,
        };
        let mut wait = Duration::from_secs(1);
        for left in (0..TRIES).rev() {
            let result = self
                .send(Method::POST, "/v1/agent/register", None, &body)
                .and_then(|answer| match answer.status {
                    201 => answer
                        .read::<Registered>()?
                        .check(self.loopback)
                        .map_err(|error| Problem::Later(error.to_string())),
                    _ => Err(answer.problem()),
                });
            match result {
                Err(Problem::Later(why)) if left > 0 => log::info!("registering again: {why}"),
                result => return result,
            }
            thread::sleep(wait);
            wait *= 2;
        }
        Err(Problem::Later("no answer".into()))
    }

    /// Reports whether a connection password is set, and gives what the backend recorded.
    pub fn report_password(&self, token: &Secret, set: bool) -> Result<bool, Problem> {
        let body = AccessKeyRequired {
            access_key_required: set,
        };
        let answer = self.send(Method::PUT, "/v1/agent/access-key", Some(token), &body)?;
        match answer.status {
            200 => Ok(answer.read::<AccessKeyRequired>()?.access_key_required),
            _ => Err(answer.problem()),
        }
    }

    fn send(
        &self,
        method: Method,
        path: &str,
        token: Option<&Secret>,
        body: &impl Serialize,
    ) -> Result<Answer, Problem> {
        let later = |error: &dyn fmt::Display| Problem::Later(error.to_string());
        let body = serde_json::to_string(body).map_err(|error| later(&error))?;
        let mut request = Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.base))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .header("Cache-Control", "no-store, no-cache");
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {}", token.0));
        }
        let request = request.body(body).map_err(|error| later(&error))?;
        let mut answer = self.http.run(request).map_err(|error| later(&error))?;
        Ok(Answer {
            status: answer.status().as_u16(),
            headers: answer.headers().clone(),
            body: answer
                .body_mut()
                .with_config()
                .limit(strict::MAX_MESSAGE as u64)
                .read_to_string()
                .map_err(|error| later(&error))?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(status: u16, body: &str) -> Problem {
        Answer {
            status,
            headers: HeaderMap::from_iter([(RETRY_AFTER, "7".parse().unwrap())]),
            body: body.into(),
        }
        .problem()
    }

    #[test]
    fn refusals_have_their_meaning() {
        assert_eq!(
            answer(409, r#"{"error":"wrongDevice"}"#),
            Problem::WrongDevice
        );
        assert_eq!(answer(429, ""), Problem::TooMany { seconds: Some(7) });
        assert_eq!(
            answer(400, r#"{"error":"tokenNotRedeemable"}"#),
            Problem::Code
        );
        assert_eq!(
            answer(403, r#"{"error":"deviceRevoked"}"#),
            Problem::Revoked
        );
        assert_eq!(answer(422, "{}"), Problem::Refused("422".into()));
        for status in [302, 408, 425, 500, 503] {
            assert!(matches!(answer(status, ""), Problem::Later(_)), "{status}");
        }
    }

    #[test]
    fn plain_http_is_for_this_machine_only() {
        assert!(Backend::new("http://127.0.0.1:8080").unwrap().loopback);
        assert!(!Backend::new(PRODUCTION).unwrap().loopback);
        for bad in ["http://example.com", "ftp://127.0.0.1", "127.0.0.1"] {
            assert!(Backend::new(bad).is_err(), "{bad}");
        }
    }
}
