//! Finds recorders and cameras on the local network, without signing in to any of them.
//!
//! Two probes go out together. ONVIF WS-Discovery (UDP multicast 239.255.255.250:3702) is
//! answered by most brands while ONVIF is switched on in the device. Hikvision's own search
//! (the one its SADP tool uses, UDP multicast 239.255.255.250:37020) is answered by
//! Hikvision devices whatever their ONVIF setting. Neither sends a username or password.
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use vms_domain::Vendor;

use crate::net::read_datagram;

const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const ONVIF_PORT: u16 = 3702;
const SADP_PORT: u16 = 37020;

/// A device that answered a search.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Discovered {
    /// An exact label hint, never proof of identity or permission to send a password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    /// IPv4 address of the device.
    pub address: String,
    /// Model or name, when the device told.
    pub model: Option<String>,
    /// The brand, when the answer shows it.
    pub vendor: Option<Vendor>,
}

impl std::fmt::Debug for Discovered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Discovered")
            .field("address", &self.address)
            .field("vendor", &self.vendor)
            .finish_non_exhaustive()
    }
}

fn onvif_probe(id: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
<e:Envelope xmlns:e=\"http://www.w3.org/2003/05/soap-envelope\" \
xmlns:w=\"http://schemas.xmlsoap.org/ws/2004/08/addressing\" \
xmlns:d=\"http://schemas.xmlsoap.org/ws/2005/04/discovery\" \
xmlns:dn=\"http://www.onvif.org/ver10/network/wsdl\">\
<e:Header><w:MessageID>uuid:{id}</w:MessageID>\
<w:To e:mustUnderstand=\"true\">urn:schemas-xmlsoap-org:ws:2005:04:discovery</w:To>\
<w:Action e:mustUnderstand=\"true\">http://schemas.xmlsoap.org/ws/2005/04/discovery/Probe</w:Action>\
</e:Header><e:Body><d:Probe><d:Types>dn:NetworkVideoTransmitter</d:Types></d:Probe></e:Body>\
</e:Envelope>"
    )
}

fn sadp_probe(id: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><Probe><Uuid>{id}</Uuid><Types>inquiry</Types></Probe>"
    )
}

