//! What a workspace gives a person, in one form for both kinds of workspace. Empty text means that
//! the server did not say.

use crate::{
    error::{Error, Result},
    fields::{Entries, Field, record},
    secret::Secret,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A single console, "V2".
    Console,
    /// An organization, "V3".
    Organization,
}

record! {
    /// The person's own part.
    User {
        user_id: String,
        name: String,
        first_name: String,
        last_name: String,
        username: String,
        user_email: String,
        user_status: String,
        user_avatar_url: String,
        groups: Vec<GroupRef>,
        /// The WiFi and wired password.
        token: Secret,
        aes_key: Secret,
        user_token_exchange_key: Secret,
        user_token: Option<UserToken>,
        radius_username: String,
        wifi: Entries<WifiUser>,
        vpn: Entries<VpnClient>,
        vpn_desktop: Entries<VpnClient>,
        drive: Option<DriveUser>,
        ssl_inspection: Option<InspectionUser>,
        services: UserServices,
    }

    /// The person's session on the console, as good as being signed in there.
    UserToken {
        cookie_name: Secret,
        cookie_value: Secret,
        csrf_token: Secret,
    }

    UserServices {
        wifi: Entries<WifiUser>,
        desktop_vpn: Entries<VpnClient>,
        mobile_vpn: Entries<VpnClient>,
        drive: Entries<DriveUser>,
        resources: Option<UserResources>,
        port_security: Entries<PortSecurity>,
        ssl_inspection: Option<InspectionSites>,
    }

    /// The part everyone in the workspace has.
    Global {
        standard_id: String,
        features: Vec<String>,
        support_services: Vec<String>,
        user_groups: Vec<Group>,
        console_lan_ip: String,
        lan_domain: String,
        remote_access_enabled: Option<bool>,
        radius_cert: Option<RadiusCertificate>,
        console: Option<Console>,
        console_id: String,
        console_type: String,
        console_version: String,
        workspace_name: String,
        workspace_icon: String,
        org: Option<Organization>,
        sites: Vec<SiteName>,
        consoles: Vec<Console>,
        wifi: Entries<WifiNetwork>,
        vpn: Entries<VpnServer>,
        drive: Option<Nas>,
        ssl_inspection: Option<InspectionConsole>,
        services: GlobalServices,
    }

    Group {
        id: String,
        up_id: String,
        up_ids: Vec<String>,
    }

    Organization {
        id: String,
        name: String,
        domain: String,
    }

    SiteName {
        id: String,
        name: String,
    }

    Console {
        id: String,
        mac: String,
        kind: String = "type",
        version: String,
        name: String,
        site_ids: Vec<String>,
        standard_id_hashed: String,
    }

    GlobalServices {
        wifi: GlobalWifi,
        vpn: GlobalVpn,
        drive: Entries<NasSite>,
        ssl_inspection: Option<InspectionList>,
    }

    GlobalWifi {
        list: Vec<WifiNetwork>,
        certificate: WifiCertificate,
    }

    GlobalVpn {
        list: Vec<VpnServer>,
        mfa_enforced: bool,
        splitting: Option<Splitting>,
        resources: Vec<Resource>,
    }

    Health {
        available: bool,
        running: bool,
        configured: bool,
        is_private: bool,
        no_ap: bool,
        ap_abnormal: bool,
    }

    WifiNetwork {
        id: String,
        site_id: String,
        ssid: String,
        domain: String,
        groups: Vec<GroupRef>,
        enable: bool,
        deleted: bool,
        hide_ssid: bool,
        wpa_type: String,
        health: Health,
        exceptions: Vec<String>,
        server_ca: String,
        server_cert: String,
        server_cert_fingerprint: String,
        server_cert_fingerprints: Vec<String>,
    }

    WifiCertificate {
        ca: String,
        cert: String,
        cert_fingerprint: String,
        server_cert_fingerprints: Vec<String>,
    }

    WifiUser {
        site_id: String,
        username: String,
        is_by_user: bool,
    }

