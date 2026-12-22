//! Which of the desktop's monitors a viewer sees. Written `primary`, `all`, or as a monitor's connector
//! name, such as `DP-1`: the same in the settings, on the control socket and on a command line.

use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

/// The longest connector name taken. Mutter's own have about ten characters.
const LONGEST: usize = 64;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum View {
    #[default]
    Primary,
    /// The monitor on this connector, or the primary one while there is none.
    Monitor(String),
    /// Every monitor in one picture, laid out as on the desktop.
    All,
}

impl fmt::Display for View {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Primary => "primary",
            Self::Monitor(connector) => connector,
            Self::All => "all",
        })
    }
}

impl FromStr for View {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let usual = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
        match text {
            "primary" => Ok(Self::Primary),
            "all" => Ok(Self::All),
            _ if text.starts_with(|c: char| c.is_ascii_alphanumeric())
                && text.len() <= LONGEST
                && text.chars().all(usual) =>
            {
                Ok(Self::Monitor(text.into()))
            }
            _ => Err("primary, all, or the name of a monitor's connector, such as DP-1"),
        }
    }
}

impl TryFrom<String> for View {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<View> for String {
    fn from(view: View) -> Self {
        view.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_is_written_as_it_is_read() {
        for (text, view) in [
            ("primary", View::Primary),
            ("all", View::All),
            ("HDMI-1", View::Monitor("HDMI-1".into())),
        ] {
            assert_eq!(text.parse(), Ok(view.clone()));
            let json = serde_json::to_string(&view).unwrap();
            assert_eq!(json, format!("\"{text}\""));
            assert_eq!(serde_json::from_str::<View>(&json).unwrap(), view);
        }
        for wrong in ["", "--encoder", "DP 1", "DP-1\n", "é", &"x".repeat(65)] {
            assert!(wrong.parse::<View>().is_err(), "{wrong:?}");
        }
    }
}
