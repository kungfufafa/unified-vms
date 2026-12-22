//! The filter every piece of free text passes before it is written as evidence: addresses,
//! links, emails, long digit runs and serial-like runs are replaced by placeholders. Its
//! output passes through it unchanged, so a stored text that it would change was edited by
//! hand and is refused.

use std::net::{IpAddr, Ipv4Addr};

use serde::{Deserialize, Deserializer, Serialize};

/// Characters that end a word besides white space. The placeholders' brackets are among
/// them, so a placeholder reads as a plain word the next time.
const SEPARATORS: &[char] = &[
    ',', ';', '=', '(', ')', '[', ']', '{', '}', '<', '>', '"', '\'', '|', '`',
];
/// Punctuation that may end a word without belonging to it.
const TRAILING: &[char] = &['.', ':', '!', '?'];
/// Longest text kept, in characters.
const MAX_CHARS: usize = 500;
/// A run of this many digits is a number to hide: serials, phone numbers, one-time codes.
const LONG_DIGITS: usize = 6;
/// A run of this many letters and digits with at least two digits looks like a serial.
const SERIAL_CHARS: usize = 10;

/// `text` on one line with every value in `known` (as whole words, case ignored) and
/// everything that looks like an address, link, email, long number or serial replaced.
pub fn scrub(text: &str, known: &[&str]) -> String {
    let mut line: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_CHARS)
        .collect();
    for value in known.iter().map(|v| v.trim()).filter(|v| v.len() >= 3) {
        line = replace_word(&line, value, "[removed]");
    }
    clean(&line)
}

/// Whether a line written earlier holds nothing [`scrub`] would hide, whatever its length.
/// The values in `allowed` were checked elsewhere and are passed over as whole words.
pub fn is_clean(line: &str, allowed: &[&str]) -> bool {
    let rest = allowed.iter().fold(line.to_string(), |rest, value| {
        replace_word(&rest, value, "-")
    });
    clean(&rest) == rest
}

fn clean(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for chunk in line.split_inclusive(char::is_whitespace) {
        let body = chunk.trim_end_matches(char::is_whitespace);
        match body.find("://") {
            Some(at) => {
                let start = body[..at]
                    .rfind(|c: char| !(c.is_ascii_alphanumeric() || "+.-".contains(c)))
                    .map_or(0, |i| i + 1);
                let end = body
                    .trim_end_matches(|c: char| TRAILING.contains(&c) || ")]}>\"'".contains(c))
                    .len()
                    .max(at + 3);
                out.push_str(&clean_words(&body[..start]));
                out.push_str("[url]");
                out.push_str(&body[end..]);
            }
            None => out.push_str(&clean_words(body)),
        }
        out.push_str(&chunk[body.len()..]);
    }
    out
}

/// Free text that passed [`scrub`]. It can only be made by scrubbing, and it only reads
/// back from a file when scrubbing would leave it as it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct SafeText(String);

impl SafeText {
    pub fn new(text: &str) -> Self {
        Self::without(text, &[])
    }