    VpnServer {
        id: String,
        site_id: String,
        site_name: String,
        name: String,
        groups: Vec<GroupRef>,
        enable: bool,
        deleted: bool,
        server_endpoint: String,
        server_public_key: String,
        dns: Texts,
        domain_suffix: Texts,
        subnets: Texts,
        is_intranet_mode: bool,
        gateway_ip: String,
        do_not_http_ping: bool,
        mfa_enforced: bool,
        health: Health,
        location: Option<Value>,
        exceptions: Vec<String>,
    }

    VpnClient {
        id: String,
        site_id: String,
        private_key: Secret,
        address: Texts,
        allowed_ips: Texts,
        has_address: bool,
        is_by_user: bool,
    }

    Splitting {
        enabled: bool,
        kind: String = "type",
        tunnel: Vec<SplitRule>,
        bypass: Vec<SplitRule>,
        site_networks: Vec<SiteNetwork>,
        dns: Texts,
        test_url: String,
        revision: String,
    }

    SplitRule {
        kind: String = "type",
        value: String,
        match_type: String,
        vpn_ids: Vec<String>,
        shortest_path: bool,
    }

    SiteNetwork {
        site_id: String,
        vpn_id: String,
        subnets: Texts,
    }

    Resource {
        id: String,
        name: String,
        display_name: String,
        vpn_ids: Vec<String>,
        groups: Vec<GroupRef>,
        fingerprint: Option<Value>,
        /// Missing means https; a broken one means there is nothing to open. Kept as it came.
        launch: Option<Value>,
    }

    UserResources {
        has_error: bool,
        list: Vec<UserResource>,
    }

    UserResource {
        id: String,
        is_by_user: bool,
        status: String,
        online: Option<bool>,
    }

    NasSite {
        site_id: String,
        site_name: String,
        credential: Nas,
    }

    Nas {
        enable: bool,
        has_error: bool,
        health: Option<Value>,
        url_for_remote_access: String,
        smb: NasSmb,
    }

    NasSmb {
        enable: bool,
        port: Option<i64>,
        network_interfaces: Vec<NasAddress>,
    }

    NasAddress {
        address: String,
        max_speed: String,
    }

    DriveUser {
        site_id: String,
        enabled: bool,
        smb: Option<DriveLogin>,
        user_exchange_key: Secret,
    }

    DriveLogin {
        user: String,
        password: Secret,
        drives: Drives,
    }

    Drives {
        personal: Option<PersonalDrive>,
        shared_drive_detail: Vec<SharedDrive>,
    }

    PersonalDrive {
        share_name: String,
        enabled: bool,
        locked: bool,
    }

    SharedDrive {
        id: String,
        share_name: String,
        role: String,
        updated_at: String,
        locked: bool,
    }

    PortSecurity {
        site_id: String,
        has_error: bool,
    }

    RadiusCertificate {
        ca: String,
        cert_fingerprint: String,
        domain: String,
    }

    InspectionConsole {
        enable: bool,
        certificate: String,
        certificate_fingerprint: String,
        all_users: bool,
        groups: Vec<GroupRef>,
        has_error: bool,
    }

    InspectionUser {
        is_by_user: bool,
    }

    InspectionList {
        has_error: bool,
        list: Option<Vec<InspectionCa>>,
    }

    InspectionCa {
        site_id: String,
        site_name: String,
        certificate: String,
        fingerprint: String,
    }

    InspectionSites {
        has_error: bool,
        list: Option<Vec<InspectionSite>>,
    }

    InspectionSite {
        site_id: String,
    }
}

/// A group's id, given by itself or inside an object.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupRef(pub String);

impl Field for GroupRef {
    fn parse(value: &Value) -> Option<Self> {
        let id = value.get("id").unwrap_or(value);
        String::parse(id).map(Self)
    }
}

/// Several values that may also come as one text with commas.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Texts(pub Vec<String>);

impl Field for Texts {
    fn parse(value: &Value) -> Option<Self> {
        let parts = match value {
            Value::String(text) => text
                .split(',')
                .map(|part| part.trim().to_owned())
                .filter(|part| !part.is_empty())
                .collect(),
            other => Vec::parse(other)?,
        };
        Some(Self(parts))
    }
}

