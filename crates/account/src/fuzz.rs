//! Each takes any bytes and must neither panic nor hang nor use memory without a bound.

use crate::{
    client, credential::Credential, credential::Kind, crypto, http, link::Link, secret::Secret,
};

pub fn link(bytes: &[u8]) {
    if let Ok(text) = std::str::from_utf8(bytes) {
        // Whatever was taken names only allowed hosts, and no error quotes the link.
        let _ = Link::parse(text);
        let _ = crate::host::CloudHost::parse(text);
        let _ = crate::link::organization_name(text);
    }
}

pub fn answer(bytes: &[u8]) {
    client::fuzz(bytes);
}

pub fn response(bytes: &[u8]) {
    let mut from = bytes;
    let _ = http::read_response(&mut from);
}

pub fn credential(bytes: &[u8]) {
    let half = bytes.len() / 2;
    let text = |bytes: &[u8]| Secret::new(String::from_utf8_lossy(bytes));
    let (user, global) = (text(&bytes[..half]), text(&bytes[half..]));
    for kind in [Kind::Console, Kind::Organization] {
        if let Ok(credential) = Credential::read(kind, &user, &global) {
            let services = credential.services();
            assert!(services.changes_since(&services).is_empty());
            let _ = credential.name();
        }
    }
}

pub fn sealed(bytes: &[u8]) {
    let text = String::from_utf8_lossy(bytes);
    let key = Secret::new(crypto::to_base64(&[7; 32]));
    let _ = crypto::open_global(&text, &key);
    let _ = crypto::open_link_value(&text, &key);
    if let Ok(key) = crypto::DeviceKey::generate() {
        let _ = key.open(&text);
    }
}
