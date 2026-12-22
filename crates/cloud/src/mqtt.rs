//! The part of MQTT 3.1.1 this app needs: connect, subscribe, publish without acknowledgement, and
//! the check that the other end is still there.

/// AWS IoT takes at most 128 KiB in a message; the rest is room for the topic.
pub(crate) const MAX_PACKET: usize = 132 * 1024;
const MAX_TOPIC: usize = 1024;

pub(crate) const PING: [u8; 2] = [0xC0, 0];
pub(crate) const DISCONNECT: [u8; 2] = [0xE0, 0];

#[derive(Debug, PartialEq)]
pub(crate) enum Packet {
    /// Whether the broker took the connection.
    Connected(bool),
    /// Whether it took every subscription.
    Subscribed(bool),
    Message {
        topic: String,
        payload: Vec<u8>,
    },
    Pong,
}

/// The other end does not speak MQTT, or says something that was not asked for.
#[derive(Debug, PartialEq)]
pub(crate) struct Broken;

pub(crate) fn connect(client: &str, keep_alive: u16) -> Vec<u8> {
    let mut body = text("MQTT");
    // Version 3.1.1 and a clean session: what was missed is not wanted later.
    body.extend([4, 2]);
    body.extend(keep_alive.to_be_bytes());
    body.extend(text(client));
    packet(0x10, &body)
}

pub(crate) fn subscribe(topic: &str) -> Vec<u8> {
    let mut body = vec![0, 1];
    body.extend(text(topic));
    body.push(0);
    packet(0x82, &body)
}

pub(crate) fn publish(topic: &str, payload: &[u8]) -> Vec<u8> {
    let mut body = text(topic);
    body.extend(payload);
    packet(0x30, &body)
}

fn text(text: &str) -> Vec<u8> {
    let length = u16::try_from(text.len()).unwrap_or(u16::MAX);
    let mut out = length.to_be_bytes().to_vec();
    out.extend(&text.as_bytes()[..usize::from(length)]);
    out
}

fn packet(first: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![first];
    let mut left = body.len();
    loop {
        let more = if left > 127 { 128 } else { 0 };
        out.push(u8::try_from(left % 128).unwrap_or_default() | more);
        left /= 128;
        if left == 0 {
            break;
        }
    }
    out.extend(body);
    out
}

/// Takes the first whole packet out of what has arrived.
pub(crate) fn take(buffer: &mut Vec<u8>) -> Result<Option<Packet>, Broken> {
    let mut length = 0;
    let mut used = 1;
    loop {
        let Some(&byte) = buffer.get(used) else {
            return Ok(None);
        };
        length |= usize::from(byte & 127) << (7 * (used - 1));
        used += 1;
        if byte & 128 == 0 {
            break;
        }
        if used > 4 {
            return Err(Broken);
        }
    }
    if length > MAX_PACKET {
        return Err(Broken);
    }
    if buffer.len() < used + length {
        return Ok(None);
    }
    let rest = buffer.split_off(used + length);
    let whole = std::mem::replace(buffer, rest);
    read(whole[0], &whole[used..]).map(Some)
}

fn read(first: u8, body: &[u8]) -> Result<Packet, Broken> {
    match (first >> 4, body) {
        (2, [_, code]) => Ok(Packet::Connected(*code == 0)),
        (9, [_, _, codes @ ..]) => {
            let good = !codes.is_empty() && codes.iter().all(|code| *code < 3);
            Ok(Packet::Subscribed(good))
        }
        // Only what was subscribed to, without acknowledgement.
        (3, [high, low, rest @ ..]) if first & 0b110 == 0 => {
            let length = usize::from(u16::from_be_bytes([*high, *low]));
            let (topic, payload) = rest.split_at_checked(length).ok_or(Broken)?;
            let topic = std::str::from_utf8(topic).map_err(|_| Broken)?;
            if topic.len() > MAX_TOPIC {
                return Err(Broken);
            }
            Ok(Packet::Message {
                topic: topic.into(),
                payload: payload.into(),
            })
        }
        (13, []) => Ok(Packet::Pong),
        _ => Err(Broken),
    }
}

pub(crate) fn fuzz(bytes: &[u8]) {
    let mut buffer = bytes.to_vec();
    while let Ok(Some(_)) = take(&mut buffer) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_is_read_in_pieces_and_in_a_row() {
        for size in [0, 1, 100, 200, 20_000, 128 * 1024] {
            let payload = vec![7; size];
            let one = publish("a/b", &payload);
            let mut buffer = Vec::new();
            for piece in one.chunks(5000) {
                assert_eq!(take(&mut buffer), Ok(None));
                buffer.extend(piece);
            }
            buffer.extend(PING.map(|byte| if byte == 0xC0 { 0xD0 } else { byte }));
            let topic = "a/b".to_owned();
            let expected = Packet::Message { topic, payload };
            assert_eq!(take(&mut buffer), Ok(Some(expected)));
            assert_eq!(take(&mut buffer), Ok(Some(Packet::Pong)));
            assert_eq!(take(&mut buffer), Ok(None));
        }
        // From the standard: 321 is written as 193 and 2.
        assert_eq!(packet(0, &[0; 321])[1..3], [193, 2]);
    }

    #[test]
    fn what_is_not_expected_breaks_the_connection() {
        for bytes in [
            &[0x30, 0xFF, 0xFF, 0xFF, 0xFF, 1][..],
            &[0x30, 0xFF, 0xFF, 0x7F],
            &[0x30, 2, 0, 9],
            &[0x30, 3, 0, 1, 0xFF],
            &[0x32, 4, 0, 1, b'a', 0],
            &[0x10, 0],
            &[0x20, 1, 0],
            &[0x90, 1, 0],
            &[0xD0, 1, 0],
        ] {
            assert_eq!(take(&mut bytes.to_vec()), Err(Broken), "{bytes:?}");
        }
        assert_eq!(
            take(&mut vec![0x90, 3, 0, 1, 0x80]),
            Ok(Some(Packet::Subscribed(false)))
        );
        assert_eq!(
            take(&mut vec![0x20, 2, 0, 5]),
            Ok(Some(Packet::Connected(false)))
        );
    }
}
