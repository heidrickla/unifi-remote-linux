//! Consoles at other addresses than the workspace's own: UniFi drives, and machines that only
//! pretend to be one.

use crate::{
    routes::Request,
    world::{ORGANIZATION, World},
};
use serde_json::{Value, json};
use std::net::Ipv4Addr;

/// The id of the console that has the organization's drives.
pub const NAS: &str = "std-nas-0001";

impl World {
    /// Lets the console at an address answer with this id. Its address also has to be among
    /// [`crate::Mock::set_consoles`].
    pub fn set_console_at(&mut self, address: Ipv4Addr, id: &str) {
        self.consoles_at.insert(address, id.into());
    }

    /// Puts the organization's drive at these addresses, fastest first, with these shared folders
    /// besides the personal one.
    pub fn offer_drive(&mut self, addresses: &[Ipv4Addr], port: u16, shared: &[&str]) {
        let global = self.global.get_mut(ORGANIZATION).expect("the organization");
        global["consoles"] =
            json!([{"id": "nas-1", "site_ids": ["site-1"], "standard_id_hashed": NAS}]);
        let speeds = (1..).map(|n| (100_000 / n).to_string());
        let interfaces = addresses.iter().zip(speeds);
        let interfaces: Vec<Value> = interfaces
            .map(|(address, speed)| json!({"address": address.to_string(), "max_speed": speed}))
            .collect();
        let smb = &mut global["services"]["drive"]["list"][0]["credential"]["smb"];
        smb["network_interfaces"] = interfaces.into();
        smb["port"] = port.into();
        let shared: Vec<Value> = shared
            .iter()
            .map(|name| json!({"id": name, "share_name": name, "role": "editor"}))
            .collect();
        let user = self.user.get_mut(ORGANIZATION).expect("the organization");
        user["services"]["drive"]["list"][0]["smb"]["drives"]["shared_drive_detail"] =
            shared.into();
    }
}

/// The id with which the console answers at the address the request was sent to.
pub(crate) fn id_at(world: &World, request: &Request) -> String {
    let host = request.host.split(':').next().unwrap_or_default();
    let known = host
        .parse()
        .ok()
        .and_then(|address: Ipv4Addr| world.consoles_at.get(&address));
    known.unwrap_or(&world.console_id).clone()
}
