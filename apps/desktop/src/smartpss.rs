//! Reads the device list SmartPSS exports (Devices → Export, an XML file). Only each
//! device's name, address and username are taken. The file's passwords are encrypted by
//! SmartPSS and are never read here: the person types each one in the wizard.
use std::path::Path;

use vms_domain::{Vendor, validate_device_serial, validate_host};

const MAX_BYTES: u64 = 1024 * 1024;
const UNREADABLE: &str = "Couldn't read that file. Choose the XML file SmartPSS exported.";
const NOT_SMARTPSS: &str =
    "That file isn't a SmartPSS device list. In SmartPSS open Devices and choose Export.";
const NO_DEVICES: &str = "That SmartPSS file has no devices this app can add.";

/// One device of the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The name given in SmartPSS; may be empty.
    pub name: String,
    /// A serial number (reached over P2P) or an IP address or hostname.
    pub host: String,
    pub username: String,
    pub vendor: Vendor,
}

pub fn read(path: &Path) -> Result<Vec<Entry>, &'static str> {
    let metadata = path.metadata().map_err(|_| UNREADABLE)?;
    if !metadata.is_file() || metadata.len() > MAX_BYTES {
        return Err(UNREADABLE);
    }
    let bytes = std::fs::read(path).map_err(|_| UNREADABLE)?;
    parse(&String::from_utf8_lossy(&bytes))
}

fn parse(text: &str) -> Result<Vec<Entry>, &'static str> {
    if !text.contains("<DeviceManager") {
        return Err(NOT_SMARTPSS);
    }
    let mut entries: Vec<Entry> = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("<Device") {
        let tag = &rest[at + "<Device".len()..];
        let Some(end) = tag_end(tag) else { break };
        rest = &tag[end..];
        // "<DeviceManager" and the like aren't devices.
        if !tag.starts_with(|c: char| c.is_ascii_whitespace()) {
            continue;
        }
        let tag = &tag[..end];
        let Some(host) = attribute(tag, "domain").map(|h| h.trim().to_string()) else {
            continue;
        };
        let vendor = if is_serial(&host) {
            Vendor::DahuaEasy4ip
        } else if validate_host(&host).is_ok() {
            Vendor::Dahua
        } else {
            continue;
        };
        if entries.iter().any(|e| e.host.eq_ignore_ascii_case(&host)) {
            continue;
        }
        entries.push(Entry {
            name: attribute(tag, "name")
                .unwrap_or_default()
                .trim()
                .to_string(),
            username: attribute(tag, "username")
                .map(|u| u.trim().to_string())
                .filter(|u| !u.is_empty())
                .unwrap_or_else(|| "admin".to_string()),
            host,
            vendor,
        });
    }
    if entries.is_empty() {
        return Err(NO_DEVICES);
    }
    Ok(entries)
}

/// Dahua serials are 12 or more capital letters and digits; anything else is an address.
fn is_serial(host: &str) -> bool {
    host.len() >= 12
        && validate_device_serial(host).is_ok()
        && host
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        && host.bytes().any(|b| b.is_ascii_digit())
        && host.bytes().any(|b| b.is_ascii_uppercase())
}

/// Where the tag's `>` is, skipping any inside quoted values.
fn tag_end(tag: &str) -> Option<usize> {
    let mut quote = None;
    for (i, c) in tag.char_indices() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None, '>') => return Some(i),
            _ => {}
        }
    }
    None
}

/// The value of `name="…"` in a tag's attributes, with XML entities decoded.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let mut rest = tag;
    loop {
        rest = rest.trim_start();
        let eq = rest.find('=')?;
        let key = rest[..eq].trim();
        let value = rest[eq + 1..].trim_start();
        let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let close = value[1..].find(quote)?;
        if key == name {
            return Some(decode(&value[1..=close]));
        }
        rest = &value[close + 2..];
    }
}

fn decode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let known = [
            ("&amp;", '&'),
            ("&lt;", '<'),
            ("&gt;", '>'),
            ("&quot;", '"'),
            ("&apos;", '\''),
        ]
        .into_iter()
        .find(|(entity, _)| rest.starts_with(entity));
        match known {
            Some((entity, c)) => {
                out.push(c);
                rest = &rest[entity.len()..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<DeviceManager version="2.0">
	<Device name="Toko &amp; Gudang" domain="1A2B3C4D5E6F7G8" port="37777" username="admin" password="c2VjcmV0" protocol="1" connect="19" />
	<Device name="Kantor" domain="192.168.1.108" port="37777" username="operator" password="eA==" protocol="1" connect="0" />
	<Device name="Kembar" domain="1a2b3c4d5e6f7g8" port="37777" username="admin" password="" />
	<Device name="A > B" domain='dvr.example.com' username="" />
	<Device name="Rusak" domain="http://x/y" username="admin" />
</DeviceManager>
"#;

    #[test]
    fn names_addresses_and_usernames_are_read() {
        let entries = parse(FILE).unwrap();
        assert_eq!(
            entries,
            vec![
                Entry {
                    name: "Toko & Gudang".into(),
                    host: "1A2B3C4D5E6F7G8".into(),
                    username: "admin".into(),
                    vendor: Vendor::DahuaEasy4ip,
                },
                Entry {
                    name: "Kantor".into(),
                    host: "192.168.1.108".into(),
                    username: "operator".into(),
                    vendor: Vendor::Dahua,
                },
                Entry {
                    name: "A > B".into(),
                    host: "dvr.example.com".into(),
                    username: "admin".into(),
                    vendor: Vendor::Dahua,
                },
            ]
        );
    }

    #[test]
    fn other_files_are_refused() {
        assert_eq!(parse("<html></html>"), Err(NOT_SMARTPSS));
        assert_eq!(
            parse(r#"<DeviceManager version="2.0"></DeviceManager>"#),
            Err(NO_DEVICES)
        );
        assert_eq!(
            parse(r#"<DeviceManager><Device name="x" domain="1A2B3C4D5E6F7G8""#),
            Err(NO_DEVICES)
        );
    }
}