    /// The text with the values typed in this run removed as well.
    pub fn without(text: &str, known: &[&str]) -> Self {
        Self(scrub(text.trim(), known))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for SafeText {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        if scrub(&raw, &[]) != raw {
            return Err(serde::de::Error::custom(
                "text that looks like an address, link, email, serial or long number",
            ));
        }
        Ok(Self(raw))
    }
}

fn clean_words(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    for c in text.chars() {
        if SEPARATORS.contains(&c) {
            out.push_str(&clean_word(&word));
            word.clear();
            out.push(c);
        } else {
            word.push(c);
        }
    }
    out.push_str(&clean_word(&word));
    out
}

fn clean_word(word: &str) -> String {
    let core = word.trim_end_matches(TRAILING);
    let tail = &word[core.len()..];
    let cleaned = if core.contains('@') {
        "[email]".to_string()
    } else if is_address(core) {
        "[address]".to_string()
    } else {
        clean_runs(core)
    };
    cleaned + tail
}

/// Replaces long digit runs and serial-like runs of letters and digits inside a word.
fn clean_runs(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        let digits = run.chars().filter(char::is_ascii_digit).count();
        if run.len() >= SERIAL_CHARS && digits >= 2 && digits < run.len() {
            out.push_str("[serial]");
        } else {
            out.push_str(&clean_digits(run));
        }
        run.clear();
    };
    for c in word.chars() {
        if c.is_ascii_alphanumeric() {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
}

fn clean_digits(run: &str) -> String {
    let mut out = String::with_capacity(run.len());
    let mut digits = String::new();
    for c in run.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        out.push_str(if digits.len() >= LONG_DIGITS {
            "[number]"
        } else {
            &digits
        });
        digits.clear();
        out.push(c);
    }
    out.push_str(if digits.len() >= LONG_DIGITS {
        "[number]"
    } else {
        &digits
    });
    out
}

fn is_address(word: &str) -> bool {
    let host = word.split('/').next().unwrap_or(word);
    if host.is_empty() {
        return false;
    }
    if host.parse::<IpAddr>().is_ok() || is_mac(host) || is_domain(host) {
        return true;
    }
    host.rsplit_once(':').is_some_and(|(name, port)| {
        !port.is_empty()
            && port.chars().all(|c| c.is_ascii_digit())
            && (name.parse::<Ipv4Addr>().is_ok() || is_domain(name))
    })
}

fn is_mac(word: &str) -> bool {
    [':', '-'].into_iter().any(|sep| {
        let groups: Vec<&str> = word.split(sep).collect();
        groups.len() == 6
            && groups
                .iter()
                .all(|g| g.len() == 2 && g.chars().all(|c| c.is_ascii_hexdigit()))
    })
}

/// A host name: two or more labels, the last one letters only.
fn is_domain(word: &str) -> bool {
    let labels: Vec<&str> = word.split('.').collect();
    labels.len() >= 2
        && labels
            .iter()
            .all(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        && labels
            .last()
            .is_some_and(|tld| tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic()))
}

/// `text` with every whole-word occurrence of `value` (ASCII case ignored) replaced.
fn replace_word(text: &str, value: &str, with: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let needle = value.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    while let Some(found) = lower[from..].find(&needle) {
        let start = from + found;
        let end = start + needle.len();
        let alnum = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
        if alnum(text[..start].chars().next_back()) || alnum(text[end..].chars().next()) {
            out.push_str(&text[from..end]);
        } else {
            out.push_str(&text[from..start]);
            out.push_str(with);
        }
        from = end;
    }
    out.push_str(&text[from..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_links_emails_and_serials_are_replaced() {
        for (raw, clean) in [
            (
                "camera at 192.168.1.64 failed",
                "camera at [address] failed",
            ),
            ("port 192.168.1.64:554, then", "port [address], then"),
            ("(10.0.0.5:80/ISAPI)", "([address])"),
            (
                "ipv6 fe80::1 and [2001:db8::7]:80",
                "ipv6 [address] and [[address]]:80",
            ),
            ("mac AA:BB:CC:DD:EE:FF", "mac [address]"),
            ("mac 00-11-22-33-44-55.", "mac [address]."),
            ("ddns rumah.ddns.net:8000 down", "ddns [address] down"),
            ("rtsp://admin:pw@10.1.1.1/x ok", "[url] ok"),
            ("see https://example.com/a?b=1.", "see [url]."),
            ("mail budi@example.co.id now", "mail [email] now"),
            ("serial 5E02B4DPAZ12345 here", "serial [serial] here"),
            (
                "SN:DS-2CD2143G2-IU20210101AAWRF12345678",
                "SN:DS-2CD2143G2-[serial]",
            ),
            ("label F12345678", "label F[number]"),
            ("code 482913", "code [number]"),
            ("tel 081234567890", "tel [number]"),
        ] {
            assert_eq!(scrub(raw, &[]), clean, "{raw}");
        }
    }

    #[test]
    fn models_versions_and_measurements_stay() {
        for text in [
            "DS-7608NI-K2 V4.30.085",
            "DH-XVR5108HS-I3 IPC-HFW2431S-S-S2",
            "V5.7.3.1 build 2101",
            "1920x1080 at 25 fps, 300 s, 0 gaps",
            "Channels 4/4, first picture 1.2 s",
            "2026-12-22 10:15 windows x86_64",
            "b597a05-dirty",
        ] {
            assert_eq!(scrub(text, &[]), text);
        }
    }

    #[test]
    fn scrubbing_twice_changes_nothing() {
        let once = scrub(
            "x 192.168.1.1 y@z.com https://a.b/c 5E02B4DPAZ12345 1234567 V2.800.0000000.25.R",
            &[],
        );
        assert_eq!(scrub(&once, &[]), once);
        assert!(!once.contains("0000000"), "{once}");
    }

    #[test]
    fn typed_values_are_removed_as_whole_words() {
        let text = scrub(
            "Admin typed hunter2pass, the Administrator saw it",
            &["admin", "hunter2pass", "x"],
        );
        assert_eq!(text, "[removed] typed [removed], the Administrator saw it");
    }

    #[test]
    fn text_stays_on_one_line_and_short() {
        let text = scrub(&format!("a\nb\t{}", "z".repeat(900)), &[]);
        assert!(text.starts_with("a b z"));
        assert_eq!(text.chars().count(), MAX_CHARS);
    }

    #[test]
    fn stored_text_that_scrubbing_would_change_is_refused() {
        let ok: SafeText = serde_json::from_str("\"two gaps on channel 2\"").unwrap();
        assert_eq!(ok.as_str(), "two gaps on channel 2");
        for raw in ["\"at 192.168.1.10\"", "\"sn 5E02B4DPAZ12345\"", "\"a@b.c\""] {
            assert!(serde_json::from_str::<SafeText>(raw).is_err(), "{raw}");
        }
    }
}
