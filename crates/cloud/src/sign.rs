//! AWS Signature Version 4 in an address, as AWS documents it for MQTT over a WebSocket.

use account::Secret;
use aws_lc_rs::{
    digest::{SHA256, digest},
    hmac,
};
use std::fmt::Write;
use time::OffsetDateTime;

const ALGORITHM: &str = "AWS4-HMAC-SHA256";

pub(crate) struct Keys {
    pub access: String,
    pub secret: Secret,
    pub session: Secret,
}

/// What is asked for, and of whom.
struct Target<'a> {
    host: &'a str,
    path: &'a str,
    region: &'a str,
    service: &'a str,
    body_hash: &'a str,
    /// Seconds for which the address is good, where the service wants that said.
    lasts: Option<u32>,
}

/// The path and query that open a connection to the broker.
pub(crate) fn broker_path(keys: &Keys, host: &str, region: &str, wall_ms: i64) -> Secret {
    let target = Target {
        host,
        path: "/mqtt",
        region,
        service: "iotdevicegateway",
        body_hash: &hex(digest(&SHA256, b"").as_ref()),
        lasts: None,
    };
    let query = signed_query(keys, &target, wall_ms);
    // This service takes the token beside the signed part, unlike most.
    let token = encode(keys.session.expose());
    Secret::new(format!(
        "{}?{query}&X-Amz-Security-Token={token}",
        target.path
    ))
}

fn signed_query(keys: &Keys, target: &Target, wall_ms: i64) -> String {
    let time = stamp(wall_ms);
    let scope = format!(
        "{}/{}/{}/aws4_request",
        &time[..8],
        target.region,
        target.service
    );
    let credential = encode(&format!("{}/{scope}", keys.access));
    let lasts = target
        .lasts
        .map_or(String::new(), |lasts| format!("&X-Amz-Expires={lasts}"));
    let query = format!(
        "X-Amz-Algorithm={ALGORITHM}&X-Amz-Credential={credential}&X-Amz-Date={time}{lasts}&X-Amz-SignedHeaders=host"
    );
    let request = format!(
        "GET\n{}\n{query}\nhost:{}\n\nhost\n{}",
        target.path, target.host, target.body_hash
    );
    let request = hex(digest(&SHA256, request.as_bytes()).as_ref());
    let text = format!("{ALGORITHM}\n{time}\n{scope}\n{request}");
    let mut key = hmac::sign(
        &hmac::Key::new(
            hmac::HMAC_SHA256,
            Secret::new(format!("AWS4{}", keys.secret.expose()))
                .expose()
                .as_bytes(),
        ),
        &time.as_bytes()[..8],
    );
    for part in [target.region, target.service, "aws4_request", &text] {
        key = hmac::sign(
            &hmac::Key::new(hmac::HMAC_SHA256, key.as_ref()),
            part.as_bytes(),
        );
    }
    format!("{query}&X-Amz-Signature={}", hex(key.as_ref()))
}

/// `20130524T000000Z`
fn stamp(wall_ms: i64) -> String {
    let time = OffsetDateTime::from_unix_timestamp(wall_ms.div_euclid(1000))
        .unwrap_or(OffsetDateTime::UNIX_EPOCH);
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        time.year(),
        u8::from(time.month()),
        time.day(),
        time.hour(),
        time.minute(),
        time.second()
    )
}

fn encode(text: &str) -> String {
    text.bytes().fold(String::new(), |mut out, byte| {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(char::from(byte));
            }
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
        out
    })
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The example in Amazon's documentation, "Authenticating Requests: Using Query Parameters".
    #[test]
    fn the_published_example_comes_out_the_same() {
        let keys = Keys {
            access: "AKIAIOSFODNN7EXAMPLE".into(),
            secret: Secret::new("wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"),
            session: Secret::default(),
        };
        let target = Target {
            host: "examplebucket.s3.amazonaws.com",
            path: "/test.txt",
            region: "us-east-1",
            service: "s3",
            body_hash: "UNSIGNED-PAYLOAD",
            lasts: Some(86400),
        };
        // 2013-05-24
        let query = signed_query(&keys, &target, 1_369_353_600_000);
        assert!(query.contains("&X-Amz-Date=20130524T000000Z&"), "{query}");
        assert!(
            query.ends_with(
                "&X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
            ),
            "{query}"
        );
    }
}
