//! Installs, lists and removes a certificate as the service would, for tests/families.sh:
//!   ca install <base64 file> <sha256> yes|no    ca list    ca remove <sha1>    ca remove-all

use account::{InspectionCa, Kind};
use std::{env, error::Error, fs};
use trust::{Administrator, Authority, Question, Store};

struct Says(bool);

impl Administrator for Says {
    fn approves(&mut self, question: &Question) -> bool {
        println!("{}", question.meaning());
        self.0
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let arguments: Vec<_> = env::args().skip(1).collect();
    let arguments: Vec<_> = arguments.iter().map(String::as_str).collect();
    let store = Store::find()?;
    match arguments.as_slice() {
        ["install", file, sha256, answer] => {
            let offer = InspectionCa {
                site_name: "Test Site".into(),
                certificate: fs::read_to_string(file)?.replace('\n', ""),
                fingerprint: format!("sha256:{sha256}"),
                ..InspectionCa::default()
            };
            let authority = Authority::check(Kind::Organization, &offer)?;
            store.install(&authority, &mut Says(*answer == "yes"), |_| true)?;
        }
        ["list"] => {
            for authority in store.installed()? {
                println!("{} {}", authority.sha1, authority.subject);
            }
        }
        ["remove", sha1] => store.remove(sha1)?,
        ["remove-all"] => store.remove_all()?,
        _ => return Err("see the first lines of this program".into()),
    }
    Ok(())
}
