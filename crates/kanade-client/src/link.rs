//! `kanade://` links on the command line.

use std::io::BufRead;

use anyhow::{Context, Result};
use kanade_proto::target::Host;
use kanade_proto::uri::{KanadeUri, MAX_LEN};

/// The environment variable that can hold the link.
pub const VARIABLE: &str = "KANADE_URI";

/// The link itself, or for `-` the one in `variable`, or else the first line
/// of `input`. The last two keep the password out of the process list.
pub fn read(argument: &str, variable: Option<String>, input: impl BufRead) -> Result<KanadeUri> {
    let text = match (argument, variable) {
        ("-", Some(text)) => text,
        ("-", None) => {
            let mut line = String::new();
            // One byte too many is enough to be refused.
            input
                .take(MAX_LEN as u64 + 3)
                .read_line(&mut line)
                .context("cannot read the link from standard input")?;
            line
        }
        (text, _) => text.to_owned(),
    };
    Ok(text.trim().parse()?)
}

/// What the link asks for and this client does not do.
pub fn unsupported(link: &KanadeUri) -> Vec<String> {
    let mut notes = Vec::new();
    if matches!(link.host, Host::Ip(_)) && link.sni.is_none() {
        notes
            .push("the server is an address, but this client needs a domain name or an sni".into());
    }
    if !link.padding {
        notes.push("padding=0 ignored: this client always offers padding".into());
    }
    if !link.extra_headers.is_empty() {
        notes.push("extra-headers ignored: this client sends none".into());
    }
    notes.extend(
        link.unknown
            .iter()
            .map(|name| format!("unknown parameter {name:?} ignored")),
    );
    notes
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: &str = "kanade://a:b@h.example?min_version=0.3.0&loss=b2on";

    #[test]
    fn three_places_for_a_link() {
        let read = |argument: &str, variable: Option<&str>, input: &str| {
            read(argument, variable.map(str::to_owned), input.as_bytes()).map(|l| l.to_uri())
        };
        let other = "kanade://x:y@z.example";
        assert_eq!(read(LINK, Some(other), other).unwrap(), LINK);
        assert_eq!(read("-", Some(LINK), other).unwrap(), LINK);
        assert_eq!(read("-", None, &format!(" {LINK}\r\nnext")).unwrap(), LINK);
        assert!(read("-", None, "").is_err());
        assert!(read("-", None, &format!("{LINK}#{}", "n".repeat(MAX_LEN))).is_err());
    }

    #[test]
    fn says_what_it_ignores() {
        let notes = |rest: &str| {
            let link: KanadeUri = format!("kanade://a:b@{rest}").parse().unwrap();
            unsupported(&link)
        };
        assert!(notes("h.example?min_version=0.3.0&loss=b2on%2Brecovery&padding=1#n").is_empty());
        let all = notes(
            "192.0.2.1?min_version=0.3.0&padding=0&extra-headers=X-Token%3Ahunter2&new=hunter2",
        );
        assert_eq!(all.len(), 4);
        assert!(!all.concat().contains("hunter2"));
        // Both are known parameters, and an address with an sni will do.
        let address = "192.0.2.1?min_version=0.3.0&sni=h.example&ech=1&loss=b2on%2Brecovery";
        assert!(notes(address).is_empty());
    }
}
