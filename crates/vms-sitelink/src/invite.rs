use crate::{CertPin, Code};
use std::net::SocketAddr;

const PREFIX: &str = "sitelink://v1/";

/// Everything a shop's agent needs to pair over TLS, in one string a shop can scan:
/// `sitelink://v1/<hub agent address>/<fingerprint>/<code>`. None of the three parts
/// holds a `/` or whitespace. Nothing in it is secret, and its code works once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    /// The hub's agent address, which the shop dials.
    pub hub_agent: SocketAddr,
    pub pin: CertPin,
    pub code: Code,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "an invite is {PREFIX}<hub agent address>/<hub fingerprint>/<pairing code>, as the owner's Add shop dialog shows it"
)]
pub struct InvalidInvite;

impl Invite {
    pub fn encode(&self) -> String {
        format!(
            "{PREFIX}{}/{}/{}",
            self.hub_agent,
            self.pin.as_str(),
            self.code.as_str()
        )
    }

    /// Parsing ignores surrounding whitespace, and refuses whitespace inside, another
    /// version, and anything but exactly three parts that each parse.
    pub fn parse(s: &str) -> Result<Self, InvalidInvite> {
        let parts = s.trim().strip_prefix(PREFIX).ok_or(InvalidInvite)?;
        if parts.contains(char::is_whitespace) {
            return Err(InvalidInvite);
        }
        let mut parts = parts.split('/');
        let (Some(hub_agent), Some(pin), Some(code), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(InvalidInvite);
        };
        Ok(Self {
            hub_agent: hub_agent.parse().map_err(|_| InvalidInvite)?,
            pin: CertPin::parse(pin).map_err(|_| InvalidInvite)?,
            code: Code::parse(code).map_err(|_| InvalidInvite)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIN: &str = "3f1c9a0e3f1c9a0e3f1c9a0e3f1c9a0e3f1c9a0e3f1c9a0e3f1c9a0e3f1c9a0e";
    const CODE: &str = "K7Q2M9XD";

    fn invite(hub_agent: &str) -> Invite {
        Invite {
            hub_agent: hub_agent.parse().expect("valid address"),
            pin: CertPin::parse(PIN).expect("valid fingerprint"),
            code: Code::parse(CODE).expect("valid code"),
        }
    }

    #[test]
    fn an_invite_encodes_its_hub_fingerprint_and_code_and_parses_back() {
        for (hub_agent, encoded) in [
            (
                "203.0.113.7:7700",
                format!("sitelink://v1/203.0.113.7:7700/{PIN}/{CODE}"),
            ),
            (
                "[2001:db8::1]:7700",
                format!("sitelink://v1/[2001:db8::1]:7700/{PIN}/{CODE}"),
            ),
        ] {
            let invite = invite(hub_agent);
            assert_eq!(invite.encode(), encoded);
            assert_eq!(Invite::parse(&encoded), Ok(invite));
        }
    }

    #[test]
    fn parsing_ignores_whitespace_around_an_invite() {
        let encoded = format!(" \tsitelink://v1/203.0.113.7:7700/{PIN}/{CODE}\r\n");
        assert_eq!(Invite::parse(&encoded), Ok(invite("203.0.113.7:7700")));
    }

    #[test]
    fn parsing_refuses_anything_but_one_v1_invite_of_three_valid_parts() {
        let hub = "203.0.113.7:7700";
        for bad in [
            format!("https://v1/{hub}/{PIN}/{CODE}"),
            format!("sitelink://{hub}/{PIN}/{CODE}"),
            format!("sitelink://v2/{hub}/{PIN}/{CODE}"),
            format!("SITELINK://V1/{hub}/{PIN}/{CODE}"),
            format!("sitelink://v1/{hub}/{PIN}"),
            format!("sitelink://v1/{hub}/{PIN}/{CODE}/{CODE}"),
            format!("sitelink://v1/{hub}/{PIN}/{CODE}/"),
            format!("sitelink://v1/{hub}//{CODE}"),
            format!("sitelink://v1//{PIN}/{CODE}"),
            format!("sitelink://v1/{hub}/{PIN}/"),
            format!("sitelink://v1/203.0.113.7/{PIN}/{CODE}"),
            format!("sitelink://v1/hub.example:7700/{PIN}/{CODE}"),
            format!("sitelink://v1/{hub}/{}/{CODE}", &PIN[1..]),
            format!("sitelink://v1/{hub}/{}/{CODE}", PIN.replace('f', "g")),
            format!("sitelink://v1/{hub}/{PIN}/K7Q2M9X0"),
            format!("sitelink://v1/{hub}/{PIN}/K7Q2M9X"),
            format!("sitelink://v1/{hub}/{PIN}/ {CODE}"),
            format!("sitelink://v1/{hub} /{PIN}/{CODE}"),
            String::new(),
        ] {
            assert_eq!(Invite::parse(&bad), Err(InvalidInvite), "{bad:?}");
        }
    }
}
