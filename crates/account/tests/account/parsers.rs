//! The parsers of what others send, with hostile and random input. The same entry points are fuzz
//! targets in ../fuzz, which run longer.

use account::{Error, Link, fuzz};
use proptest::prelude::*;

const HUB: &str = "acme.ui.direct";

fn encode(text: &str) -> String {
    text.bytes().map(|b| format!("%{b:02X}")).collect()
}

fn setup(inner: &str) -> String {
    format!(
        "identity-standard://identity-standard/setup?url={}",
        encode(inner)
    )
}

fn returned(dn: &str, a: &str) -> String {
    let inner = format!("https://{a}/x?a={a}&id=1&code=2&src=ucs");
    format!(
        "identity-standard://identity-standard/idp?dn={dn}&url={}",
        encode(&inner)
    )
}

#[test]
fn links_that_are_not_ours_are_dropped() {
    assert!(matches!(
        Link::parse(&returned(HUB, HUB)),
        Ok(Link::Return { .. })
    ));
    let organization = setup(&format!("https://x/y?a={HUB}&id=1&src=ucs"));
    assert!(matches!(
        Link::parse(&organization),
        Ok(Link::Organization(_))
    ));
    let vpn = format!("identity-standard://identity-standard/vpn-session?a={HUB}&id=1&code=2");
    assert!(matches!(Link::parse(&vpn), Ok(Link::VpnSession { .. })));
    let inside = format!("identity-standard://identity-standard/vpn-session?a={HUB}&id=1&code=2");
    assert!(matches!(
        Link::parse(&setup(&inside)),
        Ok(Link::VpnSession { .. })
    ));

    let refused = |link: &str| match Link::parse(link) {
        Err(Error::Link(_) | Error::HostNotAllowed | Error::NeedsNewInvitation) => {}
        other => panic!("{link}: {other:?}"),
    };
    // `dn` in the wrong place, for a wrong host, or for another hub than the inner link's.
    let dn_elsewhere = returned(HUB, HUB).replace("/idp?", "/setup?");
    refused(&dn_elsewhere);
    refused(&returned("evil.example", "evil.example"));
    refused(&returned("acme.ui.com", "acme.ui.com"));
    refused(&returned(HUB, "other.ui.direct"));
    refused(&returned(HUB, HUB).replace(&format!("dn={HUB}&"), ""));
    for text in [
        "",
        "https://acme.ui.direct/?a=acme.ui.direct&id=1&src=ucs",
        "identity-standard://other/setup?url=x%3Fa%3Dacme.ui.direct",
        "identity-standard://identity-standard/setup",
        "identity-standard://identity-standard/setup?url=",
        "identity-standard://identity-standard/setup?url=%",
        "identity-standard://identity-standard/setup?url=%FF",
        "identity-standard://identity-standard/setup?x=1",
    ] {
        refused(text);
    }
    for query in [
        "a=evil.example&id=1&src=ucs",
        "a=acme.ui.com&id=1&src=ucs",
        "id=1&src=ucs",
        "a=acme.ui.direct&src=ucs",
        "a=acme.ui.direct&id=&src=ucs",
        "a=acme.ui.direct&id=1&id=2&src=ucs",
        "a=acme.ui.direct&id=a b&src=ucs",
        "a=acme.ui.direct&id=1%0d%0ax&src=ucs",
        "oa=evil.example&org=acme&id=1",
        // A single console's link without a token, and with one that is not sealed.
        "a=acme.ui.com&id=1",
        "a=acme.ui.com&id=1&t=AAAA",
    ] {
        refused(&setup(&format!("https://x/y?{query}")));
    }
    refused(&setup(&format!(
        "https://x/y?a={HUB}&id={}&src=ucs",
        "1".repeat(20_000)
    )));
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::with_cases(2000) })]

    #[test]
    fn any_bytes_are_survived(bytes in proptest::collection::vec(any::<u8>(), 0..600)) {
        fuzz::link(&bytes);
        fuzz::answer(&bytes);
        fuzz::response(&bytes);
        fuzz::credential(&bytes);
        fuzz::sealed(&bytes);
    }

    #[test]
    fn nearly_right_links_are_survived(
        parts in proptest::collection::vec(
            ("(a|id|t|sid|ip|wifi|tek|did|ft|src|oa|org|type|dn|url)", "\\PC{0,20}"), 0..8),
        path in "(setup|idp|vpn-session|)",
    ) {
        let query: Vec<_> = parts.iter().map(|(n, v)| format!("{n}={v}")).collect();
        let query = query.join("&");
        fuzz::link(format!("identity-standard://identity-standard/{path}?{query}").as_bytes());
        fuzz::link(setup(&format!("https://x/y?{query}")).as_bytes());
    }

    #[test]
    fn nearly_right_answers_are_survived(
        status in 100u16..600,
        length in proptest::option::of(0usize..80),
        chunked in any::<bool>(),
        body in "\\PC{0,60}",
    ) {
        let mut head = format!("HTTP/1.1 {status} X\r\n");
        if let Some(length) = length {
            head += &format!("content-length: {length}\r\n");
        }
        if chunked {
            head += "transfer-encoding: chunked\r\n";
        }
        fuzz::response(format!("{head}\r\n{body}").as_bytes());
        fuzz::response(format!("{head}\r\n{:x}\r\n{body}\r\n0\r\n\r\n", body.len()).as_bytes());
    }
}