/// A decrypted credential. Printing it shows names but no secrets.
#[derive(Clone, Debug, PartialEq)]
pub struct Credential {
    pub kind: Kind,
    pub user: User,
    pub global: Global,
}

impl Credential {
    pub fn read(kind: Kind, user: &Secret, global: &Secret) -> Result<Self> {
        let credential = Self {
            kind,
            user: parse(user)?,
            global: parse(global)?,
        };
        if credential.global.standard_id.is_empty() {
            return Err(Error::Undecryptable);
        }
        Ok(credential)
    }

    pub fn deactivated(&self) -> bool {
        self.user.user_status == "DEACTIVATED"
    }

    pub fn has_feature(&self, name: &str) -> bool {
        self.global.features.iter().any(|feature| feature == name)
    }

    /// What to call the workspace: its own name, or its id when it has none.
    pub fn name(&self) -> &str {
        let global = &self.global;
        let organization = global.org.as_ref().map_or("", |org| &org.name);
        let console = global.console.as_ref().map_or("", |console| &console.name);
        [organization, &global.workspace_name, console]
            .into_iter()
            .find(|name| !name.is_empty())
            .unwrap_or(&global.standard_id)
    }

    /// Everything the person may use here.
    pub fn services(&self) -> Services {
        match self.kind {
            Kind::Console => self.console_services(),
            Kind::Organization => self.organization_services(),
        }
    }

    fn console_services(&self) -> Services {
        let (user, global) = (&self.user, &self.global);
        let wifi_user = user.wifi.0.first().cloned().unwrap_or_default();
        let vpn_users = if self.has_feature("vpn_desktop") {
            &user.vpn_desktop.0
        } else {
            &user.vpn.0
        };
        let by_id = |server: &VpnServer| {
            let same = vpn_users.iter().find(|own| own.id == server.id);
            // A console has one VPN per person, and older ones may not number it on both sides.
            same.or_else(|| vpn_users.first().filter(|own| own.id.is_empty()))
        };
        Services {
            wifi: self.wifi(
                &global.wifi.0,
                |_| Some(&wifi_user),
                |network| WifiCertificate {
                    ca: network.server_ca.clone(),
                    cert: network.server_cert.clone(),
                    cert_fingerprint: network.server_cert_fingerprint.clone(),
                    server_cert_fingerprints: network.server_cert_fingerprints.clone(),
                },
            ),
            vpn: self.vpn(&global.vpn.0, by_id, false),
            splitting: None,
            resources: Vec::new(),
            drives: match (&global.drive, &user.drive) {
                (Some(nas), Some(own)) => vec![DriveAccess {
                    site_name: self.name().to_owned(),
                    nas: nas.clone(),
                    own: own.clone(),
                }],
                _ => Vec::new(),
            },
            wired: None,
            inspection: global.ssl_inspection.as_ref().and_then(|section| {
                if section.has_error {
                    return None;
                }
                let by_user = user
                    .ssl_inspection
                    .as_ref()
                    .is_some_and(|own| own.is_by_user);
                let given = section.all_users || self.has(by_user, &section.groups);
                let offered = section.enable && given;
                Some(Vec::from_iter(offered.then(|| InspectionCa {
                    site_id: String::new(),
                    site_name: self.name().to_owned(),
                    certificate: section.certificate.clone(),
                    fingerprint: section.certificate_fingerprint.clone(),
                })))
            }),
        }
    }

