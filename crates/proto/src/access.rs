//! The connection password: its written form, the keys made from it, and the proof each side adds
//! to its session description.

use crate::{Malformed, Operation, malformed, relay::SessionId};
use aws_lc_rs::{digest, hkdf, hmac, pbkdf2, rand};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use std::{fmt, num::NonZeroU32};
use unicode_normalization::UnicodeNormalization;

const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const SYMBOLS: usize = 28;
const SALT: &[u8] = b"unifi-rd-access-v1";
const CHECK: &[u8] = b"unifi-rd-access-v1/check";
const ATTRIBUTE: &str = "a=x-ui-access:";

/// Followed by the device id, so a password makes another key on each computer.
const PASSWORD_SALT: &str = "unifi-rd-access-v2/";
const PASSWORD_ROUNDS: NonZeroU32 = NonZeroU32::new(600_000).unwrap();

/// What a person typed as a connection password.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Typed {
    /// The written form of a key.
    Key(AccessKey),
    /// A password. It becomes a key once this computer's device id is known.
    Password(Password),
}

/// A password that keeps to the rules of UniFi's own apps.
#[derive(Clone, PartialEq, Eq)]
pub struct Password(String);

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password")
    }
}

impl Typed {
    pub fn read(typed: &str) -> Result<Self, Malformed> {
        let typed = typed.trim_end_matches(['\r', '\n']);
        let symbols: Option<Vec<u8>> = typed
            .trim()
            .chars()
            .filter(|c| !matches!(c, ' ' | '-'))
            .map(symbol)
            .collect();
        if let Some(symbols) = symbols.filter(|s| s.len() == SYMBOLS) {
            return AccessKey::from_symbols(&symbols).map(Self::Key);
        }
        let password: String = typed.nfc().collect();
        let has = |kind: fn(char) -> bool| password.chars().any(kind);
        let good = (12..=64).contains(&password.chars().count())
            && has(char::is_uppercase)
            && has(char::is_lowercase)
            && has(|c| c.is_ascii_digit())
            && has(|c| !c.is_alphanumeric() && !c.is_whitespace());
        if !good {
            return Err(malformed(
                "a connection password has 12 to 64 characters, with an upper case letter, a lower case letter, a digit and a symbol",
            ));
        }
        Ok(Self::Password(Password(password)))
    }
}

impl Password {
    /// The key that Site Manager makes from the same password for this computer.
    pub fn key(&self, device: &str) -> AccessKey {
        let salt = format!("{PASSWORD_SALT}{device}");
        let mut key = [0; 16];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            PASSWORD_ROUNDS,
            salt.as_bytes(),
            self.0.as_bytes(),
            &mut key,
        );
        AccessKey(key)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct AccessKey([u8; 16]);

impl fmt::Debug for AccessKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AccessKey")
    }
}

impl AccessKey {
    pub fn generate() -> Result<Self, Malformed> {
        random().map(Self)
    }

    /// Reads the written form.
    pub fn read(text: &str) -> Result<Self, Malformed> {
        match Typed::read(text)? {
            Typed::Key(key) => Ok(key),
            Typed::Password(_) => Err(malformed("not an access key")),
        }
    }

    /// Two zero bits, the 128 bits of the key, ten bits to catch a typing error.
    fn from_symbols(symbols: &[u8]) -> Result<Self, Malformed> {
        let bits = symbols
            .iter()
            .take(26)
            .try_fold(0u128, |bits, s| {
                (bits >> 123 == 0).then_some(bits << 5 | u128::from(*s))
            })
            .ok_or_else(|| malformed("not an access key"))?;
        let key = Self(bits.to_be_bytes());
        if symbols[26..] != key.check() {
            return Err(malformed("the access key has a typing error"));
        }
        Ok(key)
    }

    /// The written form: 28 characters in groups of four.
    pub fn text(&self) -> String {
        let bits = u128::from_be_bytes(self.0);
        let symbols = (0..26)
            .rev()
            .map(|i| (bits >> (5 * i)) as u8 & 31)
            .chain(self.check());
        let mut text = String::new();
        for (i, symbol) in symbols.enumerate() {
            if i > 0 && i % 4 == 0 {
                text.push('-');
            }
            text.push(ALPHABET[usize::from(symbol)].into());
        }
        text
    }

    fn check(&self) -> [u8; 2] {
        let mut hashed = digest::Context::new(&digest::SHA256);
        hashed.update(CHECK);
        hashed.update(&self.0);
        let hash = hashed.finish();
        let hash = hash.as_ref();
        [hash[0] >> 3, (hash[0] & 7) << 2 | hash[1] >> 6]
    }

