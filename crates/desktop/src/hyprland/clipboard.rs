//! Wayland hands us the transfer pipe with the request. Each source keeps the
//! text it offered, even if another copy arrives before the paste.

use super::{Remote, State, error};
use crate::clipboard::{self, TYPES};
use std::os::fd::AsFd;
use std::sync::Arc;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop, event_created_child};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self as device, ExtDataControlDeviceV1 as Device},
    ext_data_control_manager_v1::ExtDataControlManagerV1 as Manager,
    ext_data_control_offer_v1::{self as offer, ExtDataControlOfferV1 as Offer},
    ext_data_control_source_v1::{self as source, ExtDataControlSourceV1 as Source},
};

delegate_noop!(State: ignore Manager);

const OURS: &str = "application/x-unifi-remote-clipboard";

pub struct Clipboard {
    manager: Manager,
    device: Device,
    offers: Vec<(Offer, Vec<String>)>,
}

impl Clipboard {
    pub fn new(s: &State, seat: &WlSeat) -> Result<Self, String> {
        let manager: Manager = s.globals.bind(&s.qh, 1..=1, ()).map_err(error)?;
        let device = manager.get_data_device(seat, &s.qh, ());
        Ok(Self {
            manager,
            device,
            offers: Vec::new(),
        })
    }
}

impl Remote {
    pub fn offer(&self, text: Arc<str>) -> Result<(), String> {
        self.0.call(move |s| {
            let clipboard = s.clipboard.as_ref().ok_or("no clipboard")?;
            let source = clipboard.manager.create_data_source(&s.qh, text);
            for mime in TYPES.into_iter().chain([OURS]) {
                source.offer(mime.into());
            }
            clipboard.device.set_selection(Some(&source));
            s.connection.flush().map_err(error)
        })?
    }
}

impl Dispatch<Source, Arc<str>> for State {
    fn event(
        _: &mut Self,
        source: &Source,
        event: source::Event,
        text: &Arc<str>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            source::Event::Send { mime_type, fd } if TYPES.contains(&mime_type.as_str()) => {
                clipboard::deliver(move || Ok(fd), text.clone(), |_| {})
            }
            source::Event::Cancelled => source.destroy(),
            _ => {}
        }
    }
}

impl Dispatch<Offer, ()> for State {
    fn event(
        s: &mut Self,
        offer: &Offer,
        event: offer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let offer::Event::Offer { mime_type } = event
            && let Some(clipboard) = &mut s.clipboard
            && let Some((_, types)) = clipboard.offers.iter_mut().find(|(o, _)| o == offer)
        {
            types.push(mime_type);
        }
    }
}

fn readable(types: &[String]) -> Option<&'static str> {
    if types.iter().any(|t| t == OURS) {
        return None;
    }
    clipboard::readable(types)
}

impl Dispatch<Device, ()> for State {
    event_created_child!(State, Device, [device::EVT_DATA_OFFER_OPCODE => (Offer, ())]);

    fn event(
        s: &mut Self,
        device: &Device,
        event: device::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(c) = &mut s.clipboard else { return };
        match event {
            device::Event::DataOffer { id } => c.offers.push((id, Vec::new())),
            device::Event::Selection {
                id: Some(ref offer),
            }
            | device::Event::PrimarySelection {
                id: Some(ref offer),
            } => {
                if let Some(i) = c.offers.iter().position(|(o, _)| o == offer) {
                    let (_, types) = c.offers.swap_remove(i);
                    if matches!(event, device::Event::Selection { .. })
                        && let Some(mime) = readable(&types)
                    {
                        match rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC) {
                            Ok((read, write)) => {
                                offer.receive(mime.into(), write.as_fd());
                                clipboard::fetch(move || Ok(read), s.to.clone());
                            }
                            Err(e) => eprintln!("cannot read the clipboard: {e}"),
                        }
                    }
                }
                offer.destroy();
            }
            device::Event::Finished => {
                device.destroy();
                s.clipboard = None;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_echo_or_secret_even_if_text_came_first() {
        let mut types = vec![TYPES[0].to_owned()];
        assert_eq!(readable(&types), Some(TYPES[0]));
        for marker in [OURS, "x-kde-passwordManagerHint"] {
            types.push(marker.into());
            assert_eq!(readable(&types), None);
            types.pop();
        }
    }
}