    fn organization_services(&self) -> Services {
        let (user, global) = (&self.user.services, &self.global.services);
        let vpn_users = match user.desktop_vpn.0.as_slice() {
            [] => &user.mobile_vpn.0,
            _ => &user.desktop_vpn.0,
        };
        let wifi_of = |network: &WifiNetwork| {
            let mut own = user.wifi.0.iter();
            own.find(|own| own.site_id == network.site_id)
        };
        let vpn_of = |server: &VpnServer| {
            let mut own = vpn_users.iter();
            own.find(|own| own.site_id == server.site_id)
        };
        let resources = user.resources.as_ref().filter(|own| !own.has_error);
        let resource = |resource: &Resource| {
            let mut own = resources?.list.iter();
            let own = own.find(|own| own.id == resource.id)?;
            let access = ResourceAccess {
                resource: resource.clone(),
                status: own.status.clone(),
                online: own.online,
            };
            self.has(own.is_by_user, &resource.groups).then_some(access)
        };
        let drive = |nas: &NasSite| {
            let mut own = user.drive.0.iter();
            let own = own.find(|own| own.site_id == nas.site_id)?;
            Some(DriveAccess {
                site_name: nas.site_name.clone(),
                nas: nas.credential.clone(),
                own: own.clone(),
            })
        };
        Services {
            wifi: self.wifi(&global.wifi.list, wifi_of, |_| {
                global.wifi.certificate.clone()
            }),
            vpn: self.vpn(&global.vpn.list, vpn_of, global.vpn.mfa_enforced),
            splitting: global.vpn.splitting.clone(),
            resources: global.vpn.resources.iter().filter_map(resource).collect(),
            drives: global.drive.0.iter().filter_map(drive).collect(),
            wired: self.wired(),
            inspection: self.inspection(),
        }
    }

    fn wifi<'a>(
        &self,
        networks: &[WifiNetwork],
        own: impl Fn(&WifiNetwork) -> Option<&'a WifiUser>,
        certificate: impl Fn(&WifiNetwork) -> WifiCertificate,
    ) -> Vec<WifiAccess> {
        let access = |network: &WifiNetwork| {
            let own = own(network);
            let by_user = own.is_some_and(|own| own.is_by_user);
            self.has(by_user, &network.groups).then(|| WifiAccess {
                network: network.clone(),
                certificate: certificate(network),
                username: own.map(|own| own.username.clone()).unwrap_or_default(),
                password: self.user.token.clone(),
            })
        };
        networks.iter().filter_map(access).collect()
    }

    fn vpn<'a>(
        &self,
        servers: &[VpnServer],
        own: impl Fn(&VpnServer) -> Option<&'a VpnClient>,
        mfa: bool,
    ) -> Vec<VpnAccess> {
        let access = |server: &VpnServer| {
            // Without the person's own entry there is no key to connect with.
            let client = own(server)?;
            self.has(client.is_by_user, &server.groups)
                .then(|| VpnAccess {
                    server: server.clone(),
                    client: client.clone(),
                    mfa: mfa || server.mfa_enforced,
                })
        };
        servers.iter().filter_map(access).collect()
    }

    fn wired(&self) -> Option<WiredAccess> {
        let mut ports = self.user.services.port_security.0.iter();
        ports.find(|port| !port.has_error)?;
        let certificate = self.global.radius_cert.clone()?;
        let needed = [
            self.user.radius_username.as_str(),
            self.user.token.expose(),
            &certificate.ca,
            &certificate.cert_fingerprint,
            &certificate.domain,
        ];
        let complete = needed.iter().all(|part| !part.is_empty());
        complete.then(|| WiredAccess {
            username: self.user.radius_username.clone(),
            password: self.user.token.clone(),
            certificate,
        })
    }

    /// `None` while a section is missing or has an error: the state is unknown then, which is not
    /// the same as "no certificate".
    fn inspection(&self) -> Option<Vec<InspectionCa>> {
        let all = self.global.services.ssl_inspection.as_ref()?;
        let own = self.user.services.ssl_inspection.as_ref()?;
        if all.has_error || own.has_error {
            return None;
        }
        let (all, own) = (all.list.as_ref()?, own.list.as_ref()?);
        let sites: BTreeSet<_> = own.iter().map(|site| &site.site_id).collect();
        let offered = all.iter().filter(|ca| sites.contains(&ca.site_id));
        Some(offered.cloned().collect())
    }

    /// The person has a service by themselves, through one of their groups, or through a group
    /// above one of theirs.
    fn has(&self, by_user: bool, groups: &[GroupRef]) -> bool {
        let listed = |id: &String| groups.iter().any(|group| group.0 == *id);
        by_user
            || self.user.groups.iter().any(|own| {
                let mut known = self.global.user_groups.iter();
                listed(&own.0)
                    || known.any(|group| {
                        group.id == own.0
                            && (listed(&group.up_id) || group.up_ids.iter().any(listed))
                    })
            })
    }
}

