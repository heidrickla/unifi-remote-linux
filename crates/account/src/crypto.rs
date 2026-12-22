//! Keys, signatures and the three kinds of sealed values the servers send.

use crate::{
    error::{Error, Result},
    secret::Secret,
};
use aws_lc_rs::{
    aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey},
    agreement::{self, ECDH_P256, UnparsedPublicKey},
    digest::{SHA256, digest},
    encoding::{AsDer, PublicKeyX509Der},
    hkdf::{HKDF_SHA256, Salt},
    rand::{SecureRandom, SystemRandom},
    signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair},
};
use base64::{
    Engine,
    alphabet::{STANDARD, URL_SAFE},
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use std::{fmt, io::Read};
use zeroize::Zeroizing;

/// The most a credential may grow to when unpacked.
const MAX_UNPACKED: u64 = 16 * 1024 * 1024;
const POINT: usize = 65;
const TAG: usize = 16;

const PADDED: GeneralPurposeConfig =
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent);
const BASE64: GeneralPurpose = GeneralPurpose::new(&STANDARD, PADDED);
const BASE64_URL: GeneralPurpose = GeneralPurpose::new(&URL_SAFE, PADDED);

pub fn base64(text: &str) -> Option<Vec<u8>> {
    BASE64.decode(text.trim()).ok()
}

pub fn to_base64(bytes: &[u8]) -> String {
    BASE64.encode(bytes)
}

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    let mut out = [0; 32];
    out.copy_from_slice(digest(&SHA256, bytes).as_ref());
    out
}

pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Error::Internal("no random numbers"))?;
    Ok(bytes)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// AES-256-GCM over `nonce, ciphertext, tag`, as the servers and our own files lay it out.
pub struct SealKey(LessSafeKey);

impl SealKey {
    pub fn new(key: &[u8]) -> Result<Self> {
        let key = UnboundKey::new(&AES_256_GCM, key).map_err(|_| Error::Undecryptable)?;
        Ok(Self(LessSafeKey::new(key)))
    }

    pub fn open(&self, sealed: &[u8], context: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        let (nonce, rest) = sealed
            .split_first_chunk::<NONCE_LEN>()
            .ok_or(Error::Undecryptable)?;
        let mut text = Zeroizing::new(rest.to_vec());
        let nonce = Nonce::assume_unique_for_key(*nonce);
        let length = self
            .0
            .open_in_place(nonce, Aad::from(context), &mut text)
            .map_err(|_| Error::Undecryptable)?
            .len();
        text.truncate(length);
        Ok(text)
    }

    pub fn seal(&self, text: &[u8], context: &[u8]) -> Result<Vec<u8>> {
        let nonce: [u8; NONCE_LEN] = random()?;
        // Room for the tag, so that no copy of the text is left behind by growing.
        let mut body = Vec::with_capacity(text.len() + TAG);
        body.extend_from_slice(text);
        self.0
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(context),
                &mut body,
            )
            .map_err(|_| Error::Internal("cannot encrypt"))?;
        Ok([nonce.as_slice(), &body].concat())
    }
}

/// `t` and `tek` of a link: sealed under a hash of the link's own id.
pub fn open_link_value(sealed: &str, link_id: &Secret) -> Result<Secret> {
    let damaged = Error::Link("a sealed part of it is damaged");
    let sealed = base64(sealed).ok_or(damaged.clone())?;
    let key = SealKey::new(&sha256(link_id.expose().as_bytes()))?;
    let text = key.open(&sealed, &[]).map_err(|_| damaged.clone())?;
    let text = std::str::from_utf8(&text).map_err(|_| damaged.clone())?;
    let good = !text.is_empty() && text.bytes().all(|b| b.is_ascii_graphic());
    good.then(|| Secret::new(text)).ok_or(damaged)
}

/// A P-256 key pair that signs and decrypts.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeviceKey {
    /// PKCS #8, base64.
    pkcs8: Secret,
}

impl fmt::Debug for DeviceKey {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("<device key>")
    }
}

/// How a credential could not be opened. A shared secret that starts with a zero byte is where the
/// vendor's own code goes wrong, so new keys may help.
pub struct NotOpened {
    pub zero_first: bool,
}

