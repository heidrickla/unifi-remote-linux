//! The libraries' errors as answers. Each prints as a sentence for the person already; a program
//! gets a name for those it can do something about.

use crate::caller::Refusal;

impl From<account::Error> for Refusal {
    fn from(error: account::Error) -> Self {
        use account::Error as E;
        let code = match &error {
            E::Link(_) | E::HostNotAllowed | E::NeedsNewInvitation => "badLink",
            E::OrganizationName | E::CodeForm => "badAnswer",
            E::NoSignInWaiting | E::OtherHub => "noSignInWaiting",
            E::SignInRunning => "busy",
            E::TryLater(_) | E::Unreachable(_) => "tryLater",
            E::JoinNetwork(_) => "joinNetwork",
            E::CertificateChanged { .. } => "certificateChanged",
            E::AppRefused { .. } => "appRefused",
            E::Server { .. } => "refused",
            E::UnknownSite => "unknownSite",
            E::SignInAgain | E::MovedToOrganization => "signInAgain",
            E::NotOffered(_) => "notOffered",
            E::NotAllowed => "notAllowed",
            E::Locked => "locked",
            E::Storage(_) | E::Key(_) => "storage",
            _ => "failed",
        };
        let refusal = Self::new(code, error.to_string());
        match error {
            E::JoinNetwork(Some(name)) => refusal.with("network", name),
            _ => refusal,
        }
    }
}

impl From<vpn::Reason> for Refusal {
    fn from(reason: vpn::Reason) -> Self {
        let code = match reason {
            vpn::Reason::Account(error) => return error.into(),
            vpn::Reason::NotAllowed => "notAllowed",
            _ => "vpn",
        };
        Self::new(code, reason.to_string()).with("reason", reason.code())
    }
}

impl From<nm::Error> for Refusal {
    fn from(error: nm::Error) -> Self {
        use nm::Error as E;
        let code = match &error {
            E::NoNetworkManager => "noNetworkManager",
            E::InUse { .. } => "inUse",
            E::OtherWorkspace { .. } => "otherWorkspace",
            E::ServerNotTrusted => "serverNotTrusted",
            E::Refused => "refused",
            E::Cancelled => "cancelled",
            _ => "network",
        };
        let refusal = Self::new(code, error.to_string());
        match error {
            E::InUse {
                interface,
                connection,
            } => refusal
                .with("interface", interface)
                .with("connection", connection),
            _ => refusal,
        }
    }
}

impl From<trust::Error> for Refusal {
    fn from(error: trust::Error) -> Self {
        use trust::Error as E;
        let code = match &error {
            E::NotApproved => "notConfirmed",
            E::NotOfferedAnyMore => "notOffered",
            E::UnknownSystem => "unknownSystem",
            _ => "certificate",
        };
        Self::new(code, error.to_string())
    }
}
