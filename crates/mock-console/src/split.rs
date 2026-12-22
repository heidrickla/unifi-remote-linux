//! Changes any part of what the credentials say, for split VPN and private resources.

use crate::world::{Kind, World};
use serde_json::Value;

impl World {
    /// `{"global": {"/services/vpn/splitting": {..}}, "user": {"/services/resources": {..}}}`: the
    /// value at each place becomes this one. The object around it has to be there. New downloads
    /// have it.
    pub fn change_places(&mut self, kind: Kind, change: &Value) {
        let name = Self::kind_name(kind);
        self.change(|world| {
            for (part, places) in [("global", &mut world.global), ("user", &mut world.user)] {
                let credential = places.get_mut(name).expect("a credential");
                for (place, value) in change[part].as_object().into_iter().flatten() {
                    let (parent, key) = place.rsplit_once('/').expect("a place");
                    credential.pointer_mut(parent).expect("its parent")[key] = value.clone();
                }
            }
        });
    }
}
