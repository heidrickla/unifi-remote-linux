//! DNS messages: just enough to know what is asked, and to take addresses only from an answer that
//! leads to them. What comes in can be anything, from programs here and from servers that lie.

use std::{collections::BTreeSet, net::IpAddr};

pub const A: u16 = 1;
pub const AAAA: u16 = 28;
/// These carry addresses of their own, as hints.
pub const SVCB: u16 = 64;
pub const HTTPS: u16 = 65;
pub const ANY: u16 = 255;
const CNAME: u16 = 5;
const INTERNET: u16 = 1;

pub const GOOD: u8 = 0;
pub const FAILED: u8 = 2;
pub const NOT_DONE: u8 = 4;

/// An answer without a size agreed on may be this long over UDP.
pub const SHORT: usize = 512;
const HEADER: usize = 12;
/// Enough for every name behind one address, and few enough to keep.
const ADDRESSES: usize = 64;
const LINKS: usize = 16;
const DAY: u32 = 86_400;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub id: u16,
    /// In lower case; what is not a letter, digit, `-` or `_` is written as a number, so that no
    /// label can look like two.
    pub name: String,
    pub kind: u16,
    /// Name, kind and class as they came.
    wire: Vec<u8>,
}

fn word(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(*bytes.get(at..)?.first_chunk()?))
}

/// Reads the name at a place and gives the place behind it. Pointers only lead backwards, so this
/// ends.
fn name(bytes: &[u8], start: usize) -> Option<(String, usize)> {
    let (mut out, mut at, mut length) = (String::new(), start, 0);
    let mut end = None;
    let mut before = start;
    loop {
        let first = *bytes.get(at)?;
        match first {
            0 => return Some((out, end.unwrap_or(at + 1))),
            1..64 => {
                let label = bytes.get(at + 1..at + 1 + usize::from(first))?;
                length += label.len() + 1;
                if length > 254 {
                    return None;
                }
                if !out.is_empty() {
                    out.push('.');
                }
                for byte in label {
                    match byte {
                        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' => {
                            out.push(byte.to_ascii_lowercase().into());
                        }
                        other => out.push_str(&format!("\\{other:03}")),
                    }
                }
                at += 1 + label.len();
            }
            0xc0.. => {
                let to = usize::from(word(bytes, at)? & 0x3fff);
                if to >= before {
                    return None;
                }
                end.get_or_insert(at + 2);
                before = to;
                at = to;
            }
            _ => return None,
        }
    }
}

impl Question {
    /// `None` when it is not one question about the internet.
    pub fn read(bytes: &[u8]) -> Option<Self> {
        // An answer, or another operation than a lookup.
        if bytes.get(2)? & 0xf8 != 0 || word(bytes, 4)? != 1 {
            return None;
        }
        let (name, end) = name(bytes, HEADER)?;
        let wire = bytes.get(HEADER..end + 4)?.to_vec();
        (word(bytes, end + 2)? == INTERNET).then_some(Self {
            id: word(bytes, 0)?,
            name,
            kind: word(bytes, end)?,
            wire,
        })
    }

    /// A question of our own. `None` when a server made up a name that cannot be asked for.
    pub fn new(host: &str, kind: u16) -> Option<Self> {
        let mut wire = Vec::new();
        for label in host.split('.') {
            let length = u8::try_from(label.len())
                .ok()
                .filter(|n| (1..64).contains(n))?;
            wire.push(length);
            wire.extend(label.bytes());
        }
        wire.push(0);
        wire.extend(kind.to_be_bytes());
        wire.extend(INTERNET.to_be_bytes());
        (!host.contains('\\') && wire.len() <= 259).then(|| Self {
            id: 0,
            name: host.to_owned(),
            kind,
            wire,
        })
    }

    /// To send to a server, which is asked to follow aliases itself.
    pub fn bytes(&self, id: u16) -> Vec<u8> {
        self.message(id, [1, 0], 0)
    }

    fn message(&self, id: u16, flags: [u8; 2], answers: u16) -> Vec<u8> {
        let mut out = id.to_be_bytes().to_vec();
        out.extend(flags);
        out.extend([0, 1]);
        out.extend(answers.to_be_bytes());
        out.extend([0; 4]);
        out.extend(&self.wire);
        out
    }

    /// An answer without records.
    pub fn empty(&self, code: u8) -> Vec<u8> {
        self.message(self.id, [0x81, 0x80 | code & 15], 0)
    }

    /// An answer with addresses, which stand for the whole chain of aliases that led to them.
    pub fn addresses(&self, found: &Found) -> Vec<u8> {
        let mut data = Vec::new();
        let mut count = 0;
        for ip in &found.addresses {
            let IpAddr::V4(ip) = ip else { continue };
            // A pointer to the question's name.
            data.extend([0xc0, 12]);
            data.extend(A.to_be_bytes());
            data.extend(INTERNET.to_be_bytes());
            data.extend(found.ttl.to_be_bytes());
            data.extend([0, 4]);
            data.extend(ip.octets());
            count += 1;
        }
        let mut out = self.message(self.id, [0x81, 0x80], count);
        out.extend(data);
        out
    }

