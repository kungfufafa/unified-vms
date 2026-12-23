use rand::Rng;
use std::fmt;
use std::str::FromStr;

const ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
const CODE_LEN: usize = 8;
const TOKEN_LEN: usize = 26;

/// A one-time pairing code a person types at the shop: eight characters from an
/// alphabet without 0, O, 1 or I. Parsing ignores case and surrounding whitespace.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Code(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a pairing code is {CODE_LEN} characters from 2-9 and A-Z without I and O")]
pub struct InvalidCode;

impl Code {
    pub fn parse(s: &str) -> Result<Self, InvalidCode> {
        let code = s.trim().to_ascii_uppercase();
        if code.len() == CODE_LEN && code.bytes().all(|b| ALPHABET.contains(&b)) {
            Ok(Self(code))
        } else {
            Err(InvalidCode)
        }
    }

    pub(crate) fn generate() -> Self {
        Self(random_word(CODE_LEN))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for Code {
    type Err = InvalidCode;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The secret that admits a connection to a paired site's live session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Token(String);

impl Token {
    pub(crate) fn generate() -> Self {
        Self(random_word(TOKEN_LEN))
    }

    pub(crate) fn from_wire(s: &str) -> Self {
        Self(s.to_owned())
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

fn random_word(len: usize) -> String {
    let mut rng = rand::thread_rng();
    (0..len)
        .map(|_| char::from(ALPHABET[rng.gen_range(0..ALPHABET.len())]))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ignores_case_and_surrounding_whitespace() {
        let code = Code::parse(" ab3x9kqz\n").expect("valid code");
        assert_eq!(code.as_str(), "AB3X9KQZ");
    }

    #[test]
    fn parse_rejects_ambiguous_characters_and_wrong_lengths() {
        for bad in [
            "AB3X9KQ0",
            "AB3X9KQO",
            "AB3X9KQ1",
            "AB3X9KQI",
            "AB3X9KQ",
            "AB3X9KQZZ",
            "",
        ] {
            assert_eq!(Code::parse(bad), Err(InvalidCode), "{bad:?}");
        }
    }

    #[test]
    fn generated_codes_parse_back_to_themselves() {
        for _ in 0..1000 {
            let code = Code::generate();
            assert_eq!(Code::parse(code.as_str()), Ok(code));
        }
    }
}