    fn expand<const N: usize>(&self, info: &[&[u8]]) -> Result<[u8; N], Malformed> {
        struct Length(usize);
        impl hkdf::KeyType for Length {
            fn len(&self) -> usize {
                self.0
            }
        }
        let mut out = [0; N];
        hkdf::Salt::new(hkdf::HKDF_SHA256, SALT)
            .extract(&self.0)
            .expand(info, Length(N))
            .and_then(|okm| okm.fill(&mut out))
            .map_err(|_| malformed("key derivation"))?;
        Ok(out)
    }

    fn id(&self) -> Result<[u8; 8], Malformed> {
        self.expand(&[b"key-id"])
    }

    fn mac_key(&self, device: &str) -> Result<hmac::Key, Malformed> {
        let key: [u8; 32] = self.expand(&[b"device/", device.as_bytes()])?;
        Ok(hmac::Key::new(hmac::HMAC_SHA256, &key))
    }
}

fn symbol(c: char) -> Option<u8> {
    let c = match c.to_ascii_uppercase() {
        'O' => '0',
        'I' | 'L' => '1',
        c => c,
    };
    ALPHABET
        .iter()
        .position(|a| char::from(*a) == c)
        .map(|at| at as u8)
}

fn random<const N: usize>() -> Result<[u8; N], Malformed> {
    let mut bytes = [0; N];
    rand::fill(&mut bytes).map_err(|_| malformed("no random numbers"))?;
    Ok(bytes)
}

/// What both proofs of a session cover.
#[derive(Clone, Copy)]
pub struct Terms<'a> {
    pub key: &'a AccessKey,
    pub session: &'a SessionId,
    pub device: &'a str,
    pub operations: &'a [Operation],
}

/// The agent's side of the exchange, kept to check the answer against.
pub struct Offered {
    fingerprint: String,
    nonce: [u8; 16],
}

impl Terms<'_> {
    /// The offer with the agent's proof in it.
    pub fn sign_offer(&self, sdp: &str) -> Result<(String, Offered), Malformed> {
        let offered = Offered {
            fingerprint: fingerprint(sdp)?,
            nonce: random()?,
        };
        let id = self.key.id()?;
        let mac = hmac::sign(
            &self.key.mac_key(self.device)?,
            &self.covered("offer", &id, &[&offered.fingerprint], &[&offered.nonce]),
        );
        let line = format!(
            "{ATTRIBUTE}1 {} {} {}\r\n",
            URL_SAFE_NO_PAD.encode(id),
            URL_SAFE_NO_PAD.encode(offered.nonce),
            URL_SAFE_NO_PAD.encode(mac)
        );
        let media = sdp
            .find("\nm=")
            .ok_or_else(|| malformed("an offer without media"))?
            + 1;
        Ok((format!("{}{line}{}", &sdp[..media], &sdp[media..]), offered))
    }

    /// Whether the answer proves that the viewer has the key.
    pub fn check_answer(&self, offered: &Offered, sdp: &str) -> Result<(), Malformed> {
        let mut lines = sdp.lines().filter_map(|line| line.strip_prefix(ATTRIBUTE));
        let (Some(line), None) = (lines.next(), lines.next()) else {
            return Err(malformed("not one proof in the answer"));
        };
        let parts: Vec<&str> = line.trim_end().split(' ').collect();
        let ["1", id, nonce, mac] = parts[..] else {
            return Err(malformed("the proof's form"));
        };
        let id: [u8; 8] = decode(id)?;
        let nonce: [u8; 16] = decode(nonce)?;
        let mac: [u8; 32] = decode(mac)?;
        if id != self.key.id()? {
            return Err(malformed("another access key"));
        }
        let covered = self.covered(
            "answer",
            &id,
            &[&offered.fingerprint, &fingerprint(sdp)?],
            &[&offered.nonce, &nonce],
        );
        hmac::verify(&self.key.mac_key(self.device)?, &covered, &mac)
            .map_err(|_| malformed("a wrong proof"))
    }

    fn covered(
        &self,
        side: &str,
        id: &[u8; 8],
        fingerprints: &[&str],
        nonces: &[&[u8; 16]],
    ) -> Vec<u8> {
        let mut operations: Vec<&str> = self.operations.iter().map(|o| o.name()).collect();
        operations.sort_unstable();
        let operations = operations.join(",");
        let mut fields: Vec<&[u8]> = vec![
            b"unifi-rd-access",
            b"1",
            side.as_bytes(),
            self.session.as_str().as_bytes(),
            self.device.as_bytes(),
            id,
            operations.as_bytes(),
        ];
        fields.extend(fingerprints.iter().map(|f| f.as_bytes()));
        fields.extend(nonces.iter().map(|n| n.as_slice()));
        let mut covered = Vec::new();
        for field in fields {
            covered.extend_from_slice(&(field.len() as u32).to_be_bytes());
            covered.extend_from_slice(field);
        }
        covered
    }
}