/// Text of the first element called `name`, with or without a namespace prefix.
fn element<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = xml;
    while let Some(lt) = rest.find('<') {
        rest = &rest[lt + 1..];
        let gt = rest.find('>')?;
        let tag = rest[..gt].split_whitespace().next().unwrap_or_default();
        let local = tag.rsplit(':').next().unwrap_or(tag);
        if !tag.starts_with('/') && local == name {
            let text = &rest[gt + 1..];
            return Some(text[..text.find('<')?].trim());
        }
    }
    None
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = text.get(i + 1..i + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn brand_in(text: &str) -> Option<Vendor> {
    let text = text.to_ascii_lowercase();
    if text.contains("hikvision") || text.contains("hiwatch") || text.contains("hilook") {
        Some(Vendor::Hikvision)
    } else if text.contains("imou") {
        Some(Vendor::Imou)
    } else if text.contains("dahua") {
        Some(Vendor::Dahua)
    } else if text.contains("ezviz") {
        Some(Vendor::Ezviz)
    } else {
        None
    }
}

/// What an ONVIF `ProbeMatches` answer tells: the first IPv4 address among its service
/// addresses, and the model and brand from its scopes.
pub fn parse_onvif(xml: &str) -> Option<Discovered> {
    let address = element(xml, "XAddrs")?
        .split_whitespace()
        .filter_map(|url| {
            let host = url.split("://").nth(1)?.split('/').next()?;
            let host = host.split(':').next()?;
            host.parse::<Ipv4Addr>().ok()
        })
        .next()?
        .to_string();
    let scopes = element(xml, "Scopes").unwrap_or_default();
    let scope = |key: &str| {
        scopes
            .split_whitespace()
            .find_map(|s| s.split_once(&format!("onvif.org/{key}/")).map(|(_, v)| v))
            .map(percent_decode)
            .filter(|v| !v.is_empty())
    };
    let (name, hardware) = (scope("name"), scope("hardware"));
    Some(Discovered {
        serial: None,
        address,
        vendor: brand_in(&percent_decode(scopes)),
        model: hardware
            .or(name)
            .as_deref()
            .and_then(crate::probe::clean_reported),
    })
}

/// What an answer to Hikvision's search tells.
pub fn parse_sadp(xml: &str) -> Option<Discovered> {
    let address = element(xml, "IPv4Address")?
        .parse::<Ipv4Addr>()
        .ok()?
        .to_string();
    Some(Discovered {
        serial: element(xml, "DeviceSN")
            .map(str::trim)
            .filter(|s| vms_domain::validate_device_serial(s).is_ok())
            .map(str::to_ascii_uppercase),
        address,
        model: element(xml, "DeviceDescription").and_then(crate::probe::clean_reported),
        vendor: Some(Vendor::Hikvision),
    })
}

/// Keep conflicting identities separate so the operator can resolve them.
pub fn merge(list: &mut Vec<Discovered>, found: Discovered) {
    match list.iter_mut().find(|d| {
        d.address == found.address
            && d.vendor.zip(found.vendor).is_none_or(|(a, b)| a == b)
            && d.serial
                .as_ref()
                .zip(found.serial.as_ref())
                .is_none_or(|(a, b)| a.eq_ignore_ascii_case(b))
    }) {
        Some(known) => {
            if known.serial.is_none() {
                known.serial = found.serial;
            }
            known.vendor = known.vendor.or(found.vendor);
            if known.model.is_none() {
                known.model = found.model;
            }
        }
        None => list.push(found),
    }
}

/// Asks the local network who is there and collects answers for `wait`. Blocking: run it
/// off the UI thread. Fails only when no probe could be sent at all.
pub fn discover(wait: Duration) -> std::io::Result<Vec<Discovered>> {
    let id = uuid::Uuid::new_v4().hyphenated().to_string();
    let step = Some(Duration::from_millis(150));
    let onvif = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|s| {
        s.set_read_timeout(step)?;
        s.send_to(
            onvif_probe(&id).as_bytes(),
            SocketAddr::from((GROUP, ONVIF_PORT)),
        )?;
        Ok(s)
    });
    // Hikvision devices answer to the group, so the socket listens on the search port.
    let sadp = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, SADP_PORT)).and_then(|s| {
        s.set_read_timeout(step)?;
        s.join_multicast_v4(&GROUP, &Ipv4Addr::UNSPECIFIED)?;
        s.send_to(
            sadp_probe(&id).as_bytes(),
            SocketAddr::from((GROUP, SADP_PORT)),
        )?;
        Ok(s)
    });
    if let (Err(e), Err(_)) = (&onvif, &sadp) {
        return Err(std::io::Error::new(e.kind(), e.to_string()));
    }
    let mut list = Vec::new();
    let mut buf = vec![0u8; 16 * 1024];
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        if let Ok(socket) = &onvif
            && let Ok((n, _)) = read_datagram(socket, &mut buf)
            && let Some(found) = parse_onvif(&String::from_utf8_lossy(&buf[..n]))
        {
            merge(&mut list, found);
        }
        if let Ok(socket) = &sadp
            && let Ok((n, _)) = read_datagram(socket, &mut buf)
        {
            let text = String::from_utf8_lossy(&buf[..n]);
            // The probe itself comes back from the group; it carries no address.
            if let Some(found) = parse_sadp(&text) {
                merge(&mut list, found);
            }
        }
    }
    list.sort_by_key(|d| d.address.parse::<Ipv4Addr>().map(u32::from).unwrap_or(0));
    Ok(list)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const ONVIF: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<SOAP-ENV:Envelope xmlns:SOAP-ENV="http://www.w3.org/2003/05/soap-envelope" xmlns:d="http://schemas.xmlsoap.org/ws/2005/04/discovery">
