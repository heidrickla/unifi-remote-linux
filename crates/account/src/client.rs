//! The requests of the specification, one function each, and how their answers are judged.

use crate::{
    credential::Kind,
    crypto::DeviceKey,
    error::{Error, Result, SESSION_TIMEOUT, ServerCode},
    fields::{Field, record},
    host::CloudHost,
    http::{Cancel, Http, Method, Peer, Request},
    link::{ConsoleLink, encode},
    platform::Platform,
    secret::Secret,
    tls::Pin,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{net::Ipv4Addr, sync::Arc, time::Duration};
use zeroize::Zeroizing;

const LOOKUP_HOST: &str = "enterprise.svc.ui.com";
const LOOKUP: Duration = Duration::from_secs(8);
const PROBE: Duration = Duration::from_secs(3);
const IMPORT: Duration = Duration::from_secs(90);
const USUAL: Duration = Duration::from_secs(30);

pub(crate) const HUB_API: &str = "/proxy/ucs/public/user/api/v1";

pub(crate) const fn schema(kind: Kind) -> &'static str {
    match kind {
        Kind::Console => "2.2",
        Kind::Organization => "2.3",
    }
}

record! {
    Identity {
        standard_id: String,
        console_id: String,
        running: Option<bool>,
    }

    ImportedByHub {
        device_id: String,
        credential_id: String,
        user_creds: Secret,
        global_creds: Secret,
        schema_version: String,
        user_creds_version: Value,
        global_creds_version: Value,
        user_creds_expire_at: Option<i64>,
        device_capabilities: Vec<String>,
    }

    ImportedByConsole {
        device_id: String,
        id: String,
        is_enterprise: bool,
        encrypted_credential: Secret,
        encrypted_global: Secret,
        schema_version: String,
        version: Value,
        console_config_version: Value,
    }

    RefreshedByHub {
        user_creds: Secret,
        user_creds_version: Value,
        global_creds: Secret,
        global_creds_version: Value,
        schema_version: String,
        user_creds_expire_at: Option<i64>,
    }

    RefreshedByCloud {
        credential: Secret,
        version: Value,
        console_config: Secret,
        console_config_version: Value,
        console_version: String,
        schema_version: String,
    }
}

/// How an organization signs people in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    Browser,
    Directory,
    Invitation,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Found {
    pub protocol: Protocol,
    pub hub: CloudHost,
    pub name: String,
}

/// What the hub needs to know which device asks.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct HubPass {
    pub hub: CloudHost,
    pub device_id: String,
    pub credential_id: String,
    /// The text it covers never changes, so it is as good as a password.
    pub signature: Secret,
}

/// Which field of an answer names the error.
#[derive(Clone, Copy)]
enum CodeIn {
    Any,
    CodeStr,
}

#[derive(Serialize)]
struct Device<'a> {
    name: &'a str,
    manufacturer: &'a str,
    fingerprint: &'a str,
}

/// Who proves to be allowed to import from a hub.
#[derive(Clone, Copy)]
pub(crate) enum Proof<'a> {
    Code {
        id: &'a Secret,
        code: &'a Secret,
    },
    Password {
        username: &'a str,
        password: &'a Secret,
    },
}

#[derive(Serialize)]
struct HubImport<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    username: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    password: Option<&'a str>,
    public_key: &'a str,
    user_agent: &'a str,
    device_schema_version: &'a str,
    device: Device<'a>,
}

#[derive(Serialize)]
struct ConsoleImport<'a> {
    public_key: &'a str,
    cloud_public_key: &'a str,
    link_id: &'a str,
    code: &'a str,
    token: &'a str,
    user_agent: &'a str,
    device_schema_version: &'a str,
    device: Device<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exchange_key: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    console_device_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    nca_env: Option<&'a str>,
}

/// The two public keys and the names an import from a console sends.
pub(crate) struct ConsoleKeys<'a> {
    pub console: &'a DeviceKey,
    pub cloud: &'a DeviceKey,
    pub fingerprint: &'a str,
}

