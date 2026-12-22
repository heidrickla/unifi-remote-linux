//! What a certificate has to be before anyone is asked about it.

use account::{InspectionCa, Kind};
use aws_lc_rs::digest::{SHA1_FOR_LEGACY_USE_ONLY, SHA256, digest};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Serialize;
use std::fmt;
use x509_cert::{
    Certificate,
    der::{Decode, Encode},
    ext::pkix::{BasicConstraints, KeyUsage},
};

/// The most a certificate may take in base64.
const MAX_TEXT: usize = 32768;
const MAX_SUBJECT: usize = 512;
const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
const END: &str = "-----END CERTIFICATE-----";

/// Why a certificate on offer is not taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unfit {
    TooLong,
    /// Not base64, or not one whole certificate and nothing else.
    Form,
    NoFingerprint,
    /// The fingerprint beside it is another certificate's.
    OtherFingerprint,
    /// It may not sign other certificates, so it is of no use here.
    NoAuthority,
}

impl std::error::Error for Unfit {}

impl fmt::Display for Unfit {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Self::TooLong => "The workspace's certificate is too long.",
            Self::Form => "The workspace's certificate cannot be read.",
            Self::NoFingerprint => "The workspace's certificate came without its fingerprint.",
            Self::OtherFingerprint => "The workspace's certificate does not match its fingerprint.",
            Self::NoAuthority => "The workspace's certificate is not one of an authority.",
        })
    }
}

/// A certificate that passed every check. There is no other way to get one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Authority {
    /// Whose it is; empty when it was read from the trust store.
    pub site: String,
    pub subject: String,
    pub not_before: String,
    pub not_after: String,
    /// In hexadecimal, lower case.
    pub sha1: String,
    pub sha256: String,
    #[serde(skip)]
    der: Vec<u8>,
}

/// What a workspace offers now, checked, or `None` while that is unknown: then install nothing and
/// remove nothing.
pub fn offers(
    kind: Kind,
    offered: Option<&[InspectionCa]>,
) -> Option<Vec<Result<Authority, Unfit>>> {
    let check = |ca| Authority::check(kind, ca);
    offered.map(|offered| offered.iter().map(check).collect())
}

impl Authority {
    pub fn check(kind: Kind, offer: &InspectionCa) -> Result<Self, Unfit> {
        if offer.certificate.len() > MAX_TEXT {
            return Err(Unfit::TooLong);
        }
        let der = STANDARD.decode(&offer.certificate);
        let found = Self::read(der.map_err(|_| Unfit::Form)?, plain(&offer.site_name, 128))?;
        let stated = offer.fingerprint.to_ascii_lowercase();
        let own = match kind {
            Kind::Organization => format!("sha256:{}", found.sha256),
            Kind::Console => found.sha1.clone(),
        };
        match (kind, stated.as_str()) {
            (Kind::Organization, "") => Err(Unfit::NoFingerprint),
            // A single console may leave it out.
            (Kind::Console, "") => Ok(found),
            (Kind::Console, stated) if stated.replace(':', "") == own => Ok(found),
            (Kind::Organization, stated) if stated == own => Ok(found),
            _ => Err(Unfit::OtherFingerprint),
        }
    }

    fn read(der: Vec<u8>, site: String) -> Result<Self, Unfit> {
        let certificate = Certificate::from_der(&der).map_err(|_| Unfit::Form)?;
        // Two readers must not see two certificates in the same bytes.
        if certificate.to_der().ok().as_ref() != Some(&der) {
            return Err(Unfit::Form);
        }
        let fields = certificate.tbs_certificate();
        let constraints = fields.get_extension::<BasicConstraints>();
        let usage = fields.get_extension::<KeyUsage>();
        let (Ok(constraints), Ok(usage)) = (constraints, usage) else {
            return Err(Unfit::Form);
        };
        let is_authority = constraints.is_some_and(|(_, constraints)| constraints.ca);
        let may_sign = usage.is_none_or(|(_, usage)| usage.key_cert_sign());
        if !is_authority || !may_sign {
            return Err(Unfit::NoAuthority);
        }
        let time = |time: x509_cert::time::Time| time.to_date_time().to_string();
        let validity = fields.validity();
        Ok(Self {
            site,
            subject: plain(&fields.subject().to_string(), MAX_SUBJECT),
            not_before: time(validity.not_before),
            not_after: time(validity.not_after),
            sha1: hex(digest(&SHA1_FOR_LEGACY_USE_ONLY, &der).as_ref()),
            sha256: hex(digest(&SHA256, &der).as_ref()),
            der,
        })
    }

    pub(crate) fn to_pem(&self) -> String {
        let text = STANDARD.encode(&self.der);
        let mut out = format!("{BEGIN}\n");
        for line in text.as_bytes().chunks(64) {
            out.push_str(&String::from_utf8_lossy(line));
            out.push('\n');
        }
        out + END + "\n"
    }

    /// Reads a file this app wrote. Anything else in it makes it another file.
    pub(crate) fn from_pem(text: &str) -> Option<Self> {
        let inner = text.strip_prefix(BEGIN)?.trim_end().strip_suffix(END)?;
        let der = STANDARD.decode(inner.replace('\n', "")).ok()?;
        Self::read(der, String::new()).ok()
    }
}

