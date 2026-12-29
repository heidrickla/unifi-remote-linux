//! The server's half of the encryption and signatures, from "Links", "Signatures" and "Decrypting"
//! in the specification.

use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};
use base64::{Engine, engine::general_purpose};
use flate2::{Compression, write::GzEncoder};
use hkdf::Hkdf;
use p256::{
    PublicKey, SecretKey,
    ecdsa::{Signature, VerifyingKey, signature::Verifier},
    elliptic_curve::sec1::ToSec1Point,
    pkcs8::DecodePublicKey,
};
use sha2::{Digest, Sha256};
use std::io::Write;

pub fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("random numbers");
    bytes
}

pub fn base64(bytes: &[u8]) -> String {
    general_purpose::STANDARD.encode(bytes)
}

pub fn from_base64(text: &str) -> Option<Vec<u8>> {
    general_purpose::STANDARD.decode(text).ok()
}

fn seal(key: &[u8; 32], text: &[u8]) -> Vec<u8> {
    let nonce: [u8; 12] = random();
    let cipher = Aes256Gcm::new_from_slice(key).expect("a 32 byte key");
    let sealed = cipher.encrypt(&Nonce::from(nonce), text).expect("encrypts");
    [nonce.as_slice(), &sealed].concat()
}

/// An id as consoles show it in public.
pub fn hash(id: &str) -> String {
    base64(&Sha256::digest(id.as_bytes()))
}

/// `t` and `tek` of a setup link.
pub fn link_value(link_id: &str, text: &str) -> String {
    let key: [u8; 32] = Sha256::digest(link_id.as_bytes()).into();
    base64(&seal(&key, text.as_bytes()))
}

/// What a user credential's shared secret should look like, to provoke the vendor's fault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shared {
    Any,
    /// The first byte is zero, and the key is made the vendor's wrong way: from the shorter secret.
    ZeroFirstShortened,
    /// The first byte is zero, and the key is made from all 32 bytes.
    ZeroFirst,
}

/// A user credential for the holder of a public key (SubjectPublicKeyInfo, base64).
pub fn user_credential(public_key: &str, text: &str, shared: Shared) -> Option<String> {
    let public = PublicKey::from_public_key_der(&from_base64(public_key)?).ok()?;
    let (own, secret) = loop {
        let Ok(own) = SecretKey::from_slice(&random::<32>()) else {
            continue;
        };
        let secret = p256::ecdh::diffie_hellman(own.to_nonzero_scalar(), public.as_affine());
        let secret = secret.raw_secret_bytes().to_vec();
        if shared == Shared::Any || secret[0] == 0 {
            break (own, secret);
        }
    };
    let secret = match shared {
        Shared::ZeroFirstShortened => &secret[1..],
        _ => &secret,
    };
    let mut key = [0; 32];
    Hkdf::<Sha256>::new(None, secret)
        .expand(&[], &mut key)
        .ok()?;
    let point = own.public_key().to_sec1_point(false);
    // The servers leave padding behind the JSON.
    let sealed = seal(&key, format!("{text}\r\n\0\0").as_bytes());
    Some(base64(&[point.as_bytes(), &sealed].concat()))
}

/// A global credential under the key that is in the user credential.
pub fn global_credential(aes_key: &[u8; 32], text: &str) -> String {
    let mut packed = GzEncoder::new(Vec::new(), Compression::default());
    packed.write_all(text.as_bytes()).expect("packs");
    base64(&seal(aes_key, &packed.finish().expect("packs")))
}

/// Whether a signature is good. Base64url with or without padding, since neither is known.
pub fn signed(public_key: &str, text: &str, signature: &str) -> bool {
    let check = || {
        let key = VerifyingKey::from_public_key_der(&from_base64(public_key)?).ok()?;
        let bare = signature.trim_end_matches('=');
        let der = general_purpose::URL_SAFE_NO_PAD.decode(bare).ok()?;
        let signature = Signature::from_der(&der).ok()?;
        key.verify(text.as_bytes(), &signature).ok()
    };
    check().is_some()
}