#[derive(Serialize)]
struct Confirm<'a> {
    id: &'a str,
    code: &'a str,
    ts: i64,
    sig: &'a str,
    device_id: &'a str,
    link_id: &'a str,
}

/// What a refresh from the cloud needs.
pub(crate) struct CloudPass<'a> {
    pub host: &'a CloudHost,
    pub key: &'a DeviceKey,
    pub credential_id: &'a str,
    pub code: &'a Secret,
    pub device_id: &'a str,
}

#[derive(Serialize)]
struct Download<'a> {
    id: &'a str,
    code: &'a str,
    version: &'a Value,
    console_config_version: &'a Value,
    ts: i64,
    sig: &'a str,
    device_id: &'a str,
    schema_version: &'a str,
    force: bool,
}

pub(crate) struct Client {
    pub http: Http,
    pub platform: Arc<dyn Platform>,
}

impl Client {
    pub fn new(platform: Arc<dyn Platform>) -> Result<Self> {
        let http = Http::new(platform.clone())?;
        Ok(Self { http, platform })
    }

    /// Sends a request and gives its `data`, or the error the answer names.
    pub fn call(&self, request: Request, cancel: &Cancel) -> Result<Value> {
        self.judged(request, CodeIn::Any, cancel)
            .map(|(data, _)| data)
    }

    fn judged(
        &self,
        request: Request,
        code_in: CodeIn,
        cancel: &Cancel,
    ) -> Result<(Value, Option<Pin>)> {
        let host = request.peer.to_string();
        let (response, pin) = self.http.send(request, cancel)?;
        let data = judge(&host, response.status, &response.body, code_in)?;
        Ok((data, pin))
    }

    fn get(&self, peer: &Peer, path: String, limit: Duration, cancel: &Cancel) -> Result<Value> {
        self.call(
            Request {
                method: Method::Get,
                peer,
                path: Secret::new(path),
                headers: Vec::new(),
                body: None,
                limit,
            },
            cancel,
        )
    }

    /// Asks a machine which console it is. Gives the pin to remember.
    pub fn identify(
        &self,
        address: Ipv4Addr,
        public_proxy: bool,
        pin: Option<Pin>,
        cancel: &Cancel,
    ) -> Result<(Identity, Pin)> {
        let peer = console(address, public_proxy, pin);
        let request = Request {
            method: Method::Get,
            peer: &peer,
            path: Secret::new(console_path(public_proxy, "/api/v2/identity/info")),
            headers: Vec::new(),
            body: None,
            limit: PROBE,
        };
        let (data, pin) = self.judged(request, CodeIn::Any, cancel)?;
        let pin = pin.ok_or(Error::Internal("no certificate from a console"))?;
        Ok((read(&address.to_string(), &data)?, pin))
    }

    /// Finds the identity hub of an organization by its name.
    pub fn find_organization(
        &self,
        host: Option<&CloudHost>,
        name: &str,
        cancel: &Cancel,
    ) -> Result<Found> {
        let host = match host {
            Some(host) => host.clone(),
            None => CloudHost::parse(LOOKUP_HOST)?,
        };
        let peer = Peer::Cloud(host.clone());
        let path = format!("/api/v2/organizations/domains/idps?domain={}", encode(name));
        let request = Request {
            method: Method::Get,
            peer: &peer,
            path: Secret::new(path),
            headers: Vec::new(),
            body: None,
            limit: LOOKUP,
        };
        let (response, _) = self.http.send(request, cancel)?;
        let data = judge_lookup(host.as_str(), response.status, &response.body)?;
        found(host.as_str(), &data)
    }

    /// The same from a hub that is already known.
    pub fn ask_hub(&self, hub: &CloudHost, cancel: &Cancel) -> Result<Found> {
        let peer = Peer::Cloud(hub.clone());
        let path = "/api/idp/sso/identity_providers".into();
        let data = self.get(&peer, path, LOOKUP, cancel)?;
        found(hub.as_str(), &data)
    }

