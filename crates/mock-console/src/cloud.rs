//! The cloud's token routes, from "Calls to a console through the cloud" and "Signaling" in
//! the specification: a token for one console, then keys for the message broker.

use crate::{
    names,
    routes::{Reply, Request},
    seal,
    world::{CONSOLE, ORGANIZATION, World, encode, hex},
};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Keys that were handed out.
#[derive(Clone, Debug)]
pub struct Keys {
    secret: String,
    session: String,
    /// Milliseconds since 1970.
    pub expires_at: i64,
    pub guest: bool,
}

#[derive(Clone, Debug)]
pub struct Cloud {
    /// How the broker calls the person and the device.
    pub identity: String,
    pub device: String,
    /// How long keys last.
    pub lasts_ms: i64,
    pub remote_access: bool,
    /// Whether the broker lets only topics with the vendor's names through.
    pub only_vendor_topics: bool,
    /// What the settings file calls the broker.
    pub broker: String,
    /// Tokens that were not used yet, and whether each is for a guest.
    tokens: BTreeMap<String, bool>,
    pub keys: BTreeMap<String, Keys>,
}

impl Default for Cloud {
    fn default() -> Self {
        Self {
            identity: "eu-west-1:11111111-2222".into(),
            device: "clouddev-77".into(),
            lasts_ms: 60 * 60 * 1000,
            remote_access: true,
            only_vendor_topics: false,
            broker: names::BROKER.into(),
            tokens: BTreeMap::new(),
            keys: BTreeMap::new(),
        }
    }
}

impl Cloud {
    pub(crate) fn secrets(&self) -> impl Iterator<Item = String> {
        let of = |keys: &Keys| [keys.secret.clone(), keys.session.clone()];
        self.tokens
            .keys()
            .cloned()
            .chain(self.keys.values().flat_map(of))
    }
}

pub(crate) fn answer(world: &mut World, request: &Request) -> Reply {
    let method = request.method.as_str();
    let path: Vec<_> = request.path.trim_start_matches('/').split('/').collect();
    match (request.host.as_str(), method, path.as_slice()) {
        (names::SETTINGS, "GET", ["cloudAccessConfig.json"]) => Reply::json(
            200,
            json!({"unifiCloudAccess": {"iot": {
                "host": "old.iot.eu-west-1.amazonaws.com", "mqttHost": world.cloud.broker}}}),
        ),
        (
            names::LOOKUP,
            "POST",
            [
                "api",
                "v1",
                "organizations",
                organization,
                "user-token",
                "hosts",
                console,
            ],
        ) => {
            let known =
                *organization == world.organization.id && known(world, ORGANIZATION, console);
            let person = is_person(world, ORGANIZATION, request);
            match token(world, known, person) {
                Ok(id) => Reply::json(
                    200,
                    json!({"httpStatusCode": "200", "traceId": "t", "data":
                        {"userTokenId": id, "expireAtSec": world.clock.wall_ms() / 1000 + 300}}),
                ),
                Err(reply) => reply,
            }
        }
        (names::ACCESS, "POST", ["user-token", console]) => {
            let mut kinds = [ORGANIZATION, CONSOLE].into_iter();
            let kind = kinds.find(|kind| known(world, kind, console));
            let person = kind.is_some_and(|kind| {
                request.query("withSessionToken") == "true"
                    && request.header("x-user-id") == world.user[kind]["user_id"]
                    && is_person(world, kind, request)
            });
            match token(world, kind.is_some(), person) {
                Ok(id) => Reply::json(
                    200,
                    json!({"userTokenId": id, "expireAt": world.clock.wall_ms() / 1000 + 300,
                        "errors": []}),
                ),
                Err(reply) => reply,
            }
        }
        (names::ACCESS, "POST", ["ids", "remote-credentials"]) => keys(world, request, false),
        (names::ACCESS, "POST", ["sharelink", "guest-credentials"]) => keys(world, request, true),
        _ => Reply::json(404, json!({"message": "Not Found"})),
    }
}

fn known(world: &World, kind: &str, console: &str) -> bool {
    let global = &world.global[kind];
    global["console_id"] == console || global["console"]["id"] == console
}

fn is_person(world: &World, kind: &str, request: &Request) -> bool {
    let key = world.user[kind]["user_token_exchange_key"].as_str();
    key.is_some_and(|key| request.header("authorization") == format!("Bearer {key}"))
        && request.body.is_empty()
}