    /// The same answer, if it fits into this size; else the word to ask again over TCP.
    pub fn cut(&self, answer: Vec<u8>, size: usize) -> Vec<u8> {
        if answer.len() <= size {
            answer
        } else {
            self.message(self.id, [0x83, 0x80], 0)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Record {
    name: String,
    kind: u16,
    ttl: u32,
    address: Option<IpAddr>,
    alias: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub code: u8,
    /// Ask again over TCP.
    pub cut: bool,
    records: Vec<Record>,
    /// Where the answers end and the parts begin that nobody asked for.
    end: usize,
}

/// Where a chain of aliases leads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub addresses: Vec<IpAddr>,
    /// Seconds.
    pub ttl: u32,
    /// The last name, which has to be asked for when there are no addresses.
    pub last: String,
}

impl Answer {
    /// `None` when it does not belong to this question, or is broken.
    pub fn read(bytes: &[u8], id: u16, question: &Question) -> Option<Self> {
        let flags = *bytes.get(2)?;
        if word(bytes, 0)? != id || flags & 0xf8 != 0x80 || word(bytes, 4)? != 1 {
            return None;
        }
        let mut at = HEADER + question.wire.len();
        let asked = bytes.get(HEADER..at)?;
        if !asked.eq_ignore_ascii_case(&question.wire) {
            return None;
        }
        let mut answer = Self {
            code: bytes.get(3)? & 15,
            cut: flags & 2 != 0,
            records: Vec::new(),
            end: at,
        };
        // Nothing behind a cut has to be whole.
        for _ in 0..if answer.cut { 0 } else { word(bytes, 6)? } {
            let (owner, start) = name(bytes, at)?;
            let (kind, class) = (word(bytes, start)?, word(bytes, start + 2)?);
            let ttl = u32::from_be_bytes(*bytes.get(start + 4..)?.first_chunk()?);
            let from = start + 10;
            at = from + usize::from(word(bytes, start + 8)?);
            let data = bytes.get(from..at)?;
            if class != INTERNET {
                continue;
            }
            let address = match kind {
                A => Some(<[u8; 4]>::try_from(data).ok()?.into()),
                AAAA => Some(<[u8; 16]>::try_from(data).ok()?.into()),
                _ => None,
            };
            let alias = match kind {
                CNAME => Some(name(bytes, from).filter(|(_, end)| *end == at)?.0),
                _ => None,
            };
            answer.records.push(Record {
                name: owner,
                kind,
                // The highest bit set means zero.
                ttl: if ttl > i32::MAX as u32 {
                    0
                } else {
                    ttl.min(DAY)
                },
                address,
                alias,
            });
        }
        answer.end = at;
        Some(answer)
    }

    /// Follows the aliases from this name. Records that the chain does not lead to do not count,
    /// whatever the server put into its answer. `None` for a chain without an end.
    pub fn follow(&self, host: &str) -> Option<Found> {
        let mut found = Found {
            addresses: Vec::new(),
            ttl: DAY,
            last: host.to_owned(),
        };
        let mut passed = BTreeSet::new();
        loop {
            if !passed.insert(found.last.clone()) || passed.len() > LINKS {
                return None;
            }
            let mut own = self.records.iter().filter(|r| r.name == found.last);
            let Some(link) = own.find(|record| record.alias.is_some()) else {
                break;
            };
            found.ttl = found.ttl.min(link.ttl);
            found.last = link.alias.clone()?;
        }
        for record in self.records.iter().filter(|r| r.name == found.last) {
            let Some(address) = record.address else {
                continue;
            };
            if found.addresses.len() < ADDRESSES && !found.addresses.contains(&address) {
                found.addresses.push(address);
                found.ttl = found.ttl.min(record.ttl);
            }
        }
        Some(found)
    }

    /// Whether there are addresses in it, plain or as hints.
    pub fn has_addresses(&self) -> bool {
        let kinds = [A, AAAA, SVCB, HTTPS];
        self.records.iter().any(|r| kinds.contains(&r.kind))
    }

    /// The answer itself, without what a server adds to it, such as the addresses of the names in
    /// it. `bytes` is what it was read from.
    pub fn alone(&self, bytes: &[u8], question: &Question) -> Vec<u8> {
        let mut out = bytes.get(..self.end).unwrap_or(bytes).to_vec();
        let id = question.id.to_be_bytes();
        for (place, byte) in id.into_iter().enumerate() {
            out[place] = byte;
        }
        // No signature was checked here, and the last two counts are of what was cut off.
        out[3] &= !0x20;
        out[8..HEADER].fill(0);
        out
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// An answer with these records: name, kind, seconds, data.
    pub fn reply(question: &Question, id: u16, records: &[(&str, u16, u32, Vec<u8>)]) -> Vec<u8> {
        let count = u16::try_from(records.len()).unwrap();
        let mut out = question.message(id, [0x81, 0x80], count);
        for (owner, kind, ttl, data) in records {
            out.extend(wire(owner));
            out.extend(kind.to_be_bytes());
            out.extend([0, 1]);
            out.extend(ttl.to_be_bytes());
            out.extend(u16::try_from(data.len()).unwrap().to_be_bytes());
            out.extend(data);
        }
        out
    }

    pub fn wire(host: &str) -> Vec<u8> {
        let mut wire = Question::new(host, A).unwrap().wire;
        wire.truncate(wire.len() - 4);
        wire
    }

    fn ask(host: &str) -> Question {
        Question::read(&Question::new(host, A).unwrap().bytes(7)).unwrap()
    }

    fn read(question: &Question, records: &[(&str, u16, u32, Vec<u8>)]) -> Answer {
        Answer::read(&reply(question, 7, records), 7, question).unwrap()
    }

    #[test]
    fn a_chain_is_followed_and_nothing_beside_it() {
        let q = ask("Wiki.Corp.example");
        assert_eq!((q.name.as_str(), q.kind, q.id), ("wiki.corp.example", A, 7));
        let answer = read(
            &q,
            &[
                ("other.example", A, 60, vec![203, 0, 113, 66]),
                ("b.example", A, 9, vec![10, 20, 0, 10]),
                ("wiki.corp.example", CNAME, 30, wire("a.example")),
                ("a.example", CNAME, 300, wire("b.example")),
            ],
        );
        let found = answer.follow(&q.name).unwrap();
        assert_eq!(found.addresses, ["10.20.0.10".parse::<IpAddr>().unwrap()]);
        assert_eq!((found.ttl, found.last.as_str()), (9, "b.example"));
        let back = q.addresses(&found);
        let again = Answer::read(&back, 7, &q).unwrap().follow(&q.name).unwrap();
        assert_eq!((again.addresses, again.ttl), (found.addresses, 9));
    }

    #[test]
    fn a_circle_of_aliases_ends() {
        let q = ask("a.example");
        let circle = read(
            &q,
            &[
                ("a.example", CNAME, 30, wire("b.example")),
                ("b.example", CNAME, 30, wire("a.example")),
            ],
        );
        assert_eq!(circle.follow("a.example"), None);
        // The name points at itself.
        let mut loops = q.bytes(7);
        loops[12] = 0xc0;
        loops[13] = 12;
        assert_eq!(Question::read(&loops), None);
    }

    #[test]
    fn only_the_answer_to_this_question_counts() {
        let q = ask("a.example");
        let good = reply(&q, 7, &[("a.example", A, 60, vec![10, 0, 0, 1])]);
        assert!(Answer::read(&good, 7, &q).is_some());
        assert_eq!(Answer::read(&good, 8, &q), None, "another id");
        assert_eq!(Answer::read(&good, 7, &ask("b.example")), None);
        assert_eq!(Answer::read(&q.bytes(7), 7, &q), None, "a question");
        for length in 0..good.len() {
            assert_eq!(Answer::read(&good[..length], 7, &q), None, "{length}");
        }
        let torn = reply(&q, 7, &[("a.example", A, 60, vec![10, 0, 0])]);
        assert_eq!(Answer::read(&torn, 7, &q), None);
    }

    #[test]
    fn a_label_cannot_look_like_two() {
        let mut bytes = ask("aXcorp.example").bytes(7);
        bytes[14] = b'.';
        assert_eq!(Question::read(&bytes).unwrap().name, "a\\046corp.example");
        assert_eq!(Question::new("a\\046corp.example", A), None);
        assert_eq!(Question::new("a..b", A), None);
    }

    #[test]
    fn what_a_server_adds_is_cut_off() {
        let q = Question::read(&Question::new("corp.example", 15).unwrap().bytes(9)).unwrap();
        let mail = [vec![0, 10], wire("mail.corp.example")].concat();
        let mut bytes = reply(&q, 7, &[("corp.example", 15, 60, mail)]);
        let whole = bytes.len();
        bytes[11] = 1;
        bytes.extend(
            [
                wire("mail.corp.example"),
                vec![0, 1, 0, 1, 0, 0, 0, 9, 0, 4],
            ]
            .concat(),
        );
        bytes.extend([10, 0, 0, 1]);
        let answer = Answer::read(&bytes, 7, &q).unwrap();
        assert!(!answer.has_addresses());
        let alone = answer.alone(&bytes, &q);
        assert_eq!((alone.len(), alone[1], alone[11]), (whole, 9, 0));
    }

    #[test]
    fn a_long_answer_asks_for_tcp() {
        let q = ask("a.example");
        let addresses = (1..60).map(|n| IpAddr::from([10, 0, 0, n])).collect();
        let last = String::new();
        let ttl = 1;
        let long = q.addresses(&Found {
            addresses,
            ttl,
            last,
        });
        assert!(long.len() > SHORT);
        assert_eq!(q.cut(long.clone(), usize::MAX), long);
        let short = q.cut(long, SHORT);
        assert!(Answer::read(&short, 7, &q).unwrap().cut);
    }
}