    /// The address to open in a browser, to sign in or for a VPN session. Only https is taken.
    pub fn sign_in_address(&self, hub: &CloudHost, vpn: bool, cancel: &Cancel) -> Result<String> {
        let peer = Peer::Cloud(hub.clone());
        let purpose = if vpn { "?purpose=vpn_session" } else { "" };
        let path = format!("/api/idp/sso/identity_provider/url{purpose}");
        let data = self.get(&peer, path, LOOKUP, cancel)?;
        let url = data.get("url").and_then(Value::as_str).unwrap_or_default();
        let good = url.len() <= 16 * 1024
            && url.starts_with("https://")
            && url.bytes().all(|b| b.is_ascii_graphic());
        good.then(|| url.to_owned())
            .ok_or_else(|| Error::Answer(hub.to_string(), "the sign-in address is not https"))
    }

    pub fn import_from_hub(
        &self,
        hub: &CloudHost,
        proof: Proof,
        key: &DeviceKey,
        fingerprint: &str,
        cancel: &Cancel,
    ) -> Result<ImportedByHub> {
        let (id, code, username, password) = match proof {
            Proof::Code { id, code } => (Some(id.expose()), Some(code.expose()), None, None),
            Proof::Password { username, password } => {
                (None, None, Some(username), Some(password.expose()))
            }
        };
        let (name, manufacturer) = self.platform.device();
        let body = HubImport {
            id,
            code,
            username,
            password,
            public_key: &key.public()?,
            user_agent: &self.platform.user_agent(),
            device_schema_version: schema(Kind::Organization),
            device: Device {
                name: &name,
                manufacturer: &manufacturer,
                fingerprint,
            },
        };
        let peer = Peer::Cloud(hub.clone());
        let path = format!("{HUB_API}/auth/login");
        self.post(&peer, path, &body, IMPORT, CodeIn::Any, cancel)
    }

    fn post<T: Field>(
        &self,
        peer: &Peer,
        path: String,
        body: &impl Serialize,
        limit: Duration,
        code_in: CodeIn,
        cancel: &Cancel,
    ) -> Result<T> {
        let request = Request {
            method: Method::Post,
            peer,
            path: Secret::new(path),
            headers: Vec::new(),
            body: Some(json(body)?),
            limit,
        };
        let (data, _) = self.judged(request, code_in, cancel)?;
        read(&peer.to_string(), &data)
    }

    /// `at` is a console on the network, or `None` for the cloud's HTTP service.
    pub fn import_from_console(
        &self,
        link: &ConsoleLink,
        code: &Secret,
        keys: &ConsoleKeys,
        at: Option<(Ipv4Addr, Pin)>,
        cancel: &Cancel,
    ) -> Result<ImportedByConsole> {
        let (peer, path, cloud) = match at {
            Some((address, pin)) => {
                let path = console_path(link.public_proxy, "/api/v2/identity/public_key");
                (console(address, link.public_proxy, Some(pin)), path, None)
            }
            None => {
                let cloud = link.cloud_http.as_ref().ok_or(Error::JoinNetwork(None))?;
                let path = "/standard/api/v2/public/credential/import".into();
                (Peer::Cloud(link.cloud.clone()), path, Some(cloud))
            }
        };
        let (name, manufacturer) = self.platform.device();
        let body = ConsoleImport {
            public_key: &keys.console.public()?,
            cloud_public_key: &keys.cloud.public()?,
            link_id: link.id.expose(),
            code: code.expose(),
            token: link.token.expose(),
            user_agent: &self.platform.user_agent(),
            device_schema_version: schema(Kind::Console),
            device: Device {
                name: &name,
                manufacturer: &manufacturer,
                fingerprint: keys.fingerprint,
            },
            exchange_key: cloud.map(|cloud| cloud.exchange_key.expose()),
            console_device_id: cloud.map(|cloud| cloud.device_id.as_str()),
            nca_env: cloud.map(|_| "prd"),
        };
        self.post(&peer, path, &body, USUAL, CodeIn::Any, cancel)
    }

