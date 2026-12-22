//! What can go wrong, in words a person can act on. No message carries a value that came from a
//! link, a credential or a server's free text: codes only, and only when they look like codes.

use crate::tls::Pin;
use std::{fmt, net::Ipv4Addr};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The text is not a link this app takes; the reason is ours.
    Link(&'static str),
    /// An old invitation without a token.
    NeedsNewInvitation,
    HostNotAllowed,
    /// What was typed cannot be an organization's name.
    OrganizationName,
    /// The code has to be four digits.
    CodeForm,
    /// The organization takes only people with an invitation.
    InvitationOnly,
    /// No sign-in is waiting for this answer, or it waited too long.
    NoSignInWaiting,
    /// The link came back from another hub than the one the sign-in was started with.
    OtherHub,
    /// Another sign-in is being finished right now.
    SignInRunning,
    /// The server asked for a pause; seconds left.
    TryLater(u64),
    /// The console is reached only on its own network. The network's name, when the invitation has one.
    JoinNetwork(Option<String>),
    /// A machine answered, but not as the console that was expected.
    OtherConsole(Ipv4Addr),
    /// The console's certificate is not the one it had before.
    CertificateChanged {
        address: Ipv4Addr,
        known: Pin,
        offered: Pin,
    },
    /// A name whose certificate this machine does not trust.
    Untrusted(String),
    Unreachable(String),
    Cancelled,
    /// The server turned this app away as an app, not the person.
    AppRefused {
        host: String,
        status: u16,
        code: Option<ServerCode>,
    },
    Server {
        host: String,
        status: u16,
        code: Option<ServerCode>,
    },
    /// The answer does not have the form the specification gives; what was wrong with it.
    Answer(String, &'static str),
    /// The console now belongs to an organization, which signs in differently.
    MovedToOrganization,
    Undecryptable,
    /// The credential is for another workspace than the one asked for.
    OtherWorkspace,
    UnknownSite,
    /// The site is known, but its sign-in has ended.
    SignInAgain,
    /// The credential does not have what this needs.
    NotOffered(&'static str),
    /// This user may not use that account.
    NotAllowed,
    /// The account is not unlocked.
    Locked,
    Storage(&'static str),
    Key(&'static str),
    /// Something this machine should always be able to do failed.
    Internal(&'static str),
}

impl Error {
    pub fn code(&self) -> Option<&ServerCode> {
        match self {
            Self::Server { code, .. } | Self::AppRefused { code, .. } => code.as_ref(),
            _ => None,
        }
    }

    /// The server could not be asked at all, or could not cope. Says nothing about the sign-in.
    pub(crate) fn is_outage(&self) -> bool {
        match self {
            Self::Unreachable(_) | Self::Untrusted(_) | Self::Answer(..) => true,
            Self::Server { status, code, .. } => *status >= 500 && code.is_none(),
            _ => false,
        }
    }
}

impl std::error::Error for Error {}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Link(why) => write!(f, "This is not a UniFi sign-in link that works here: {why}."),
            Self::NeedsNewInvitation => f.write_str(
                "This invitation is in an old form. Ask your administrator for a new one.",
            ),
            Self::HostNotAllowed => {
                f.write_str("The link points to a server that is not UniFi's. It was not opened.")
            }
            Self::OrganizationName => f.write_str(
                "An organization name has letters, digits and dashes, for example \"acme\".",
            ),
            Self::CodeForm => f.write_str("The code is four digits."),
            Self::InvitationOnly => f.write_str(
                "This organization lets in only people with an invitation. Open the link you were sent.",
            ),
            Self::NoSignInWaiting => {
                f.write_str("No sign-in is waiting for this. Start signing in again.")
            }
            Self::OtherHub => {
                f.write_str("This link belongs to another sign-in than the one that is waiting.")
            }
            Self::SignInRunning => {
                f.write_str("Another sign-in is being finished. Try again in a moment.")
            }
            Self::TryLater(seconds) => {
                write!(f, "The server is having trouble. Try again in {seconds} seconds.")
            }
            Self::JoinNetwork(Some(name)) => {
                write!(f, "Join the network \"{name}\" and open the invitation again.")
            }
            Self::JoinNetwork(None) => f.write_str(
                "The console was not found. Join its network and open the invitation again.",
            ),
            Self::OtherConsole(address) => {
                write!(f, "The machine at {address} is not the expected UniFi console.")
            }
            Self::CertificateChanged {
                address,
                known,
                offered,
            } => write!(
                f,
                "The certificate of the console at {address} changed. Nothing was sent to it. Known: {known}. Now: {offered}. Trust it again only if the console was replaced or reset."
            ),
            Self::Untrusted(host) => {
                write!(f, "The certificate of {host} is not trusted by this computer.")
            }
            Self::Unreachable(host) => write!(f, "{host} cannot be reached."),
            Self::Cancelled => f.write_str("Cancelled."),
            Self::AppRefused { host, status, code } => {
                write!(f, "{host} does not accept this app (HTTP {status}")?;
                if let Some(code) = code {
                    write!(f, ", {code}")?;
                }
                f.write_str("). It may accept only UniFi's own apps. Your account is not the cause.")
            }
            Self::Server { host, status, code } => match code {
                Some(code) => match code.meaning() {
                    Some(meaning) => f.write_str(meaning),
                    None => write!(f, "{host} refused the request with {code}."),
                },
                None => write!(f, "{host} refused the request (HTTP {status})."),
            },
            Self::Answer(host, what) => {
                write!(f, "{host} sent an answer this app does not understand: {what}.")
            }
            Self::MovedToOrganization => f.write_str(
                "This console now belongs to an organization. Sign in with the organization's name.",
            ),
            Self::Undecryptable => f.write_str("The credential could not be decrypted."),
            Self::OtherWorkspace => f.write_str("The answer was for another workspace."),
            Self::UnknownSite => f.write_str("There is no sign-in for this site."),
            Self::SignInAgain => f.write_str("The sign-in for this site has ended. Sign in again."),
            Self::NotOffered(what) => write!(f, "This workspace does not offer {what}."),
            Self::NotAllowed => f.write_str("This account belongs to someone else."),
            Self::Locked => f.write_str("The account is locked. Sign in to the desktop first."),
            Self::Storage(what) => write!(f, "The stored sign-ins cannot be used: {what}."),
            Self::Key(what) => write!(f, "The key for the stored sign-ins cannot be used: {what}."),
            Self::Internal(what) => write!(f, "This should not happen: {what}."),
        }
    }
}

/// An error code a server sent. Anything that does not look like one is not kept.
#[derive(Clone, PartialEq, Eq)]
pub struct ServerCode(String);

/// Codes after which the credential is of no use any more.
const ENDED: [&str; 14] = [
    "CODE_CREDENTIAL_HAS_REVOKED",
    "CODE_CREDENTIAL_USER_HAS_DEACTIVATED",
    "CODE_CREDENTIAL_USER_HAS_DELETED",
    "CODE_CREDENTIAL_NOT_FOUND",
    "CODE_UNAUTHORIZED",
    "CODE_UCS_ERROR",
    "E_U_STANDARD_CREDENTIAL_NOT_FOUND",
    "E_U_STANDARD_CREDENTIAL_REVOKED",
    "E_U_STANDARD_CREDENTIAL_REVOKED_BY_CONSOLE_DEACTIVATED",
    "E_U_STANDARD_CREDENTIAL_REVOKED_BY_RESEND",
    "E_U_STANDARD_CREDENTIAL_REVOKED_BY_LIMIT",
    "E_U_STANDARD_CONSOLE_DEACTIVATED",
    "E_U_STANDARD_CREDENTIAL_INVALID_REVERTED",
    SESSION_TIMEOUT,
];
pub(crate) const SESSION_TIMEOUT: &str = "CODE_APP_SESSION_TIMEOUT";
pub(crate) const EXPIRED_BUT_WORKS: &str = "E_U_STANDARD_CREDENTIAL_HAS_EXPIRED";
pub(crate) const ALREADY_GONE: &str = "CODE_NOT_EXISTS";

impl ServerCode {
    pub fn new(text: &str) -> Option<Self> {
        let like_a_code = text.len() <= 80
            && text.contains('_')
            && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        like_a_code.then(|| Self(text.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The credential is useless from here on.
    pub fn ends_sign_in(&self) -> bool {
        ENDED.contains(&self.0.as_str())
    }

    /// Whether the code speaks of the app that asked and not of the person. The specification does
    /// not know what such a refusal looks like, so this goes by the words in the code.
    pub(crate) fn is_about_the_app(&self) -> bool {
        let code = self.0.to_ascii_uppercase();
        ["CLIENT_TYPE", "USER_AGENT", "PLATFORM", "APP_VERSION"]
            .iter()
            .any(|word| code.contains(word))
    }

    /// What a person should know or do, for the codes the specification lists.
    pub fn meaning(&self) -> Option<&'static str> {
        const LOCKED: &str = "Your directory account is locked. Ask your administrator.";
        Some(match self.0.as_str() {
            "organization_not_found" => "There is no organization with this name.",
            "identity_hub_not_found" => "This organization has no identity hub to sign in to.",
            "CODE_DIRECTORY_IDP_DISABLED"
            | "CODE_DIRECTORY_IDP_NOT_CONFIG"
            | "CODE_DIRECTORY_NOT_REGISTERED" => {
                "This organization has not set up signing in. Ask your administrator."
            }
            "CODE_USER_NOT_EXIST" => "There is no user with this name.",
            "CODE_CREDENTIAL_INVALID" => "The user name or password is wrong.",
            "CODE_DIRECTORY_INVALID_CREDENTIALS_MUST_CHANDE_PWD" => {
                "Your password has to be changed first. Change it where you usually do and try again."
            }
            "CODE_DIRECTORY_INVALID_CREDENTIALS_ACCOUNT_LOCKED" => LOCKED,
            "CODE_DIRECTORY_INVALID_CREDENTIALS_ACCOUNT_EXPIRED" => {
                "Your directory account has expired. Ask your administrator."
            }
            "CODE_DIRECTORY_INVALID_CREDENTIALS_ACCOUNT_DISABLED" => {
                "Your directory account is disabled. Ask your administrator."
            }
            "CODE_DIRECTORY_INVALID_CREDENTIALS_PWD_EXPIRED" => {
                "Your password has expired. Change it where you usually do and try again."
            }
            "CODE_DIRECTORY_INVALID_CREDENTIALS_NOT_ALLOW_LOGIN" => {
                "Your directory account may not sign in now. Ask your administrator."
            }
            "CODE_DIRECTORY_U_TOO_MANY_RETURNED" => {
                "The directory has several people with this name. Use your full user name."
            }
            "CODE_CREDENTIAL_CODE_EXPIRED" => "The code has expired. Ask for a new invitation.",
            "CODE_CREDENTIAL_CODE_INVALID" | "CODE_CREDENTIAL_LINK_CODE_NOT_MATCH" => {
                "The code is wrong."
            }
            "CODE_CREDENTIAL_LINK_EXPIRED" => "The invitation has expired. Ask for a new one.",
            "CODE_CREDENTIAL_LINK_LIMIT_DOWNLOAD" => {
                "The invitation was already used. Ask for a new one."
            }
            "CODE_CREDENTIAL_LINK_CODE_TOO_MANY_ATTEMPTS" => {
                "Too many wrong codes. Ask for a new invitation."
            }
            SESSION_TIMEOUT => "The sign-in has ended. Sign in again.",
            EXPIRED_BUT_WORKS => "The sign-in has expired. It still works for now.",
            code if ENDED.contains(&code) => {
                "The administrator ended this sign-in, or the server no longer knows it. Sign in again."
            }
            _ => return None,
        })
    }
}

impl fmt::Display for ServerCode {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for ServerCode {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}