fn token(world: &mut World, known: bool, person: bool) -> Result<String, Reply> {
    if !person {
        return Err(Reply::json(401, json!({"message": "Unauthorized"})));
    }
    if !known {
        return Err(Reply::json(200, json!({"errors": ["NOT_FOUND"]})));
    }
    if !world.cloud.remote_access {
        return Err(Reply::json(403, json!({"message": "Forbidden"})));
    }
    let id = format!("usertoken-{}", hex(&seal::random::<16>()));
    world.cloud.tokens.insert(id.clone(), false);
    Ok(id)
}

fn keys(world: &mut World, request: &Request, guest: bool) -> Reply {
    let token = request.header("authorization").strip_prefix("TEMP ");
    let token = token.unwrap_or_default();
    let good = if guest {
        world.invites.iter().any(|invite| invite.token == token)
    } else {
        world.cloud.tokens.remove(token).is_some()
    };
    if !good || request.json() != json!({"withTurn": true}) {
        return Reply::json(401, json!({"message": "Unauthorized"}));
    }
    let new = Keys {
        secret: format!("awssecret-{}", hex(&seal::random::<16>())),
        session: format!("session/+={}", hex(&seal::random::<40>())),
        expires_at: world.clock.wall_ms() + world.cloud.lasts_ms,
        guest,
    };
    let id = format!("ASIA{}", hex(&seal::random::<8>()).to_uppercase());
    let answer = json!({
        "identityId": world.cloud.identity,
        "deviceId": world.cloud.device,
        "accessKeyId": id,
        "secretKey": new.secret,
        "sessionToken": new.session,
        "expiration": new.expires_at,
        "region": "eu-west-1",
        "turnCredentials": {"username": "turn-user", "password": "turn-password-5512", "ttl": 3600,
            "uris": ["turn:turn.example:3478?transport=udp", "turns:turn.example:443?transport=tcp"]},
        "userToken": format!("cloudsession-{id}"),
    });
    world.cloud.keys.insert(id, new);
    Reply::json(200, answer)
}

/// Checks the address a broker connection was opened with, and gives the id of its keys.
pub(crate) fn signed_by(world: &World, request: &Request) -> Option<String> {
    let query = |name: &str| decode(request.query(name));
    let credential = query("X-Amz-Credential");
    let (id, scope) = credential.split_once('/')?;
    let keys = world.cloud.keys.get(id)?;
    let time = query("X-Amz-Date");
    let good = keys.expires_at > world.clock.wall_ms()
        && query("X-Amz-Security-Token") == keys.session
        && query("X-Amz-Algorithm") == "AWS4-HMAC-SHA256"
        && scope == format!("{}/eu-west-1/iotdevicegateway/aws4_request", &time[..8]);
    if !good || request.path != "/mqtt" {
        return None;
    }
    // The first four, in the order of the alphabet, are what is signed.
    let query_text = ["Algorithm", "Credential", "Date", "SignedHeaders"].map(|name| {
        let name = format!("X-Amz-{name}");
        format!("{name}={}", encode(&query(&name)))
    });
    let body = hex(&Sha256::digest(b""));
    let canonical = format!(
        "GET\n/mqtt\n{}\nhost:{}\n\nhost\n{body}",
        query_text.join("&"),
        request.host
    );
    let text = format!(
        "AWS4-HMAC-SHA256\n{time}\n{scope}\n{}",
        hex(&Sha256::digest(canonical))
    );
    let mut key = format!("AWS4{}", keys.secret).into_bytes();
    for part in scope.split('/').chain([text.as_str()]) {
        let mut mac = Hmac::<Sha256>::new_from_slice(&key).expect("any length");
        mac.update(part.as_bytes());
        key = mac.finalize().into_bytes().to_vec();
    }
    (hex(&key) == query("X-Amz-Signature")).then(|| id.to_owned())
}

fn decode(text: &str) -> String {
    let mut out = Vec::new();
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let pair = [bytes.next().unwrap_or(0), bytes.next().unwrap_or(0)];
            let pair = std::str::from_utf8(&pair).unwrap_or_default();
            out.push(u8::from_str_radix(pair, 16).unwrap_or(b'?'));
        } else {
            out.push(byte);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// What an organization's credential says about its console, for the parts that need the cloud.
pub fn with_console(world: &mut World) {
    world.change(|world| {
        let global = world.global.get_mut(ORGANIZATION).expect("a credential");
        global["console"] = json!({"id": "console-9001", "name": "Acme Console"}) as Value;
    });
}