    pub fn confirm(&self, pass: &CloudPass, link_id: &Secret, cancel: &Cancel) -> Result<()> {
        let (ts, sig) = self.stamp(pass)?;
        let body = Confirm {
            id: pass.credential_id,
            code: pass.code.expose(),
            ts,
            sig: sig.expose(),
            device_id: pass.device_id,
            link_id: link_id.expose(),
        };
        let peer = Peer::Cloud(pass.host.clone());
        let path = "/api/v2/credential/confirm".into();
        self.post(&peer, path, &body, USUAL, CodeIn::Any, cancel)
            .map(|_: Value| ())
    }

    fn stamp(&self, pass: &CloudPass) -> Result<(i64, Secret)> {
        let ts = self.platform.wall_ms() / 1000;
        let text = Secret::new(format!(
            "{}/{}/{ts}",
            pass.credential_id,
            pass.code.expose()
        ));
        let sig = pass
            .key
            .sign(text.expose(), self.platform.pad_signatures())?;
        Ok((ts, sig))
    }

    pub fn refresh_from_cloud(
        &self,
        pass: &CloudPass,
        versions: [&Value; 2],
        schema_version: &str,
        cancel: &Cancel,
    ) -> Result<RefreshedByCloud> {
        let (ts, sig) = self.stamp(pass)?;
        let body = Download {
            id: pass.credential_id,
            code: pass.code.expose(),
            version: versions[0],
            console_config_version: versions[1],
            ts,
            sig: sig.expose(),
            device_id: pass.device_id,
            schema_version,
            force: false,
        };
        let peer = Peer::Cloud(pass.host.clone());
        let path = "/api/v2/credential/download".into();
        self.post(&peer, path, &body, USUAL, CodeIn::CodeStr, cancel)
    }

    pub fn refresh_from_hub(
        &self,
        pass: &HubPass,
        versions: [&Value; 2],
        schema_version: &str,
        cancel: &Cancel,
    ) -> Result<RefreshedByHub> {
        let [user, global] = versions.map(|version| encode(&scalar(version)));
        let id = encode(&pass.credential_id);
        let schema = encode(schema_version);
        let path = format!("{HUB_API}/credential/{id}?sv={schema}&v={user}&gv={global}");
        let data = self.signed(pass, Method::Get, path, None, false, cancel)?;
        read(pass.hub.as_str(), &data)
    }

    /// Ends the sign-in at the hub.
    pub fn delete(&self, pass: &HubPass, cancel: &Cancel) -> Result<()> {
        let path = format!("{HUB_API}/credential/{}", encode(&pass.credential_id));
        self.signed(pass, Method::Delete, path, None, false, cancel)
            .map(|_| ())
    }

    /// Tells the hub what this device can do and gives back what it stored.
    pub fn report_capabilities(
        &self,
        pass: &HubPass,
        capabilities: &[String],
        cancel: &Cancel,
    ) -> Result<Vec<String>> {
        let id = encode(&pass.credential_id);
        let path = format!("{HUB_API}/credential/{id}/device/capabilities");
        let body = serde_json::json!({ "capabilities": capabilities });
        let data = self.signed(pass, Method::Put, path, Some(&body), false, cancel)?;
        let stored = data.get("capabilities").unwrap_or(&data);
        Vec::parse(stored)
            .ok_or_else(|| Error::Answer(pass.hub.to_string(), "it lists no capabilities"))
    }

    /// Any request to the hub in the name of this device.
    pub fn signed_call(
        &self,
        pass: &HubPass,
        method: Method,
        path: String,
        body: Option<&Value>,
        cancel: &Cancel,
    ) -> Result<Value> {
        self.signed(pass, method, path, body, true, cancel)
    }