impl DeviceKey {
    pub fn generate() -> Result<Self> {
        let document =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &SystemRandom::new())
                .map_err(|_| Error::Internal("cannot make a key"))?;
        Ok(Self {
            pkcs8: Secret::new(to_base64(document.as_ref())),
        })
    }

    fn document(&self) -> Result<Zeroizing<Vec<u8>>> {
        base64(self.pkcs8.expose())
            .map(Zeroizing::new)
            .ok_or(Error::Storage("a key in it is damaged"))
    }

    fn agreement(&self) -> Result<agreement::PrivateKey> {
        agreement::PrivateKey::from_private_key_der(&ECDH_P256, &self.document()?)
            .map_err(|_| Error::Storage("a key in it is damaged"))
    }

    /// SubjectPublicKeyInfo, DER in base64.
    pub fn public(&self) -> Result<String> {
        let public = self
            .agreement()?
            .compute_public_key()
            .map_err(|_| Error::Internal("cannot compute a public key"))?;
        let der: PublicKeyX509Der = public
            .as_der()
            .map_err(|_| Error::Internal("cannot write a public key"))?;
        Ok(to_base64(der.as_ref()))
    }

    /// ECDSA with SHA-256, DER in base64url. Whether the servers want the padding is not known.
    pub fn sign(&self, text: &str, padded: bool) -> Result<Secret> {
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &self.document()?)
            .map_err(|_| Error::Storage("a key in it is damaged"))?;
        let signature = pair
            .sign(&SystemRandom::new(), text.as_bytes())
            .map_err(|_| Error::Internal("cannot sign"))?;
        let mut text = BASE64_URL.encode(signature.as_ref());
        if !padded {
            text.truncate(text.trim_end_matches('=').len());
        }
        Ok(Secret::new(text))
    }

    /// Opens a user credential: `base64(point, nonce, ciphertext, tag)`.
    pub fn open(&self, sealed: &str) -> Result<Secret, NotOpened> {
        const PLAIN: NotOpened = NotOpened { zero_first: false };
        let sealed = base64(sealed).ok_or(PLAIN)?;
        let (point, sealed) = sealed.split_at_checked(POINT).ok_or(PLAIN)?;
        if point[0] != 4 {
            return Err(PLAIN);
        }
        let key = self.agreement().map_err(|_| PLAIN)?;
        let peer = UnparsedPublicKey::new(&ECDH_P256, point);
        agreement::agree(&key, peer, PLAIN, |shared| {
            let failed = NotOpened {
                zero_first: shared.first() == Some(&0),
            };
            let mut key = Zeroizing::new([0; 32]);
            let filled = Salt::new(HKDF_SHA256, &[])
                .extract(shared)
                .expand(&[], HKDF_SHA256)
                .and_then(|okm| okm.fill(key.as_mut_slice()));
            let text = filled
                .ok()
                .and_then(|()| SealKey::new(key.as_slice()).ok()?.open(sealed, &[]).ok())
                .and_then(|text| credential_text(&text));
            text.ok_or(failed)
        })
    }
}

/// Opens a global credential with the key from the user credential: AES-GCM, then gzip.
pub fn open_global(sealed: &str, aes_key: &Secret) -> Result<Secret> {
    let key = base64(aes_key.expose())
        .map(Zeroizing::new)
        .ok_or(Error::Undecryptable)?;
    let sealed = base64(sealed).ok_or(Error::Undecryptable)?;
    let packed = SealKey::new(&key)?.open(&sealed, &[])?;
    let mut text = Zeroizing::new(Vec::new());
    let mut unpacked = GzDecoder::new(packed.as_slice()).take(MAX_UNPACKED + 1);
    unpacked
        .read_to_end(&mut text)
        .map_err(|_| Error::Undecryptable)?;
    if text.len() as u64 > MAX_UNPACKED {
        return Err(Error::Undecryptable);
    }
    credential_text(&text).ok_or(Error::Undecryptable)
}

