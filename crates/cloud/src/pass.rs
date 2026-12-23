//! The way from a sign-in to credentials the broker takes: a token for one console, then keys that
//! last about an hour.

use crate::{
    error::{Error, Result},
    sign::{self, Keys},
};
use account::{CloudHost, Credential, Kind, Line, Secret};
use serde::Serialize;
use serde_json::{Value, json};

const ACCESS: &str = "cloudaccess.svc.ui.com";
const ORGANIZATIONS: &str = "enterprise.svc.ui.com";
const SETTINGS: &str = "/cloudAccessConfig.json";

/// A server that helps two ends find each other or passes their traffic on.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct IceServer {
    pub urls: Vec<String>,
    pub username: String,
    #[serde(serialize_with = "exposed")]
    pub credential: Secret,
}

fn exposed<S: serde::Serializer>(secret: &Secret, to: S) -> std::result::Result<S::Ok, S::Error> {
    to.serialize_str(secret.expose())
}

/// A token for one console, good for minutes.
pub(crate) enum Token {
    /// From an invitation: before there is a sign-in.
    Guest(Secret),
    Person(Secret),
}

pub(crate) struct Pass {
    /// How the broker calls this person and this device.
    pub identity: String,
    pub device: String,
    pub broker: CloudHost,
    region: String,
    keys: Keys,
    /// Milliseconds since 1970.
    pub expires_at: i64,
    pub ice: Vec<IceServer>,
    pub user_token: Secret,
}

impl Pass {
    /// Asks for new keys.
    pub fn new(line: &Line, token: &Token) -> Result<Self> {
        let settings = line.settings(SETTINGS)?;
        let broker = broker_of(&settings)?;
        let (path, token) = match token {
            Token::Guest(token) => ("/sharelink/guest-credentials", token),
            Token::Person(token) => ("/ids/remote-credentials", token),
        };
        let header = Secret::new(format!("TEMP {}", token.expose()));
        let (status, answer) = line.post(
            &CloudHost::parse(ACCESS)?,
            path.into(),
            vec![("authorization", header)],
            Some(&json!({"withTurn": true})),
        )?;
        match status {
            200 => Self::read(&answer, broker),
            401 if path.starts_with("/sharelink") => Err(Error::InvitationExpired),
            _ => Err(refused(ACCESS, status)),
        }
    }

    fn read(answer: &Value, broker: CloudHost) -> Result<Self> {
        let answer = data(answer);
        let text = |name: &'static str| {
            let text = answer.get(name).and_then(Value::as_str).unwrap_or_default();
            // It becomes part of a topic or an address.
            let good = !text.is_empty()
                && text.len() <= 256
                && text
                    .bytes()
                    .all(|b| b.is_ascii_graphic() && !b"/+#?&".contains(&b));
            good.then(|| text.to_owned()).ok_or(Error::Answer(name))
        };
        let secret = |name: &'static str| {
            let text = answer.get(name).and_then(Value::as_str);
            let text = text.filter(|text| !text.is_empty());
            text.map(Secret::new).ok_or(Error::Answer(name))
        };
        Ok(Self {
            identity: text("identityId")?,
            device: text("deviceId")?,
            broker,
            region: text("region")?,
            keys: Keys {
                access: text("accessKeyId")?,
                secret: secret("secretKey")?,
                session: secret("sessionToken")?,
            },
            expires_at: answer
                .get("expiration")
                .and_then(Value::as_i64)
                .ok_or(Error::Answer("expiration"))?,
            ice: answer
                .get("turnCredentials")
                .and_then(ice_server)
                .into_iter()
                .collect(),
            user_token: secret("userToken").unwrap_or_default(),
        })
    }

    pub fn path(&self, wall_ms: i64) -> Secret {
        sign::broker_path(&self.keys, self.broker.as_str(), &self.region, wall_ms)
    }
}

fn ice_server(turn: &Value) -> Option<IceServer> {
    let text = |name| turn.get(name).and_then(Value::as_str);
    let uris = turn.get("uris")?.as_array()?;
    let urls: Vec<_> = uris.iter().filter_map(Value::as_str).collect();
    let urls: Vec<_> = urls.into_iter().map(str::to_owned).collect();
    (!urls.is_empty()).then(|| IceServer {
        urls,
        username: text("username").unwrap_or_default().into(),
        credential: Secret::new(text("password").unwrap_or_default()),
    })
}