<SOAP-ENV:Body><d:ProbeMatches><d:ProbeMatch>
<d:Types>dn:NetworkVideoTransmitter</d:Types>
<d:Scopes>onvif://www.onvif.org/type/video_encoder onvif://www.onvif.org/hardware/DH-XVR1A08 onvif://www.onvif.org/name/Dahua%20XVR onvif://www.onvif.org/location/</d:Scopes>
<d:XAddrs>http://[fe80::1]/onvif/device_service http://192.168.1.108:8080/onvif/device_service</d:XAddrs>
<d:MetadataVersion>1</d:MetadataVersion>
</d:ProbeMatch></d:ProbeMatches></SOAP-ENV:Body></SOAP-ENV:Envelope>"#;

    const SADP: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<ProbeMatch><Uuid>1</Uuid><Types>inquiry</Types><DeviceType>123</DeviceType>
<DeviceDescription>DS-7608NI-K2</DeviceDescription><DeviceSN>DS-7608NI-K20820</DeviceSN>
<IPv4Address>192.168.1.64</IPv4Address><HttpPort>80</HttpPort></ProbeMatch>"#;

    #[test]
    fn an_onvif_answer_gives_the_ipv4_address_model_and_brand() {
        let found = parse_onvif(ONVIF).unwrap();
        assert_eq!(found.address, "192.168.1.108");
        assert_eq!(found.model.as_deref(), Some("DH-XVR1A08"));
        assert_eq!(found.vendor, Some(Vendor::Dahua));
        assert!(parse_onvif("<d:Probe><d:Types>x</d:Types></d:Probe>").is_none());
    }

    #[test]
    fn a_hikvision_answer_gives_the_address_and_model() {
        let found = parse_sadp(SADP).unwrap();
        assert_eq!(found.serial.as_deref(), Some("DS-7608NI-K20820"));
        assert!(!format!("{found:?}").contains("DS-7608NI-K20820"));
        assert!(
            parse_sadp(&SADP.replace("DS-7608NI-K20820", "invalid@sn"))
                .unwrap()
                .serial
                .is_none()
        );
        assert_eq!(found.address, "192.168.1.64");
        assert_eq!(found.model.as_deref(), Some("DS-7608NI-K2"));
        assert_eq!(found.vendor, Some(Vendor::Hikvision));
        assert!(parse_sadp(&sadp_probe("1")).is_none());
    }

    #[test]
    fn answers_for_one_address_merge_into_one_row() {
        let mut list = Vec::new();
        merge(
            &mut list,
            Discovered {
                serial: None,
                address: "192.168.1.64".into(),
                model: None,
                vendor: None,
            },
        );
        merge(&mut list, parse_sadp(SADP).unwrap());
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].vendor, Some(Vendor::Hikvision));
        assert_eq!(list[0].model.as_deref(), Some("DS-7608NI-K2"));
        assert_eq!(list[0].serial.as_deref(), Some("DS-7608NI-K20820"));
        merge(
            &mut list,
            parse_sadp(&SADP.replace("DS-7608NI-K20820", "B12345678")).unwrap(),
        );
        assert_eq!(list.len(), 2);
        merge(
            &mut list,
            parse_onvif(&ONVIF.replace("192.168.1.108", "192.168.1.64")).unwrap(),
        );
        assert_eq!(list.len(), 3);
    }

    #[test]
    fn element_text_is_found_with_or_without_a_prefix() {
        assert_eq!(element("<a:Name x=\"1\"> hi </a:Name>", "Name"), Some("hi"));
        assert_eq!(element("<Name>hi</Name>", "Name"), Some("hi"));
        assert_eq!(element("<Names>no</Names>", "Name"), None);
        assert_eq!(element("</Name><Name>yes</Name>", "Name"), Some("yes"));
    }
}
