//! One handler for each request of the specification.

use crate::{
    cloud, codes, names, seal,
    server::Place,
    vpn,
    world::{Issued, Kind, World, hex},
};
use serde_json::{Map, Value, json};

#[derive(Clone, Debug)]
pub struct Request {
    pub place: Place,
    pub host: String,
    pub method: String,
    /// Without the query.
    pub path: String,
    pub query: Vec<(String, String)>,
    /// Names in lower case.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> &str {
        let mut found = self.headers.iter().filter(|(known, _)| known == name);
        found.next().map_or("", |(_, value)| value)
    }

    pub fn query(&self, name: &str) -> &str {
        let mut found = self.query.iter().filter(|(known, _)| known == name);
        found.next().map_or("", |(_, value)| value)
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_default()
    }
}

#[derive(Clone, Debug)]
pub struct Reply {
    pub status: u16,
    pub body: String,
}

impl Reply {
    pub fn ok(data: Value) -> Self {
        Self::json(200, json!({"code": 1, "msg": "success", "data": data}))
    }

    pub fn json(status: u16, body: Value) -> Self {
        Self {
            status,
            body: body.to_string(),
        }
    }

    /// The code goes in all the fields an error may be read from, with words that must not be
    /// repeated to anyone.
    pub fn refuse(status: u16, code: &str) -> Self {
        let msg = "server words with secret-in-message-1234";
        Self::json(
            status,
            json!({"code": 0, "codeS": code, "codeStr": code, "msg": msg, "error": msg}),
        )
    }

    fn not_found() -> Self {
        Self {
            status: 404,
            body: "not found".into(),
        }
    }
}

const HUB: &str = "/proxy/ucs/public/user/api/v1";
const VPN: &str = "/vpn/session";
const CONSOLE_NEW: &str = "/proxy/users/public";

pub(crate) fn answer(world: &mut World, request: &Request) -> Reply {
    // As the specification fears: an app that does not call itself the vendor's is turned away.
    if world.only_vendor_app && request.header("client-type") != "desktop-win" {
        return Reply::refuse(403, codes::CLIENT_REFUSED);
    }
    for needed in ["user-agent", "client-type"] {
        if request.header(needed).is_empty() {
            return Reply::refuse(400, "CODE_TEST_HEADER_MISSING");
        }
    }
    let path = request.path.as_str();
    match request.place {
        Place::Cloud => match (request.host.as_str(), request.method.as_str(), path) {
            (names::LOOKUP, "GET", "/api/v2/organizations/domains/idps") => lookup(world, request),
            (names::CLOUD, "POST", "/standard/api/v2/public/credential/import") => {
                import_by_cloud(world, request)
            }
            (names::CLOUD, "POST", "/api/v2/credential/confirm") => confirm(world, request),
            (names::CLOUD, "POST", "/api/v2/credential/download") => download(world, request),
            (names::LOOKUP | names::ACCESS | names::SETTINGS, ..) => cloud::answer(world, request),
            (host, method, _) if host == world.organization.hub => hub(world, request, method),
            _ => Reply::not_found(),
        },
        Place::Console9443 => console(world, request, path),
        Place::Console443 => match path.strip_prefix(CONSOLE_NEW) {
            Some(path) => console(world, request, path),
            None => console_session(world, request),
        },
    }
}

fn providers(world: &World, names: [&str; 2]) -> Value {
    let organization = &world.organization;
    let provider = |protocol: &&str| {
        let mut provider = Map::new();
        provider.insert("protocol".into(), (*protocol).into());
        provider.insert("domain".into(), organization.hub.clone().into());
        provider.insert(names[0].into(), "system-1".into());
        provider.insert(names[1].into(), "unique-1".into());
        Value::Object(provider)
    };
    organization.protocols.iter().map(provider).collect()
}

fn lookup(world: &World, request: &Request) -> Reply {
    if request.query("domain") != world.organization.name {
        let body = json!({"httpStatusCode": 404, "traceId": "t", "code": codes::LOOKUP[0]});
        return Reply::json(404, body);
    }
    let organization = &world.organization;
    let data = json!({
        "idps": providers(world, ["systemKey", "uniqueId"]),
        "subdomain": organization.name,
        "name": "Acme Test",
        "orgId": organization.id,
    });
    Reply::json(
        200,
        json!({"httpStatusCode": 200, "traceId": "t", "data": data}),
    )
}