/// The description without any proof, as the WebRTC library should see it.
pub fn without_proof(sdp: &str) -> String {
    sdp.split_inclusive('\n')
        .filter(|line| !line.starts_with(ATTRIBUTE))
        .collect()
}

fn decode<const N: usize>(text: &str) -> Result<[u8; N], Malformed> {
    URL_SAFE_NO_PAD
        .decode(text)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| malformed("the proof's form"))
}

/// The one DTLS fingerprint of a description: `sha-256 AB:CD:...`.
fn fingerprint(sdp: &str) -> Result<String, Malformed> {
    let mut all = sdp
        .lines()
        .filter_map(|line| line.strip_prefix("a=fingerprint:"))
        .map(|text| {
            let (algorithm, hex) = text.trim_end().split_once(' ')?;
            let algorithm = algorithm.to_ascii_lowercase();
            let bytes = match algorithm.as_str() {
                "sha-256" => 32,
                "sha-384" => 48,
                "sha-512" => 64,
                _ => return None,
            };
            let good = hex.split(':').count() == bytes
                && hex
                    .split(':')
                    .all(|b| b.len() == 2 && b.bytes().all(|c| c.is_ascii_hexdigit()));
            good.then(|| format!("{algorithm} {}", hex.to_ascii_uppercase()))
        });
    let bad = || malformed("the description's fingerprint");
    let first = all.next().flatten().ok_or_else(bad)?;
    if all.all(|other| other.as_ref() == Some(&first)) {
        Ok(first)
    } else {
        Err(bad())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: AccessKey = AccessKey([
        0xf0, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa, 0xfb, 0xfc, 0xfd, 0xfe,
        0xff,
    ]);
    // Worked outside this program: two zero bits, the key, and the first ten bits of the check
    // hash (9b e9 ...), five at a time.
    const TEXT: &str = "7GY7-SF7X-7NYV-VZHY-FTZF-YFVZ-QZKF";
    const PASSWORD_KEY: u128 = 0xb4e0_88c6_e392_69f1_ea5a_5a9d_3057_74cb;
    const DEVICE: &str = "aa:bb:cc:dd:ee:ff";

    fn sdp(byte: &str) -> String {
        let hex = vec![byte; 32].join(":");
        format!("v=0\r\na=fingerprint:SHA-256 {hex}\r\nm=video 9\r\na=mid:video\r\n")
    }

    fn with_line(sdp: &str, line: &str) -> String {
        sdp.replacen("m=", &format!("{line}\r\nm="), 1)
    }

    #[test]
    fn the_written_form_is_the_one_worked_by_hand() {
        assert_eq!(KEY.text(), TEXT);
        assert_eq!(AccessKey::read(TEXT).unwrap(), KEY);
        let sloppy = TEXT.to_lowercase().replace('-', " ");
        assert_eq!(AccessKey::read(&sloppy).unwrap(), KEY);

        let zero = AccessKey([0; 16]);
        assert!(zero.text().starts_with("0000-0000-0000-0000-0000-0000-00"));
        let sloppy = zero.text().replacen("000", "oO0", 1);
        assert_eq!(AccessKey::read(&sloppy).unwrap(), zero);
        let ones = AccessKey([
            0x08, 0x42, 0x10, 0x84, 0x21, 0x08, 0x42, 0x10, 0x84, 0x21, 0x08, 0x42, 0x10, 0x84,
            0x21, 0x08,
        ]);
        let sloppy = ones.text().replacen('1', "I", 1).replacen('1', "l", 1);
        assert_eq!(AccessKey::read(&sloppy).unwrap(), ones);
    }

    #[test]
    fn a_typing_error_is_caught_and_not_taken_for_a_password() {
        let wrong = TEXT.replacen("SF7X", "SF7Y", 1);
        assert!(AccessKey::read(&wrong).is_err());
        // The two leading bits are zero, so the first symbol is at most 7.
        let wrong = TEXT.replacen('7', "8", 1);
        assert!(AccessKey::read(&wrong).is_err());
    }

    #[test]
    fn a_typed_password_makes_the_key_of_another_implementation() {
        let made = |typed: &str| match Typed::read(typed).unwrap() {
            Typed::Password(password) => password.key(DEVICE),
            Typed::Key(_) => panic!("not a key"),
        };
        // PBKDF2 of Python's hashlib over the composed form.
        let expected = AccessKey(PASSWORD_KEY.to_be_bytes());
        assert_eq!(made("Grüße an 42 Bären!"), expected);
        assert_eq!(made("Gru\u{308}ße an 42 Ba\u{308}ren!\n"), expected);
    }

    #[test]
    fn passwords_keep_to_the_rules() {
        for bad in [
            "Short 1!",
            "no upper case 1!",
            "NO LOWER CASE 1!",
            "No digit in here!",
            "No symbol in here 1",
            &format!("Aa1!{}", "x".repeat(61)),
        ] {
            assert!(Typed::read(bad).is_err(), "{bad}");
        }
        assert!(Typed::read(&format!("Aa1!{}", "x".repeat(60))).is_ok());
    }

    #[test]
    fn every_key_reads_back() {
        for _ in 0..200 {
            let key = AccessKey::generate().unwrap();
            assert_eq!(AccessKey::read(&key.text()).unwrap(), key);
        }
    }

    #[test]
    fn derived_keys_match_another_implementation() {
        assert_eq!(KEY.id().unwrap(), 0xe474_ae94_219f_a729_u64.to_be_bytes());
        let key: [u8; 32] = KEY.expand(&[b"device/", DEVICE.as_bytes()]).unwrap();
        assert_eq!(key[..4], [0x22, 0x1e, 0x95, 0x39]);
    }

    /// The answer's proof was made elsewhere, from fields laid out by hand.
    #[test]
    fn an_answer_is_accepted_only_with_the_right_proof() {
        const LINE: &str = "a=x-ui-access:1 5HSulCGfpyk IiIiIiIiIiIiIiIiIiIiIg Pl5PLuFQewMBLMwv009VqUuI55Gm1xXhy3jn9AzXaoI";
        let session = SessionId::try_from("ses_1".to_owned()).unwrap();
        let terms = Terms {
            key: &KEY,
            session: &session,
            device: DEVICE,
            operations: &[Operation::View, Operation::Control],
        };
        let offered = Offered {
            fingerprint: fingerprint(&sdp("ab")).unwrap(),
            nonce: [0x11; 16],
        };
        let answer = with_line(&sdp("0c"), LINE);
        terms.check_answer(&offered, &answer).unwrap();
        assert_eq!(without_proof(&answer), sdp("0c"));

        let refused = |answer: &str| terms.check_answer(&offered, answer).is_err();
        assert!(refused(&sdp("0c")), "no line");
        assert!(refused(&with_line(&answer, LINE)), "two lines");
        assert!(refused(&with_line(&sdp("0d"), LINE)), "another certificate");
        assert!(refused(&answer.replace("5HSu", "5HSv")), "another key id");
        assert!(refused(&answer.replace("Pl5P", "Pl5Q")), "a wrong MAC");
        assert!(refused(&answer.replace("IiIi", "IiIj")), "another nonce");
        for changed in [
            Terms {
                device: "aa:bb:cc:dd:ee:fe",
                ..terms
            },
            Terms {
                operations: &[Operation::View],
                ..terms
            },
            Terms {
                key: &AccessKey([1; 16]),
                ..terms
            },
        ] {
            assert!(changed.check_answer(&offered, &answer).is_err());
        }
    }

    #[test]
    fn the_offer_carries_its_proof_before_the_media() {
        let session = SessionId::try_from("ses_1".to_owned()).unwrap();
        let terms = Terms {
            key: &KEY,
            session: &session,
            device: DEVICE,
            operations: &[Operation::View],
        };
        let (offer, offered) = terms.sign_offer(&sdp("ab")).unwrap();
        assert_eq!(without_proof(&offer), sdp("ab"));
        let before = offer.lines().take_while(|l| !l.starts_with("m=")).last();
        assert!(before.unwrap().starts_with("a=x-ui-access:1 5HSulCGfpyk "));
        // An offer sent back is not an answer.
        assert!(terms.check_answer(&offered, &offer).is_err());
    }

    #[test]
    fn fingerprints_must_agree() {
        let one = sdp("ab");
        assert!(fingerprint(&format!("{one}{one}")).is_ok());
        assert!(fingerprint(&format!("{one}{}", sdp("ac"))).is_err());
        assert!(fingerprint("v=0\r\n").is_err());
        assert!(fingerprint(&one.replace("SHA-256", "sha-1")).is_err());
        assert!(fingerprint(&one.replacen("ab:", "", 1)).is_err());
    }
}
