//! Questions in a terminal, and answers from standard input where there is none.

use nix::sys::termios::{LocalFlags, SetArg, tcgetattr, tcsetattr};
use std::io::{self, BufRead, IsTerminal, Write};

pub fn line(prompt: &str) -> Result<String, String> {
    print!("{prompt}");
    let _ = io::stdout().flush();
    let mut text = String::new();
    match io::stdin().lock().read_line(&mut text) {
        Ok(0) => Err("There was nothing more to read.".into()),
        Ok(_) => Ok(text.trim_end_matches(['\r', '\n']).into()),
        Err(error) => Err(format!("Reading your answer failed: {error}.")),
    }
}

/// A question whose answer a terminal does not show.
pub fn secret(prompt: &str) -> Result<String, String> {
    if !io::stdin().is_terminal() {
        return line("");
    }
    print!("{prompt}");
    let _ = io::stdout().flush();
    hidden_line()
}

/// A line from the terminal that is not shown while it is typed.
pub fn hidden_line() -> Result<String, String> {
    let stdin = io::stdin();
    let shown = tcgetattr(&stdin).map_err(|error| error.to_string())?;
    let mut hidden = shown.clone();
    hidden.local_flags.remove(LocalFlags::ECHO);
    tcsetattr(&stdin, SetArg::TCSAFLUSH, &hidden).map_err(|error| error.to_string())?;
    let text = line("");
    let restored = tcsetattr(&stdin, SetArg::TCSAFLUSH, &shown);
    println!();
    restored.map_err(|error| error.to_string())?;
    text
}

pub fn choice(prompt: &str, most: u32, usual: u32) -> Result<u32, String> {
    loop {
        let text = line(&format!("{prompt} [{usual}]: "))?;
        match text.trim() {
            "" => return Ok(usual),
            text => match text.parse() {
                Ok(n) if (1..=most).contains(&n) => return Ok(n),
                _ => println!("Type a number from 1 to {most}."),
            },
        }
    }
}

pub fn yes(prompt: &str, usual: bool) -> Result<bool, String> {
    let hint = if usual { "Y/n" } else { "y/N" };
    loop {
        let text = line(&format!("{prompt} [{hint}]: "))?;
        match text.trim().to_lowercase().as_str() {
            "" => return Ok(usual),
            "y" | "yes" => return Ok(true),
            "n" | "no" => return Ok(false),
            _ => println!("Type y or n."),
        }
    }
}