fn hub(world: &mut World, request: &Request, method: &str) -> Reply {
    match (method, request.path.as_str()) {
        ("GET", "/api/idp/sso/identity_providers") => Reply::ok(json!({
            "identity_providers": providers(world, ["system_key", "unique_id"]),
            "org_domain": world.organization.name,
            "org_id": world.organization.id,
            "org_name": "Acme Test",
        })),
        ("GET", "/api/idp/sso/identity_provider/url") => {
            let address = &world.organization.sign_in_address;
            Reply::ok(match request.query("purpose") {
                "" => json!({"url": address}),
                purpose => json!({"url": format!("{address}&purpose={purpose}")}),
            })
        }
        (method, path) => match path.strip_prefix(HUB) {
            Some("/auth/login") if method == "POST" => login(world, request),
            Some(path) if path.starts_with(VPN) => vpn::answer(world, request, &path[VPN.len()..]),
            Some(path) => match path.strip_prefix("/credential/") {
                Some(rest) => {
                    let (id, rest) = rest.split_once('/').unwrap_or((rest, ""));
                    own_credential(world, request, method, id, rest)
                }
                None => signed_echo(world, request),
            },
            None => Reply::not_found(),
        },
    }
}

pub(crate) fn text<'a>(body: &'a Value, name: &str) -> &'a str {
    body.get(name).and_then(Value::as_str).unwrap_or_default()
}

fn login(world: &mut World, request: &Request) -> Reply {
    let body = request.json();
    if text(&body, "device_schema_version") != "2.3" {
        return Reply::refuse(400, "CODE_TEST_WRONG_SCHEMA");
    }
    let link_id = text(&body, "id").to_owned();
    if body.get("password").is_some() {
        match world.organization.passwords.get(text(&body, "username")) {
            None => return Reply::refuse(400, "CODE_USER_NOT_EXIST"),
            Some(known) if known != text(&body, "password") => {
                return Reply::refuse(400, "CODE_CREDENTIAL_INVALID");
            }
            Some(_) => {}
        }
    } else {
        match world.organization.codes.get(&link_id) {
            None => return Reply::refuse(400, "CODE_CREDENTIAL_LINK_LIMIT_DOWNLOAD"),
            Some(code) if code != text(&body, "code") => {
                return Reply::refuse(400, "CODE_CREDENTIAL_LINK_CODE_NOT_MATCH");
            }
            Some(_) => {}
        }
        // The vendor's fault makes a second import necessary, so the code stays good for it.
        if world.shared_for == 0 {
            world.organization.codes.remove(&link_id);
        }
    }
    let expires_at = world.clock.wall_ms() + world.lasts_ms;
    let issued = issue(world, Kind::Organization, &body, "public_key", expires_at);
    let Some((id, issued)) = issued else {
        return Reply::refuse(400, "CODE_TEST_BAD_KEY");
    };
    let Some(user) = world.sealed_user(&issued) else {
        return Reply::refuse(400, "CODE_TEST_BAD_KEY");
    };
    Reply::ok(json!({
        "device_id": issued.device_id,
        "credential_id": id,
        "user_creds": user,
        "global_creds": world.sealed_global(&issued),
        "schema_version": "2.3",
        "user_creds_version": issued.user_version,
        "global_creds_version": issued.global_version,
        "device_capabilities": [],
    }))
}

fn issue(
    world: &mut World,
    kind: Kind,
    body: &Value,
    key: &str,
    expires_at: i64,
) -> Option<(String, Issued)> {
    let device = body.get("device")?;
    let issued = Issued {
        kind,
        device_id: format!("dev-{}", hex(&seal::random::<6>())),
        public_key: text(body, key).into(),
        cloud_public_key: text(body, "cloud_public_key").into(),
        code: text(body, "code").into(),
        link_id: text(body, "link_id").into(),
        confirmed: false,
        aes_key: seal::random(),
        user_version: world.user_version,
        global_version: world.global_version,
        ended: None,
        expires_at,
        capabilities: Vec::new(),
        fingerprint: text(device, "fingerprint").into(),
        device_name: text(device, "name").into(),
    };
    let good = [&issued.public_key, &issued.fingerprint, &issued.device_name];
    if good.iter().any(|part| part.is_empty()) {
        return None;
    }
    let id = format!("cred-{}", hex(&seal::random::<12>()));
    world.issued.insert(id.clone(), issued.clone());
    Some((id, issued))
}