    fn signed(
        &self,
        pass: &HubPass,
        method: Method,
        path: String,
        body: Option<&Value>,
        with_credential: bool,
        cancel: &Cancel,
    ) -> Result<Value> {
        let code_in = match method {
            Method::Get => CodeIn::CodeStr,
            _ => CodeIn::Any,
        };
        let device = Secret::new(pass.device_id.as_str());
        let mut headers = vec![
            ("x-identity-device-id", device),
            ("x-identity-sig", pass.signature.clone()),
        ];
        if with_credential {
            let credential = Secret::new(pass.credential_id.as_str());
            headers.push(("x-identity-credential-id", credential));
        }
        let peer = Peer::Cloud(pass.hub.clone());
        let request = Request {
            method,
            peer: &peer,
            path: Secret::new(path),
            headers,
            body: body.map(json).transpose()?,
            limit: USUAL,
        };
        self.judged(request, code_in, cancel).map(|(data, _)| data)
    }
}

pub(crate) fn console(address: Ipv4Addr, public_proxy: bool, pin: Option<Pin>) -> Peer {
    let port = if public_proxy { 443 } else { 9443 };
    Peer::Console { address, port, pin }
}

fn console_path(public_proxy: bool, path: &str) -> String {
    let before = if public_proxy {
        "/proxy/users/public"
    } else {
        ""
    };
    format!("{before}{path}")
}

fn json(body: &(impl Serialize + ?Sized)) -> Result<Zeroizing<Vec<u8>>> {
    // Room enough that it does not grow, which would leave copies of a password in memory.
    let mut out = Zeroizing::new(Vec::with_capacity(16 * 1024));
    serde_json::to_writer(&mut *out, body).map_err(|_| Error::Internal("cannot write JSON"))?;
    Ok(out)
}

