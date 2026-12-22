//! What the guided setup and the settings window both say.

use crate::store::SourceChoice;
use source::View;

pub const PURPOSE: &str = "Afterwards you can open it from UniFi Site Manager in a browser.";
pub const CODE_FROM: &str = "In Site Manager open Clients, choose this computer, then UniFi Remote Desktop, and make a setup code. If it says the computer is not supported, choose \"Set Up Anyway\". Paste the code or the link here.";
pub const PASSWORD_WHY: &str =
    "It keeps out someone who got into your UniFi account but does not know it.";
pub const PASSWORD_RULE: &str =
    "It needs 12 to 64 characters, with upper and lower case letters, a digit and a symbol.";
pub const PASSWORD_ASKED: &str = "Site Manager asked for a connection password on this computer.";
pub const PASSWORD_ON: &str =
    "The connection password is on. Type it in Site Manager when you connect.";
pub const KEY_ON: &str =
    "The connection password is on. When you connect, Site Manager asks for this key:";
pub const KEY_TOO: &str = "If Site Manager does not take the password, this key does the same:";
pub const KEY_ONCE: &str = "Write it down now. It is not shown again.";
pub const PASSWORDS_DIFFER: &str = "The two passwords are not the same.";
/// Who makes the password: this computer or the person.
pub const PASSWORDS: [&str; 2] = [
    "Make a strong one for me (recommended)",
    "I will type my own",
];
pub const NEXT_MONITOR: &str = "Ctrl+Alt+Shift+D in the viewer's window goes on to the next one.";
pub const AT_BOOT: &str = "Start the service whenever this computer starts?";
pub const UNPAIRED: &str = "This computer is no longer paired. Remove it in Site Manager too.";

pub const SOURCES: [(SourceChoice, &str); 3] = [
    (
        SourceChoice::Auto,
        "The desktop when someone is signed in to it, a text console otherwise",
    ),
    (SourceChoice::Desktop, "Always the desktop"),
    (
        SourceChoice::Console,
        "Always a text console, where the viewer signs in with a user and password",
    ),
];

/// What a session with the desktop starts with, besides a monitor with a name.
pub const VIEWS: [(View, &str); 2] = [
    (View::Primary, "The main monitor"),
    (View::All, "All monitors in one picture"),
];

/// Whether a viewer only watches.
pub const MODES: [(bool, &str); 2] = [
    (
        false,
        "Control this computer: pointer, keyboard and clipboard",
    ),
    (true, "Only watch"),
];