/// Finds the credential a hub request is signed for.
pub(crate) fn signed_for(world: &World, request: &Request, id: &str) -> Result<Issued, Reply> {
    let issued = world
        .issued
        .get(id)
        .ok_or_else(|| Reply::refuse(404, codes::NOT_EXISTS))?;
    let device = request.header("x-identity-device-id");
    let text = format!("{device}/{id}");
    let good = device == issued.device_id
        && seal::signed(&issued.public_key, &text, request.header("x-identity-sig"));
    if !good {
        return Err(Reply::refuse(401, "CODE_UNAUTHORIZED"));
    }
    if let Some(code) = &issued.ended {
        return Err(Reply::refuse(400, code));
    }
    if issued.expires_at > 0 && issued.expires_at <= world.clock.wall_ms() {
        return Err(Reply::refuse(401, codes::SESSION_TIMEOUT));
    }
    Ok(issued.clone())
}

fn own_credential(
    world: &mut World,
    request: &Request,
    method: &str,
    id: &str,
    rest: &str,
) -> Reply {
    let issued = match signed_for(world, request, id) {
        Ok(issued) => issued,
        Err(reply) => return reply,
    };
    match (method, rest) {
        ("GET", "") => {
            let user = if request.query("v") == world.user_version.to_string() {
                String::new()
            } else {
                world.sealed_user(&issued).unwrap_or_default()
            };
            let global = if request.query("gv") == world.global_version.to_string() {
                String::new()
            } else {
                world.sealed_global(&issued)
            };
            Reply::ok(json!({
                "user_creds": user,
                "user_creds_version": world.user_version,
                "global_creds": global,
                "global_creds_version": world.global_version,
                "schema_version": "2.3",
                "user_creds_expire_at": issued.expires_at,
            }))
        }
        ("DELETE", "") => {
            world.issued.remove(id);
            Reply::ok(Value::Null)
        }
        ("PUT", "device/capabilities") => {
            let body = request.json();
            let list = body.get("capabilities").and_then(Value::as_array);
            let list: Vec<String> = list
                .into_iter()
                .flatten()
                .filter_map(|entry| entry.as_str().map(str::to_owned))
                .collect();
            if let Some(issued) = world.issued.get_mut(id) {
                issued.capabilities = list.clone();
            }
            Reply::ok(json!({"capabilities": list}))
        }
        _ => Reply::not_found(),
    }
}

/// Stands for every later hub service: checks all three headers and gives back what came.
fn signed_echo(world: &World, request: &Request) -> Reply {
    let id = request.header("x-identity-credential-id").to_owned();
    match signed_for(world, request, &id) {
        Ok(_) => Reply::ok(json!({"path": request.path, "body": request.json()})),
        Err(reply) => reply,
    }
}

/// The console before sign-in, below its prefix.
fn console(world: &mut World, request: &Request, path: &str) -> Reply {
    match (request.method.as_str(), path) {
        ("GET", "/api/v2/identity/info") => Reply::ok(json!({
            "standard_id": world.public_id(&crate::nas::id_at(world, request)),
            "console_id": "console-0001",
            "running": true,
            "service_status": "running",
        })),
        ("POST", "/api/v2/identity/public_key") => {
            let body = request.json();
            if body.get("exchange_key").is_some() || body.get("nca_env").is_some() {
                return Reply::refuse(400, "CODE_TEST_CLOUD_FIELDS_ON_LAN");
            }
            import(world, &body)
        }
        _ => Reply::not_found(),
    }
}

fn import_by_cloud(world: &mut World, request: &Request) -> Reply {
    let body = request.json();
    let link_id = text(&body, "link_id");
    let invite = world.invites.iter().find(|invite| invite.id == link_id);
    let good = invite.is_some_and(|invite| {
        text(&body, "exchange_key") == invite.exchange_key
            && text(&body, "console_device_id") == invite.device_id
            && text(&body, "nca_env") == "prd"
    });
    if !good {
        return Reply::refuse(400, "CODE_TEST_CLOUD_FIELDS_WRONG");
    }
    import(world, &body)
}

