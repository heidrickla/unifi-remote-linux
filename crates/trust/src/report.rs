//! Telling a workspace which of its certificates are installed here, and nothing more.

use crate::authority::Authority;
use account::Kind;
use serde_json::{Value, json};
use std::time::Duration;

/// Where the report goes, on the console.
pub const PATH: &str = "/proxy/users/api/v2/identity/network/ssl_inspection/installed_certificates";

/// How the console is reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    Network,
    Cloud,
}

impl Way {
    fn pause(self) -> Duration {
        Duration::from_secs(match self {
            Self::Network => 60,
            Self::Cloud => 600,
        })
    }
}

/// The certificates that this workspace offers and that this app installed, named as the workspace
/// names them. Those of other workspaces are none of its business.
pub fn fingerprints(kind: Kind, offered: &[Authority], installed: &[Authority]) -> Vec<String> {
    let mut found: Vec<_> = offered
        .iter()
        .filter(|own| installed.iter().any(|other| other.sha256 == own.sha256))
        .map(|own| match kind {
            Kind::Organization => format!("sha256:{}", own.sha256),
            Kind::Console => own.sha1.clone(),
        })
        .collect();
    found.sort();
    found.dedup();
    found
}

pub fn body(device_id: &str, fingerprints: &[String]) -> Value {
    json!({"device_id": device_id, "certificate_fingerprints": fingerprints})
}

/// Says when one site's report is due: when it has changed, and not too often.
#[derive(Debug, Default)]
pub struct Reporter {
    told: Vec<String>,
    tried: Option<Duration>,
}

impl Reporter {
    /// Whether to send now. `now` is time that never jumps.
    pub fn is_due(&mut self, now: Duration, way: Way, fingerprints: &[String]) -> bool {
        let early = self.tried.is_some_and(|tried| now < tried + way.pause());
        if early || self.told == fingerprints {
            return false;
        }
        self.tried = Some(now);
        true
    }

    /// The console took the report.
    pub fn sent(&mut self, fingerprints: Vec<String>) {
        self.told = fingerprints;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authority::tests::authority;

    #[test]
    fn only_what_is_offered_and_installed_is_told() {
        let [one, two, other] = ["One", "Two", "Other"].map(authority);
        let installed = [one.clone(), other];
        let offered = [one.clone(), two];
        let told = fingerprints(Kind::Organization, &offered, &installed);
        assert_eq!(told, [format!("sha256:{}", one.sha256)]);
        assert_eq!(
            fingerprints(Kind::Console, &offered, &installed),
            [one.sha1]
        );
        let body = body("dev-1", &told);
        assert_eq!(
            body,
            json!({"device_id": "dev-1", "certificate_fingerprints": told})
        );
    }

    #[test]
    fn a_report_goes_out_when_it_changed_and_not_too_often() {
        let at = Duration::from_secs;
        let (none, one) = (Vec::new(), vec!["a".to_owned()]);
        let mut reporter = Reporter::default();
        assert!(
            !reporter.is_due(at(0), Way::Network, &none),
            "nothing to tell"
        );
        assert!(reporter.is_due(at(1), Way::Network, &one));
        assert!(
            !reporter.is_due(at(60), Way::Network, &one),
            "not sent, and too early"
        );
        assert!(reporter.is_due(at(61), Way::Network, &one));
        reporter.sent(one.clone());
        assert!(!reporter.is_due(at(5000), Way::Network, &one));
        assert!(reporter.is_due(at(5000), Way::Cloud, &none), "taken out");
        assert!(!reporter.is_due(at(5599), Way::Cloud, &none));
        assert!(reporter.is_due(at(5600), Way::Cloud, &none));
    }
}