fn broker_of(settings: &Value) -> Result<CloudHost> {
    let iot = settings.pointer("/unifiCloudAccess/iot");
    let host = iot.and_then(|iot| iot.get("mqttHost").or_else(|| iot.get("host")));
    let host = host.and_then(Value::as_str);
    Ok(CloudHost::parse_broker(
        host.ok_or(Error::Answer("the broker's name"))?,
    )?)
}

/// These services put what they say either under `data` or at the top.
fn data(answer: &Value) -> &Value {
    match answer.get("data") {
        Some(data) if data.is_object() => data,
        _ => answer,
    }
}

fn refused(host: &str, status: u16) -> Error {
    let (host, code) = (host.to_owned(), None);
    Error::Account(account::Error::Server { host, status, code })
}

fn part(id: &str) -> Result<&str> {
    let good = !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b));
    good.then_some(id)
        .ok_or(Error::Account(account::Error::NotOffered(
            "a way to its console through the cloud",
        )))
}

fn bearer(credential: &Credential) -> Result<(&'static str, Secret)> {
    let key = credential.user.user_token_exchange_key.expose();
    if key.is_empty() {
        let what = "a way to its console through the cloud";
        return Err(account::Error::NotOffered(what).into());
    }
    Ok(("authorization", Secret::new(format!("Bearer {key}"))))
}

fn console_of(credential: &Credential) -> Result<&str> {
    let global = &credential.global;
    let named = global.console.as_ref().map(|console| console.id.as_str());
    let first = global.consoles.first().map(|console| console.id.as_str());
    let own = Some(global.console_id.as_str()).filter(|id| !id.is_empty());
    let found = own.or(named.filter(|id| !id.is_empty())).or(first);
    part(found.unwrap_or_default())
}

/// The token that opens screen sharing's messages. Only organizations have them. What the
/// credential says about remote access is about the console's own address, so the cloud decides here.
pub(crate) fn organization_token(line: &Line, credential: &Credential) -> Result<Token> {
    let organization = credential.global.org.as_ref();
    let organization = organization
        .filter(|_| credential.kind == Kind::Organization)
        .ok_or(account::Error::NotOffered("screen sharing"))?;
    let path = format!(
        "/api/v1/organizations/{}/user-token/hosts/{}",
        part(&organization.id)?,
        console_of(credential)?
    );
    token(
        line,
        ORGANIZATIONS,
        path,
        vec![bearer(credential)?],
        Error::NotLetIn,
    )
}

/// The token for requests to a console.
pub(crate) fn console_token(line: &Line, credential: &Credential) -> Result<Token> {
    if credential.global.remote_access_enabled == Some(false) {
        return Err(Error::RemoteAccessOff);
    }
    let path = format!(
        "/user-token/{}?withSessionToken=true",
        console_of(credential)?
    );
    let user = Secret::new(credential.user.user_id.as_str());
    let headers = vec![bearer(credential)?, ("x-user-id", user)];
    token(line, ACCESS, path, headers, |_| Error::RemoteAccessOff)
}

fn token(
    line: &Line,
    host: &str,
    path: String,
    headers: Vec<(&'static str, Secret)>,
    denied: impl Fn(u16) -> Error,
) -> Result<Token> {
    let (status, answer) = line.post(&CloudHost::parse(host)?, path, headers, None)?;
    let not_found = answer.get("errors").is_some_and(|errors| {
        let one = |error: &Value| {
            error == "NOT_FOUND" || error.get("code").is_some_and(|code| code == "NOT_FOUND")
        };
        one(errors) || errors.as_array().is_some_and(|all| all.iter().any(one))
    });
    if matches!(status, 403 | 404) || not_found {
        return Err(denied(status));
    }
    if status != 200 {
        return Err(refused(host, status));
    }
    // Used once and at once, so when it expires does not matter.
    let id = data(&answer).get("userTokenId").and_then(Value::as_str);
    let id = id.filter(|id| !id.is_empty());
    Ok(Token::Person(Secret::new(
        id.ok_or(Error::Answer("userTokenId"))?,
    )))
}