/// A version as it goes into an address: the server's own number or text.
fn scalar(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn read<T: Field>(host: &str, data: &Value) -> Result<T> {
    T::parse(data).ok_or_else(|| Error::Answer(host.into(), "its data is missing"))
}

fn object(host: &str, status: u16, body: &[u8]) -> Result<Map<String, Value>> {
    match serde_json::from_slice(body) {
        Ok(Value::Object(object)) => Ok(object),
        // An error page from something in between has no JSON, and its status is the message.
        _ if !(200..300).contains(&status) => Err(refusal(host, status, None)),
        _ => Err(Error::Answer(host.into(), "it is not a JSON object")),
    }
}

pub(crate) fn judge_any(host: &str, status: u16, body: &[u8]) -> Result<Value> {
    judge(host, status, body, CodeIn::Any)
}

/// The usual envelope.
fn judge(host: &str, status: u16, body: &[u8], code_in: CodeIn) -> Result<Value> {
    let good_status = (200..300).contains(&status);
    if good_status && body.is_empty() {
        return Ok(Value::Null);
    }
    let mut answer = object(host, status, body)?;
    let text = |name: &str| answer.get(name).and_then(Value::as_str);
    if text("codeStr") == Some(SESSION_TIMEOUT) {
        return Err(refusal(host, status, ServerCode::new(SESSION_TIMEOUT)));
    }
    let own_code = text("code");
    let success = match answer.get("code") {
        Some(Value::Number(number)) => number.as_i64() == Some(1),
        Some(Value::String(code)) => ["success", "code_success"]
            .iter()
            .any(|word| code.eq_ignore_ascii_case(word)),
        _ => false,
    };
    if success && good_status {
        return Ok(answer.remove("data").unwrap_or_default());
    }
    let named = match code_in {
        CodeIn::Any => ["cause_code", "codeS", "codeStr"].as_slice(),
        CodeIn::CodeStr => &["codeStr"],
    };
    let code = named
        .iter()
        .filter_map(|name| text(name))
        .chain(own_code.filter(|_| !success))
        .find_map(ServerCode::new);
    Err(refusal(host, status, code))
}

/// The envelope of the organization lookup, which has its own form.
fn judge_lookup(host: &str, status: u16, body: &[u8]) -> Result<Value> {
    let mut answer = object(host, status, body)?;
    if answer.get("httpStatusCode").and_then(i64::parse) == Some(200) {
        return Ok(answer.remove("data").unwrap_or_default());
    }
    let code = ["cause_code", "codeS", "codeStr", "code", "error", "msg"]
        .iter()
        .filter_map(|name| answer.get(*name)?.as_str())
        .find_map(ServerCode::new);
    Err(refusal(host, status, code))
}

/// A refusal of the person, or of the app itself. The specification does not know how a server
/// would turn an unknown app away: a "forbidden" without a reason known to it, or a code that
/// names the client, is taken as that.
fn refusal(host: &str, status: u16, code: Option<ServerCode>) -> Error {
    let host = host.to_owned();
    let known = code.as_ref().is_some_and(|code| code.meaning().is_some());
    let about_the_app = code.as_ref().is_some_and(ServerCode::is_about_the_app);
    if about_the_app || (matches!(status, 403 | 406 | 426) && !known) {
        Error::AppRefused { host, status, code }
    } else {
        Error::Server { host, status, code }
    }
}

fn found(host: &str, data: &Value) -> Result<Found> {
    let wrong = |what| Error::Answer(host.into(), what);
    let text = |value: &Value, names: [&str; 2]| {
        let mut texts = names.iter().filter_map(|name| value.get(*name)?.as_str());
        texts.next().map(str::to_owned)
    };
    let providers = data
        .get("idps")
        .or_else(|| data.get("identity_providers"))
        .and_then(Value::as_array)
        .ok_or(wrong("it lists no way to sign in"))?;
    let read = |provider: &Value| {
        let protocol = match provider.get("protocol")?.as_str()? {
            "saml" => Protocol::Browser,
            "delegated" => Protocol::Directory,
            "none" => Protocol::Invitation,
            _ => return None,
        };
        Some((protocol, provider.get("domain")?.as_str()?.to_owned()))
    };
    let mut known: Vec<_> = providers.iter().filter_map(read).collect();
    known.sort_by_key(|(protocol, _)| *protocol == Protocol::Invitation);
    let (protocol, domain) = known
        .into_iter()
        .next()
        .ok_or(wrong("it lists no way to sign in"))?;
    Ok(Found {
        protocol,
        hub: CloudHost::parse_hub(&domain)?,
        name: text(data, ["name", "org_name"]).unwrap_or_default(),
    })
}

pub(crate) fn fuzz(body: &[u8]) {
    for status in [200, 403, 500] {
        for code_in in [CodeIn::Any, CodeIn::CodeStr] {
            let _ = judge("host.example", status, body, code_in);
        }
        let _ = judge_lookup("host.example", status, body);
    }
    if let Ok(data) = serde_json::from_slice(body) {
        let _ = found("host.example", &data);
        let _ = Identity::parse(&data);
        let _ = ImportedByHub::parse(&data);
        let _ = ImportedByConsole::parse(&data);
        let _ = RefreshedByHub::parse(&data);
        let _ = RefreshedByCloud::parse(&data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(status: u16, body: &str, code_in: CodeIn) -> String {
        match judge("host.example", status, body.as_bytes(), code_in) {
            Ok(data) => format!("ok {data}"),
            Err(Error::Server { code, .. }) => format!("server {code:?}"),
            Err(Error::AppRefused { code, .. }) => format!("app {code:?}"),
            Err(Error::Answer(..)) => "form".into(),
            Err(other) => format!("{other:?}"),
        }
    }

    #[test]
    fn envelopes_are_judged_as_specified() {
        for (status, body, expected) in [
            (200, r#"{"code":1,"data":{"a":2}}"#, r#"ok {"a":2}"#),
            (200, r#"{"code":"SUCCESS","data":7}"#, "ok 7"),
            (200, r#"{"code":"Code_Success"}"#, "ok null"),
            (200, "", "ok null"),
            (200, r#"{"code":"1"}"#, "server None"),
            (200, r#"{"code":true}"#, "server None"),
            (200, r#"{"data":{}}"#, "server None"),
            (200, r#"{"code":"CODE_X"}"#, "server Some(CODE_X)"),
            (
                400,
                r#"{"code":0,"codeStr":"C_C","codeS":"B_B","cause_code":"A_A"}"#,
                "server Some(A_A)",
            ),
            (
                400,
                r#"{"code":0,"codeStr":"C_C","codeS":"B_B"}"#,
                "server Some(B_B)",
            ),
            (500, r#"{"code":0,"codeStr":"C_C"}"#, "server Some(C_C)"),
            (500, r#"{"code":1,"data":{}}"#, "server None"),
            (502, "<html>bad gateway</html>", "server None"),
            (200, "<html>", "form"),
            (200, "[]", "form"),
            (403, "<html>", "app None"),
            (
                403,
                r#"{"code":"CODE_NEW_THING"}"#,
                "app Some(CODE_NEW_THING)",
            ),
            (
                403,
                r#"{"code":"CODE_UNAUTHORIZED"}"#,
                "server Some(CODE_UNAUTHORIZED)",
            ),
            (
                400,
                r#"{"codeS":"CODE_CLIENT_TYPE_UNSUPPORTED"}"#,
                "app Some(CODE_CLIENT_TYPE_UNSUPPORTED)",
            ),
            // Free text is not a code and is not passed on.
            (400, r#"{"code":"token abc is wrong"}"#, "server None"),
        ] {
            assert_eq!(outcome(status, body, CodeIn::Any), expected, "{body}");
        }
        let both = r#"{"code":"CODE_X","codeStr":"CODE_Y","cause_code":"CODE_Z"}"#;
        assert_eq!(outcome(400, both, CodeIn::CodeStr), "server Some(CODE_Y)");
        let ended = r#"{"code":1,"cause_code":"CODE_Z","codeStr":"CODE_APP_SESSION_TIMEOUT"}"#;
        for code_in in [CodeIn::Any, CodeIn::CodeStr] {
            assert_eq!(
                outcome(200, ended, code_in),
                "server Some(CODE_APP_SESSION_TIMEOUT)"
            );
        }
    }

    #[test]
    fn a_lookup_says_its_status_as_a_number_or_as_text() {
        for status in ["200", "\"200\""] {
            let body = format!(r#"{{"httpStatusCode":{status},"traceId":"t","data":{{"a":2}}}}"#);
            let data = judge_lookup("host.example", 200, body.as_bytes()).unwrap();
            assert_eq!(data, serde_json::json!({"a": 2}), "{body}");
        }
        for body in [
            r#"{"httpStatusCode":404,"code":"organization_not_found"}"#,
            r#"{"httpStatusCode":"404","code":"organization_not_found"}"#,
            r#"{"code":"organization_not_found"}"#,
        ] {
            let refused = judge_lookup("host.example", 200, body.as_bytes());
            assert!(matches!(refused, Err(Error::Server { .. })), "{body}");
        }
    }

    #[test]
    fn the_first_provider_that_is_not_none_decides() {
        let data = serde_json::json!({"org_name": "Acme", "identity_providers": [
            {"protocol": "none", "domain": "one.ui.direct"},
            {"protocol": "new", "domain": "evil.example"},
            {"protocol": "delegated", "domain": "Two.ui.direct"},
            {"protocol": "saml", "domain": "three.ui.direct"},
        ]});
        let found = found("host.example", &data).unwrap();
        assert_eq!(found.protocol, Protocol::Directory);
        assert_eq!(found.hub.as_str(), "two.ui.direct");
        assert_eq!(found.name, "Acme");
        let data = serde_json::json!({"idps": [{"protocol": "saml", "domain": "evil.example"}]});
        assert_eq!(
            super::found("host.example", &data),
            Err(Error::HostNotAllowed)
        );
        assert!(super::found("host.example", &serde_json::json!({"idps": []})).is_err());
    }
}