fn parse<T: Field>(text: &Secret) -> Result<T> {
    // The parser's own message can quote the text, so it goes no further.
    let value: Value = serde_json::from_str(text.expose()).map_err(|_| Error::Undecryptable)?;
    T::parse(&value).ok_or(Error::Undecryptable)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Services {
    pub wifi: Vec<WifiAccess>,
    pub vpn: Vec<VpnAccess>,
    pub splitting: Option<Splitting>,
    pub resources: Vec<ResourceAccess>,
    pub drives: Vec<DriveAccess>,
    pub wired: Option<WiredAccess>,
    /// The certificates on offer, or `None` while that is unknown: change nothing then.
    pub inspection: Option<Vec<InspectionCa>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WifiAccess {
    pub network: WifiNetwork,
    pub certificate: WifiCertificate,
    pub username: String,
    pub password: Secret,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VpnAccess {
    pub server: VpnServer,
    pub client: VpnClient,
    /// Connecting needs a session that a browser sign-in opened.
    pub mfa: bool,
}

impl VpnAccess {
    pub fn usable(&self) -> bool {
        let VpnServer {
            enable,
            deleted,
            health,
            ..
        } = &self.server;
        *enable && !deleted && health.available && health.running && health.configured
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResourceAccess {
    pub resource: Resource,
    pub status: String,
    pub online: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DriveAccess {
    pub site_name: String,
    pub nas: Nas,
    pub own: DriveUser,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WiredAccess {
    pub username: String,
    pub password: Secret,
    pub certificate: RadiusCertificate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Service {
    Wifi,
    Vpn,
    SplitVpn,
    Resources,
    Files,
    Wired,
    Inspection,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    Gained,
    Changed,
    Lost,
}

impl Services {
    pub fn offered(&self) -> Vec<Service> {
        let has = [
            (Service::Wifi, !self.wifi.is_empty()),
            (Service::Vpn, !self.vpn.is_empty()),
            (Service::SplitVpn, self.splits()),
            (Service::Resources, !self.resources.is_empty()),
            (Service::Files, !self.drives.is_empty()),
            (Service::Wired, self.wired.is_some()),
            (
                Service::Inspection,
                self.inspection.as_ref().is_some_and(|c| !c.is_empty()),
            ),
        ];
        has.into_iter()
            .filter_map(|(s, has)| has.then_some(s))
            .collect()
    }

    fn splits(&self) -> bool {
        self.splitting.as_ref().is_some_and(|split| split.enabled)
    }

    /// What has to be acted on when `self` takes the place of `old`.
    pub fn changes_since(&self, old: &Self) -> Vec<(Service, Change)> {
        let same = [
            (Service::Wifi, self.wifi == old.wifi),
            (Service::Vpn, self.vpn == old.vpn),
            (Service::SplitVpn, self.splitting == old.splitting),
            (Service::Resources, self.resources == old.resources),
            (Service::Files, self.drives == old.drives),
            (Service::Wired, self.wired == old.wired),
            // While the state is unknown nothing may be done about certificates.
            (
                Service::Inspection,
                self.inspection.is_none() || self.inspection == old.inspection,
            ),
        ];
        let (before, now) = (old.offered(), self.offered());
        let change = |(service, same): (Service, bool)| {
            if same {
                return None;
            }
            // Certificates that were unknown may have been there: whoever installed one has to look.
            let was_unknown = service == Service::Inspection && old.inspection.is_none();
            let had = before.contains(&service) || was_unknown;
            match (had, now.contains(&service)) {
                (false, true) => Some((service, Change::Gained)),
                (true, false) => Some((service, Change::Lost)),
                (true, true) => Some((service, Change::Changed)),
                (false, false) => None,
            }
        };
        same.into_iter().filter_map(change).collect()
    }
}