/// The JSON without the padding the servers leave at its end.
fn credential_text(text: &[u8]) -> Option<Secret> {
    let text = std::str::from_utf8(text).ok()?;
    Some(Secret::new(text.trim_end_matches(['\r', '\n', '\0'])))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;

    // Made with Python's `cryptography` from the specification; the key is for these tests only.
    const KEY: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgEREiIjMzRERVVWZmd3eIiJmZAACqqru7zMzd3e7uAAGhRANCAATDyIcASgk3k/1i74Lww0ZnxLLi65zBcXkjBX8v7nsPxdIPSgazJlsYW6KjgWWkViIpG8+nCFZfYseQ3okrctzA";
    const PUBLIC: &str = "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEw8iHAEoJN5P9Yu+C8MNGZ8Sy4uucwXF5IwV/L+57D8XSD0oGsyZbGFuio4FlpFYiKRvPpwhWX2LHkN6JK3LcwA==";
    const USER: &str = "BA3ibAcO7swbNDncTjasBxgbKeDWWrKpQUmf6pMYBstpScwplscxz2muRgxuJ9D2U4sBGNvHEG80AzO1mcgD1o0AAQIDBAUGBwgJCgtwE2g298UHZoPzhYNeGvFeZYp6gXG7xf/Q/dcdDDsOj6Qf";
    /// The shared secret of this one begins with a zero byte.
    const ZERO: &str = "BHapTROKa0GFi4IcYpg2MV/NKDku/2ygOKXrR4fhJ3xuqYX+YTQfJg5ssKG14R6HIIWZoAQPx4uqDp3dckuMURAAAQIDBAUGBwgJCgvDI9a/auZWgvauGxVEMxzvWS1pfknk7gh0+Q==";
    const GLOBAL: &str = "AAECAwQFBgcICQoLBwrhcB0J2Ul1TU7KyHYlNqp1msSRrTtgpJxJ7CTSbVmsAPzxl88xxVOj3+Wep7S1heJyivfRHg==";

    fn key() -> DeviceKey {
        DeviceKey {
            pkcs8: Secret::new(KEY),
        }
    }

    #[test]
    fn fixed_vectors_open() {
        assert_eq!(key().public().unwrap(), PUBLIC);
        let open = |sealed: &str| key().open(sealed).ok().map(|text| text.expose().to_owned());
        assert_eq!(open(USER).unwrap(), r#"{"aes_key":"x"}"#);
        assert_eq!(open(ZERO).unwrap(), r#"{"zero":1}"#);
        let aes_key = Secret::new(to_base64(&[7; 32]));
        let global = open_global(GLOBAL, &aes_key).unwrap();
        assert_eq!(global.expose(), r#"{"standard_id":"s"}"#);

        let mut changed = base64(ZERO).unwrap();
        *changed.last_mut().unwrap() ^= 1;
        let failed = key().open(&to_base64(&changed)).err().unwrap();
        assert!(failed.zero_first);
        let failed = key().open(&USER.replacen("BA3", "BA4", 1)).err().unwrap();
        assert!(!failed.zero_first, "a point that is not on the curve");
    }

    #[test]
    fn a_credential_that_unpacks_without_end_is_refused() {
        let sealed = |size: u64| {
            let mut packed = GzEncoder::new(Vec::new(), Compression::best());
            let mut spaces = std::io::repeat(b' ').take(size);
            std::io::copy(&mut spaces, &mut packed).unwrap();
            packed.flush().unwrap();
            let key = SealKey::new(&[7; 32]).unwrap();
            to_base64(&key.seal(&packed.finish().unwrap(), &[]).unwrap())
        };
        let aes_key = Secret::new(to_base64(&[7; 32]));
        assert!(open_global(&sealed(MAX_UNPACKED), &aes_key).is_ok());
        assert!(open_global(&sealed(MAX_UNPACKED + 1), &aes_key).is_err());
    }

    #[test]
    fn padding_is_left_to_the_setting() {
        for _ in 0..8 {
            let bare = key().sign("text", false).unwrap();
            let padded = key().sign("text", true).unwrap();
            assert!(!bare.expose().contains(['=', '+', '/']));
            assert_eq!(padded.expose().len() % 4, 0);
        }
    }
}