fn import(world: &mut World, body: &Value) -> Reply {
    if text(body, "device_schema_version") != "2.2" {
        return Reply::refuse(400, "CODE_TEST_WRONG_SCHEMA");
    }
    let link_id = text(body, "link_id");
    let again = world.shared_for > 0;
    let invite = world.invites.iter_mut().find(|invite| invite.id == link_id);
    let Some(invite) = invite.filter(|invite| !invite.used) else {
        return Reply::refuse(400, "CODE_CREDENTIAL_LINK_LIMIT_DOWNLOAD");
    };
    if text(body, "token") != invite.token {
        return Reply::refuse(400, "CODE_CREDENTIAL_LINK_EXPIRED");
    }
    if text(body, "code") != invite.code {
        return Reply::refuse(400, "CODE_CREDENTIAL_LINK_CODE_NOT_MATCH");
    }
    invite.used = !again;
    let Some((id, issued)) = issue(world, Kind::Console, body, "public_key", 0) else {
        return Reply::refuse(400, "CODE_TEST_BAD_KEY");
    };
    let Some(user) = world.sealed_user(&issued) else {
        return Reply::refuse(400, "CODE_TEST_BAD_KEY");
    };
    Reply::ok(json!({
        "device_id": issued.device_id,
        "id": id,
        "is_enterprise": world.is_enterprise,
        "encrypted_credential": user,
        "encrypted_global": world.sealed_global(&issued),
        "schema_version": world.console_schema,
        "version": issued.user_version,
        "console_config_version": issued.global_version,
    }))
}

/// Checks the signature of a cloud request: `<id>/<code>/<ts>` with the cloud key, and recent.
fn stamped(world: &World, body: &Value) -> Result<(String, Issued), Reply> {
    let id = text(body, "id");
    let issued = world
        .issued
        .get(id)
        .ok_or_else(|| Reply::refuse(404, "E_U_STANDARD_CREDENTIAL_NOT_FOUND"))?;
    let ts = body.get("ts").and_then(Value::as_i64).unwrap_or_default();
    let signed = format!("{id}/{}/{ts}", issued.code);
    let good = text(body, "code") == issued.code
        && text(body, "device_id") == issued.device_id
        && (ts - world.clock.wall_ms() / 1000).abs() <= 300
        && seal::signed(&issued.cloud_public_key, &signed, text(body, "sig"));
    if !good {
        return Err(Reply::refuse(401, "CODE_UNAUTHORIZED"));
    }
    if let Some(code) = &issued.ended {
        return Err(Reply::refuse(400, code));
    }
    Ok((id.into(), issued.clone()))
}

fn confirm(world: &mut World, request: &Request) -> Reply {
    let body = request.json();
    match stamped(world, &body) {
        Ok((id, issued)) if issued.link_id == text(&body, "link_id") => {
            if let Some(issued) = world.issued.get_mut(&id) {
                issued.confirmed = true;
            }
            Reply::json(200, json!({"code": "SUCCESS", "data": null}))
        }
        Ok(_) => Reply::refuse(400, "CODE_CREDENTIAL_LINK_EXPIRED"),
        Err(reply) => reply,
    }
}

fn download(world: &mut World, request: &Request) -> Reply {
    let body = request.json();
    let issued = match stamped(world, &body) {
        Ok((_, issued)) if issued.confirmed => issued,
        Ok(_) => return Reply::refuse(400, "CODE_TEST_NOT_CONFIRMED"),
        Err(reply) => return reply,
    };
    let current =
        |name: &str, version: u64| body.get(name).and_then(Value::as_u64) == Some(version);
    let user = if current("version", world.user_version) {
        String::new()
    } else {
        world.sealed_user(&issued).unwrap_or_default()
    };
    let global = if current("console_config_version", world.global_version) {
        String::new()
    } else {
        world.sealed_global(&issued)
    };
    let console_version = if world.is_enterprise {
        "enterprise"
    } else {
        "standard"
    };
    Reply::ok(json!({
        "credential": user,
        "version": world.user_version,
        "console_config": global,
        "console_config_version": world.global_version,
        "console_version": console_version,
        "schema_version": "2.2",
        "identifier": "identifier-1",
    }))
}

/// The console for someone who is signed in there.
fn console_session(world: &World, request: &Request) -> Reply {
    if !request.path.starts_with("/proxy/users/") {
        return Reply::not_found();
    }
    if has_session(world, request) {
        Reply::ok(json!({"path": request.path, "body": request.json()}))
    } else {
        Reply::refuse(401, "CODE_TEST_NO_SESSION")
    }
}

pub(crate) fn has_session(world: &World, request: &Request) -> bool {
    world.user.values().any(|user| {
        let token = &user["user_token"];
        let cookie = format!(
            "{}={}",
            text(token, "cookie_name"),
            text(token, "cookie_value")
        );
        request.header("cookie") == cookie
            && request.header("x-csrf-token") == text(token, "csrf_token")
    })
}