/// Text from a workspace as a person may see it: on one line and without marks that hide or
/// reorder what is written.
fn plain(text: &str, most: usize) -> String {
    let hidden = |c: &char| {
        c.is_control()
            || matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
    };
    text.chars().filter(|c| !hidden(c)).take(most).collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use proptest::prelude::*;
    use rcgen::{
        BasicConstraints as Limits, CertificateParams, DnType, IsCa, KeyPair, KeyUsagePurpose,
    };

    pub fn certificate(name: &str, change: impl FnOnce(&mut CertificateParams)) -> Vec<u8> {
        let mut params = CertificateParams::new(Vec::new()).unwrap();
        params.distinguished_name.push(DnType::CommonName, name);
        params.is_ca = IsCa::Ca(Limits::Unconstrained);
        change(&mut params);
        let key = KeyPair::generate().unwrap();
        params.self_signed(&key).unwrap().der().to_vec()
    }

    pub fn offer(der: &[u8]) -> InspectionCa {
        InspectionCa {
            site_id: "site-1".into(),
            site_name: "Main".into(),
            certificate: STANDARD.encode(der),
            fingerprint: format!("sha256:{}", hex(digest(&SHA256, der).as_ref())),
        }
    }

    pub fn authority(name: &str) -> Authority {
        let offer = offer(&certificate(name, |_| {}));
        Authority::check(Kind::Organization, &offer).unwrap()
    }

    #[test]
    fn a_good_one_passes_and_is_described() {
        let der = certificate("Acme Inspection", |_| {});
        let mut offer = offer(&der);
        let found = Authority::check(Kind::Organization, &offer).unwrap();
        assert_eq!(
            (found.site.as_str(), found.subject.as_str()),
            ("Main", "CN=Acme Inspection")
        );
        assert!(found.not_after.ends_with('Z'), "{}", found.not_after);
        assert_eq!(
            Authority::from_pem(&found.to_pem()).unwrap().sha256,
            found.sha256
        );

        // A single console names it by SHA-1, in either way of writing, or not at all.
        let sha1 = hex(digest(&SHA1_FOR_LEGACY_USE_ONLY, &der).as_ref()).to_uppercase();
        let colons: Vec<_> = sha1
            .as_bytes()
            .chunks(2)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect();
        for text in [sha1.clone(), colons.join(":"), String::new()] {
            offer.fingerprint = text;
            assert!(Authority::check(Kind::Console, &offer).is_ok());
            assert!(Authority::check(Kind::Organization, &offer).is_err());
        }
        assert_eq!(offers(Kind::Console, None), None);
    }

    #[test]
    fn what_fails_a_check_is_refused() {
        let check = |offer: &InspectionCa| Authority::check(Kind::Organization, offer).unwrap_err();
        let der = certificate("Acme", |_| {});
        let good = offer(&der);
        let with = |certificate: String| InspectionCa {
            certificate,
            ..good.clone()
        };

        let mut other = good.clone();
        other.fingerprint = offer(&certificate("Other", |_| {})).fingerprint;
        assert_eq!(check(&other), Unfit::OtherFingerprint);
        other.fingerprint = good.fingerprint.replace("sha256:", "");
        assert_eq!(check(&other), Unfit::OtherFingerprint);
        other.fingerprint.clear();
        assert_eq!(check(&other), Unfit::NoFingerprint);

        let leaf = certificate("Acme", |params| params.is_ca = IsCa::ExplicitNoCa);
        assert_eq!(check(&offer(&leaf)), Unfit::NoAuthority);
        let plain = certificate("Acme", |params| params.is_ca = IsCa::NoCa);
        assert_eq!(check(&offer(&plain)), Unfit::NoAuthority);
        let no_sign = certificate("Acme", |params| {
            params.key_usages = vec![KeyUsagePurpose::DigitalSignature]
        });
        assert_eq!(check(&offer(&no_sign)), Unfit::NoAuthority);

        let mut longer = der.clone();
        longer.extend(&der);
        assert_eq!(check(&offer(&longer)), Unfit::Form, "two in one");
        assert_eq!(check(&with("%%".into())), Unfit::Form);
        assert_eq!(check(&with(String::new())), Unfit::Form);
        assert_eq!(check(&with("A".repeat(MAX_TEXT + 1))), Unfit::TooLong);
    }

    #[test]
    fn a_name_cannot_hide_anything() {
        let der = certificate("Good\u{202e}live\nTrusted", |_| {});
        let mut offer = offer(&der);
        offer.site_name = "Main\u{200b}\r\n".into();
        let found = Authority::check(Kind::Organization, &offer).unwrap();
        assert_eq!(found.site, "Main");
        assert!(
            !found.subject.contains(['\u{202e}', '\n']),
            "{}",
            found.subject
        );
    }

    proptest! {
        #[test]
        fn a_changed_certificate_is_never_taken(at in any::<prop::sample::Index>(), bit in 0..8u8) {
            let der = certificate("Acme", |_| {});
            let mut offer = offer(&der);
            let mut changed = der.clone();
            changed[at.index(der.len())] ^= 1 << bit;
            offer.certificate = STANDARD.encode(&changed);
            prop_assert!(Authority::check(Kind::Organization, &offer).is_err());
            // Without a fingerprint to go by, it is at least one whole certificate.
            offer.fingerprint.clear();
            if let Ok(found) = Authority::check(Kind::Console, &offer) {
                prop_assert_eq!(found.der, changed);
            }
        }
    }
}
