//! The VPN part of the specification: sessions with MFA, and changing what a VPN's entry
//! in the credential says.

use crate::{
    codes,
    routes::{Reply, Request, signed_for, text},
    seal,
    world::{Kind, World, hex},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub struct Session {
    pub id: String,
    /// The credential it was opened with.
    pub credential: String,
    pub created_at: i64,
    pub ends_at: i64,
    pub preshared: String,
}

#[derive(Clone, Debug)]
pub struct Sessions {
    /// The person has one at a time.
    pub active: Option<Session>,
    /// What browsers came back with: ids and their codes, each good for one session.
    pub codes: BTreeMap<String, String>,
    /// How long the next session lasts.
    pub seconds: i64,
    /// The key of the next session; random when there is none.
    pub preshared: Option<String>,
    /// Refuse to renew.
    pub no_renewal: bool,
}

impl Default for Sessions {
    fn default() -> Self {
        Self {
            active: None,
            codes: BTreeMap::new(),
            seconds: 8 * 60 * 60,
            preshared: None,
            no_renewal: false,
        }
    }
}

impl World {
    /// What a browser comes back with after a sign-in for a VPN session.
    pub fn vpn_link(&mut self) -> String {
        let id = format!("vlink-{}", hex(&seal::random::<8>()));
        let code = format!("vcode-{}", hex(&seal::random::<8>()));
        let hub = &self.organization.hub;
        let link = format!(
            "identity-standard://identity-standard/vpn-session?a={hub}&id={id}&code={code}"
        );
        self.vpn.codes.insert(id, code);
        link
    }

    /// A session of another device of the same person.
    pub fn other_vpn_session(&mut self) {
        let session = self.new_session("cred-other".into());
        self.vpn.active = Some(session);
    }

    fn new_session(&mut self, credential: String) -> Session {
        let now = self.clock.wall_ms() / 1000;
        let random = || seal::base64(&seal::random::<32>());
        Session {
            id: format!("vsession-{}", hex(&seal::random::<8>())),
            credential,
            created_at: now,
            ends_at: now + self.vpn.seconds,
            preshared: self.vpn.preshared.clone().unwrap_or_else(random),
        }
    }

    /// Changes the first VPN: `server` goes into the global entry, `client` into the person's own,
    /// and `mfa` says whether sessions are needed. New downloads have it.
    pub fn change_vpn(&mut self, kind: Kind, change: &Value) {
        let name = Self::kind_name(kind);
        let (server, client) = match kind {
            Kind::Organization => ("/services/vpn/list/0", "/services/desktop_vpn/list/0"),
            Kind::Console => ("/vpn", "/vpn_desktop"),
        };
        self.change(|world| {
            let global = world.global.get_mut(name).expect("a global credential");
            if let (Some(mfa), Kind::Organization) = (change.get("mfa"), kind) {
                global["services"]["vpn"]["mfa_enforced"] = mfa.clone();
            }
            merge(global.pointer_mut(server), change.get("server"));
            let user = world.user.get_mut(name).expect("a user credential");
            merge(user.pointer_mut(client), change.get("client"));
        });
    }
}

fn merge(into: Option<&mut Value>, from: Option<&Value>) {
    let (Some(into), Some(Value::Object(from))) = (into, from) else {
        return;
    };
    for (name, value) in from {
        into[name] = value.clone();
    }
}

/// Requests below `/vpn/session`.
pub(crate) fn answer(world: &mut World, request: &Request, rest: &str) -> Reply {
    let credential = request.header("x-identity-credential-id").to_owned();
    if let Err(reply) = signed_for(world, request, &credential) {
        return reply;
    }
    let now = world.clock.wall_ms() / 1000;
    if world.vpn.active.as_ref().is_some_and(|s| s.ends_at <= now) {
        world.vpn.active = None;
    }
    let mut parts = rest.trim_start_matches('/').split('/');
    let (first, second) = (parts.next().unwrap_or_default(), parts.next());
    let ours = world.vpn.active.as_ref().is_some_and(|s| s.id == first);
    match (request.method.as_str(), first, second) {
        ("GET", "status", None) => Reply::ok(shown(world.vpn.active.as_ref())),
        ("POST", "", None) => {
            if let Err(reply) = proven(world, request) {
                return reply;
            }
            if world.vpn.active.is_some() {
                return Reply::refuse(409, codes::VPN_CONFLICT);
            }
            world
                .vpn
                .codes
                .remove(text(&request.json(), "credential_id"));
            let session = world.new_session(credential);
            world.vpn.active = Some(session);
            Reply::ok(shown(world.vpn.active.as_ref()))
        }
        ("POST", _, Some("renew")) if ours => {
            if let Err(reply) = proven(world, request) {
                return reply;
            }
            if world.vpn.no_renewal {
                return Reply::refuse(400, codes::VPN_NOT_FOUND);
            }
            world
                .vpn
                .codes
                .remove(text(&request.json(), "credential_id"));
            let new = world.new_session(credential);
            if let Some(session) = &mut world.vpn.active {
                session.ends_at = new.ends_at;
                session.preshared = new.preshared;
            }
            Reply::ok(shown(world.vpn.active.as_ref()))
        }
        ("DELETE", _, None) if ours => {
            world.vpn.active = None;
            Reply {
                status: 204,
                body: String::new(),
            }
        }
        _ => Reply::refuse(404, codes::VPN_NOT_FOUND),
    }
}

fn proven(world: &World, request: &Request) -> Result<(), Reply> {
    let body = request.json();
    let code = world.vpn.codes.get(text(&body, "credential_id"));
    if code.is_some_and(|code| code == text(&body, "code")) {
        Ok(())
    } else {
        Err(Reply::refuse(400, "CODE_CREDENTIAL_CODE_INVALID"))
    }
}

fn shown(session: Option<&Session>) -> Value {
    session.map_or(Value::Null, |session| {
        json!({
            "session_id": session.id,
            "created_at": session.created_at,
            "expires_at": session.ends_at,
            "active": true,
            "preshared_key": session.preshared,
        })
    })
}
