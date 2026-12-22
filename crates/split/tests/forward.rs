//! What programs get from the name server when the servers behind it are slow, short or lie.

use proptest::prelude::*;
use split::{
    forward::{Names, Server, Way, fuzz, respond},
    message::{A, AAAA, Answer, Found, GOOD, HTTPS, Question},
};
use std::{net::IpAddr, sync::Mutex};

const CNAME: u16 = 5;

/// A site whose server gives these answers, by name.
#[derive(Default)]
struct Site {
    records: Vec<(&'static str, &'static str, u16, Vec<u8>)>,
    led: Mutex<Vec<(String, Vec<String>, u32)>>,
    full: bool,
}

fn wire(host: &str) -> Vec<u8> {
    let bytes = Question::new(host, A).unwrap().bytes(0);
    bytes[12..bytes.len() - 4].to_vec()
}

impl Names for Site {
    fn way(&self, name: &str) -> Way {
        match name.ends_with("corp.example") {
            true => Way::Site(vec![([10, 20, 0, 53].into(), 1)]),
            false => Way::Usual,
        }
    }
    fn ask_usual(&self, question: &Question) -> Option<Vec<u8>> {
        self.ask(&[], question).map(|(bytes, _)| bytes)
    }
    fn ask(&self, _: &[Server], question: &Question) -> Option<(Vec<u8>, Answer)> {
        let mut bytes = question.bytes(3);
        (bytes[2], bytes[3]) = (0x81, 0x80);
        for (asked, owner, kind, data) in &self.records {
            if *asked == question.name {
                bytes[7] += 1;
                bytes.extend(wire(owner));
                bytes.extend([0, *kind as u8, 0, 1, 0, 0, 0, 5, 0, data.len() as u8]);
                bytes.extend(data);
            }
        }
        let answer = Answer::read(&bytes, 3, question)?;
        Some((bytes, answer))
    }
    fn lead(&self, name: &str, found: &Found) -> bool {
        let addresses = found.addresses.iter().map(IpAddr::to_string).collect();
        let entry = (name.to_owned(), addresses, found.ttl);
        self.led.lock().unwrap().push(entry);
        !self.full
    }
}

/// The code and the addresses a program gets.
fn get(site: &Site, host: &str, kind: u16) -> (u8, Vec<String>) {
    let question = Question::new(host, kind).unwrap();
    let answer = respond(&question.bytes(9), site).unwrap();
    let answer = Answer::read(&answer, 9, &question).unwrap();
    let found = answer.follow(host).unwrap();
    let addresses = found.addresses.iter().map(IpAddr::to_string).collect();
    (answer.code, addresses)
}

#[test]
fn a_chain_over_several_questions_is_led_under_the_first_name() {
    let site = Site {
        records: vec![
            (
                "w.corp.example",
                "w.corp.example",
                CNAME,
                wire("x.cdn.example"),
            ),
            (
                "x.cdn.example",
                "x.cdn.example",
                CNAME,
                wire("y.cdn.example"),
            ),
            ("y.cdn.example", "y.cdn.example", A, vec![203, 0, 113, 7]),
        ],
        ..Site::default()
    };
    let expected = vec!["203.0.113.7".to_owned()];
    assert_eq!(get(&site, "w.corp.example", A), (GOOD, expected.clone()));
    let led = site.led.lock().unwrap().clone();
    assert_eq!(led, [("w.corp.example".to_owned(), expected, 5)]);
}

#[test]
fn a_server_that_lies_gets_nothing_led() {
    let site = Site {
        records: vec![
            ("w.corp.example", "bank.example", A, vec![203, 0, 113, 66]),
            ("w.corp.example", "w.corp.example", A, vec![127, 0, 0, 1]),
            (
                "w.corp.example",
                "w.corp.example",
                A,
                vec![169, 254, 169, 254],
            ),
            ("w.corp.example", "w.corp.example", A, vec![0, 0, 0, 0]),
            (
                "o.corp.example",
                "o.corp.example",
                CNAME,
                wire("o.corp.example"),
            ),
        ],
        ..Site::default()
    };
    assert_eq!(get(&site, "w.corp.example", A), (GOOD, vec![]));
    assert!(site.led.lock().unwrap().is_empty());
    assert_eq!(get(&site, "o.corp.example", A).0, 2, "a circle");
}

#[test]
fn an_address_without_a_way_is_not_given_out() {
    let site = Site {
        records: vec![("w.corp.example", "w.corp.example", A, vec![10, 20, 0, 10])],
        full: true,
        ..Site::default()
    };
    assert_eq!(get(&site, "w.corp.example", A), (2, vec![]));
}

#[test]
fn there_is_no_ipv6_beside_the_tunnel() {
    let site = Site {
        records: vec![
            ("w.corp.example", "w.corp.example", AAAA, vec![0x20; 16]),
            ("w.corp.example", "w.corp.example", HTTPS, vec![0, 1, 0]),
        ],
        ..Site::default()
    };
    for kind in [AAAA, HTTPS] {
        assert_eq!(get(&site, "w.corp.example", kind), (GOOD, vec![]));
    }
}

#[test]
fn other_names_are_handed_on_as_they_are() {
    let site = Site {
        records: vec![("w.example", "w.example", AAAA, vec![0x20; 16])],
        ..Site::default()
    };
    let (code, addresses) = get(&site, "w.example", AAAA);
    assert_eq!((code, addresses.len()), (GOOD, 1));
}

/// A question, and an answer to it with some of its bytes changed.
fn input() -> impl Strategy<Value = Vec<u8>> {
    let hosts = proptest::sample::select(vec!["a.corp.example", "u.example"]);
    let kinds = proptest::sample::select(vec![A, A, AAAA, 15, CNAME, HTTPS, 255]);
    let record = (
        kinds.clone(),
        proptest::collection::vec(any::<u8>(), 0..18),
        0..3u8,
    );
    let records = proptest::collection::vec(record, 0..5);
    let changes = proptest::collection::vec((any::<u16>(), any::<u8>()), 0..4);
    (hosts, kinds, records, changes).prop_map(|(host, kind, records, changes)| {
        let question = Question::new(host, kind).unwrap();
        let mut answer = question.bytes(3);
        (answer[2], answer[3], answer[7]) = (0x81, 0x80, records.len() as u8);
        for (kind, data, form) in records {
            let data = match (kind, form) {
                (CNAME, _) => vec![0xc0, 12 + form * 2],
                (A, 1..) => vec![10, 0, 0, form],
                _ => data,
            };
            answer.extend([
                0xc0,
                12,
                0,
                kind as u8,
                0,
                1,
                0,
                0,
                0,
                5,
                0,
                data.len() as u8,
            ]);
            answer.extend(data);
        }
        for (at, byte) in changes {
            let at = usize::from(at) % answer.len();
            answer[at] = byte;
        }
        let question = question.bytes(9);
        [vec![question.len() as u8], question, answer].concat()
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(20_000))]
    #[test]
    fn no_message_breaks_it_or_gets_an_address_out(bytes in input()) {
        fuzz(&bytes);
    }

    #[test]
    fn nor_do_random_bytes(bytes in proptest::collection::vec(any::<u8>(), 0..400)) {
        fuzz(&bytes);
    }
}
