//! Sign-in challenges and answers for HTTP (ISAPI, CGI) and RTSP.
//!
//! HTTP answers follow RFC 2617 with MD5 or MD5-sess and `qop=auth` when offered. RTSP
//! answers mirror GStreamer's rtspsrc 1.28 exactly (RFC 2069 form: MD5, no qop, nc or
//! cnonce, realm, nonce and opaque of the last Digest challenge), so an RTSP check that
//! passes means live view will sign in too.
//!
//! Values echoed back to the device must not contain quotes, backslashes or control
//! characters; such challenges are refused instead of answered.

use md5::{Digest, Md5};
use vms_domain::{DeviceProblem, VmsError, VmsResult};
use vms_security::DeviceCredential;

/// One challenge of a `WWW-Authenticate` header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Challenge {
    /// Scheme in lowercase, for example `digest` or `basic`.
    pub scheme: String,
    /// Parameters in order, names in lowercase, quoted values unescaped.
    pub params: Vec<(String, String)>,
}

impl Challenge {
    /// The first parameter called `name` (lowercase).
    pub(crate) fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    pub(crate) fn is_digest(&self) -> bool {
        self.scheme == "digest"
    }

    pub(crate) fn is_basic(&self) -> bool {
        self.scheme == "basic"
    }

    /// Digest algorithm in uppercase; MD5 when the challenge names none.
    pub(crate) fn algorithm(&self) -> String {
        self.param("algorithm")
            .unwrap_or("MD5")
            .to_ascii_uppercase()
    }

    /// `stale=true`: the nonce expired; the credentials themselves may be right.
    pub(crate) fn is_stale(&self) -> bool {
        self.param("stale")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    }
}

/// Every challenge in the given `WWW-Authenticate` header values. One value may hold
/// several challenges (`Basic realm="a", Digest realm="b", nonce="c"`). Parameters that come
/// before any scheme in a value are dropped.
pub(crate) fn parse_challenges<'a>(values: impl IntoIterator<Item = &'a str>) -> Vec<Challenge> {
    let mut out: Vec<Challenge> = Vec::new();
    for value in values {
        let mut current: Option<usize> = None;
        let mut rest = value;
        loop {
            rest = rest.trim_start_matches(|c: char| c == ',' || c.is_ascii_whitespace());
            if rest.is_empty() {
                break;
            }
            let end = rest
                .find(|c: char| matches!(c, ',' | '=' | '"') || c.is_ascii_whitespace())
                .unwrap_or(rest.len());
            if end == 0 {
                // A stray quote or '=': skip it (and a quoted string after it) and go on.
                let skip = if rest.starts_with('"') {
                    read_value(rest).1
                } else {
                    &rest[1..]
                };
                rest = skip;
                continue;
            }
            let token = &rest[..end];
            let after = rest[end..].trim_start_matches([' ', '\t']);
            if let Some(raw) = after.strip_prefix('=') {
                let (value, remaining) = read_value(raw.trim_start_matches([' ', '\t']));
                if let Some(challenge) = current.and_then(|i| out.get_mut(i)) {
                    challenge.params.push((token.to_ascii_lowercase(), value));
                }
                rest = remaining;
            } else {
                out.push(Challenge {
                    scheme: token.to_ascii_lowercase(),
                    params: Vec::new(),
                });
                current = Some(out.len() - 1);
                rest = after;
            }
        }
    }
    out
}

/// A parameter value (quoted string with backslash escapes, or token) and the text after it.
fn read_value(s: &str) -> (String, &str) {
    if let Some(quoted) = s.strip_prefix('"') {
        let mut value = String::new();
        let mut chars = quoted.char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '\\' => {
                    if let Some((_, escaped)) = chars.next() {
                        value.push(escaped);
                    }
                }
                '"' => return (value, &quoted[i + 1..]),
                c => value.push(c),
            }
        }
        (value, "")
    } else {
        let end = s
            .find(|c: char| c == ',' || c.is_ascii_whitespace())
            .unwrap_or(s.len());
        (s[..end].to_string(), &s[end..])
    }
}

/// Lowercase hex MD5 of `parts` joined by ':', hashed piece by piece so the password is
/// never copied into a joined string.
pub(crate) fn md5_hex(parts: &[&str]) -> String {
    let mut hasher = Md5::new();
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            hasher.update(b":");
        }
        hasher.update(part.as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// Whether an HTTP answer can use this challenge: Digest with MD5 or MD5-sess, a nonce, and
/// `qop=auth` or no qop.
pub(crate) fn http_digest_usable(challenge: &Challenge) -> bool {
    challenge.is_digest()
        && matches!(challenge.algorithm().as_str(), "MD5" | "MD5-SESS")
        && challenge.param("nonce").is_some()
        && challenge.param("qop").is_none_or(|qop| {
            qop.split(',')
                .any(|q| q.trim().eq_ignore_ascii_case("auth"))
        })
}

/// `Authorization` value answering an HTTP Digest challenge (RFC 2617: MD5 or MD5-sess,
/// `qop=auth` with nonce count 1 when the device offers qop). The caller checks the
/// challenge with [`http_digest_usable`].
pub(crate) fn http_digest(
    challenge: &Challenge,
    method: &str,
    uri: &str,
    cred: &DeviceCredential,
    cnonce: &str,
) -> VmsResult<String> {
    check_username(&cred.username, false)?;
    let realm = echoable(challenge.param("realm").unwrap_or(""))?;
    let nonce = echoable(challenge.param("nonce").ok_or_else(incomplete)?)?;
    let opaque = challenge.param("opaque").map(echoable).transpose()?;
    let uri = echoable(uri)?;
    let algorithm = challenge.algorithm();
    let nc = "00000001";
    let mut ha1 = md5_hex(&[&cred.username, realm, cred.password.expose()]);
    if algorithm == "MD5-SESS" {
        ha1 = md5_hex(&[&ha1, nonce, cnonce]);
    }
    let ha2 = md5_hex(&[method, uri]);
    let algorithm_token = if algorithm == "MD5-SESS" {
        "MD5-sess"
    } else {
        "MD5"
    };
    let mut header = format!(
        "Digest username=\"{}\", realm=\"{realm}\", nonce=\"{nonce}\", uri=\"{uri}\", algorithm={algorithm_token}",
        cred.username
    );
    let response = if challenge.param("qop").is_some() {
        header.push_str(&format!(", qop=auth, nc={nc}, cnonce=\"{cnonce}\""));
        md5_hex(&[&ha1, nonce, nc, cnonce, "auth", &ha2])
    } else {
        md5_hex(&[&ha1, nonce, &ha2])
    };
    header.push_str(&format!(", response=\"{response}\""));
    if let Some(opaque) = opaque {
        header.push_str(&format!(", opaque=\"{opaque}\""));
    }
    Ok(header)
}

/// A fresh client nonce for an HTTP Digest answer.
pub(crate) fn new_cnonce() -> String {
    format!("{:016x}", rand::random::<u64>())
}

/// `Authorization` value for HTTP Basic (RFC 7617). Only for HTTPS: Basic merely encodes
/// the password.
pub(crate) fn basic(cred: &DeviceCredential) -> VmsResult<String> {
    check_username(&cred.username, true)?;
    Ok(format!(
        "Basic {}",
        base64(&[
            cred.username.as_bytes(),
            b":",
            cred.password.expose().as_bytes()
        ])
    ))
}

/// `Authorization` value for an RTSP request, built exactly like rtspsrc 1.28 does
/// (`add_auth_header` in gstrtspconnection.c): realm, nonce and opaque of the last Digest
/// challenge, `response = MD5(HA1:nonce:HA2)`, no algorithm, qop, nc or cnonce, and the
/// request URI exactly as sent.
///
/// Refuses, without producing credentials, when live view couldn't sign in: only Basic
/// offered (rtspsrc would send the password readable), or a Digest variant other than MD5.
pub(crate) fn rtsp_digest(
    challenges: &[Challenge],
    method: &str,
    uri: &str,
    cred: &DeviceCredential,
) -> VmsResult<String> {
    let Some(last) = challenges.iter().rev().find(|c| c.is_digest()) else {
        let detail = if challenges.iter().any(Challenge::is_basic) {
            "the video port only offers Basic sign-in"
        } else {
            "the video port asks for a sign-in method live view can't answer"
        };
        return Err(VmsError::device(DeviceProblem::UnsupportedAuth, detail));
    };
    // rtspsrc answers MD5 whatever the challenge says. That only works when the challenge
    // is MD5, or another MD5 challenge carries the same realm and nonce.
    let plain_md5 = |c: &Challenge| c.is_digest() && c.algorithm() == "MD5";
    let same_nonce_md5 = challenges.iter().any(|c| {
        plain_md5(c)
            && c.param("realm") == last.param("realm")
            && c.param("nonce") == last.param("nonce")
    });
    if !plain_md5(last) && !same_nonce_md5 {
        return Err(VmsError::device(
            DeviceProblem::UnsupportedAuth,
            format!(
                "the video port asks for {} digest; live view only answers MD5",
                token_for_detail(&last.algorithm())
            ),
        ));
    }
    check_username(&cred.username, true)?;
    let (Some(realm), Some(nonce)) = (last.param("realm"), last.param("nonce")) else {
        return Err(incomplete());
    };
    let realm = echoable(realm)?;
    let nonce = echoable(nonce)?;
    let uri = echoable(uri)?;
    let ha1 = md5_hex(&[&cred.username, realm, cred.password.expose()]);
    let ha2 = md5_hex(&[method, uri]);
    let response = md5_hex(&[&ha1, nonce, &ha2]);
    let mut header = format!(
        "Digest username=\"{}\", realm=\"{realm}\", nonce=\"{nonce}\", uri=\"{uri}\", response=\"{response}\"",
        cred.username
    );
    if let Some(opaque) = last.param("opaque") {
        header.push_str(&format!(", opaque=\"{}\"", echoable(opaque)?));
    }
    Ok(header)
}

/// A device value that may be echoed inside a quoted string as it is.
fn echoable(value: &str) -> VmsResult<&str> {
    if value
        .chars()
        .any(|c| c.is_control() || c == '"' || c == '\\')
    {
        return Err(VmsError::device(
            DeviceProblem::Other,
            "the device sent a sign-in challenge with characters that can't be answered safely",
        ));
    }
    Ok(value)
}

/// Usernames go into quoted strings (Digest) or before a ':' (Basic, and rtspsrc refuses
/// Digest usernames with ':' too). An empty one could only fail, using up one of the
/// device's tries.
fn check_username(username: &str, no_colon: bool) -> VmsResult<()> {
    if username.is_empty() {
        return Err(VmsError::Validation("the username is required".into()));
    }
    if username
        .chars()
        .any(|c| c.is_control() || c == '"' || c == '\\' || (no_colon && c == ':'))
    {
        let what = if no_colon {
            "the username can't contain quotes, backslashes, colons or control characters"
        } else {
            "the username can't contain quotes, backslashes or control characters"
        };
        return Err(VmsError::Validation(what.into()));
    }
    Ok(())
}

fn incomplete() -> VmsError {
    VmsError::device(
        DeviceProblem::Other,
        "the device sent an incomplete sign-in challenge",
    )
}

/// A device-chosen token, shortened and limited to safe characters for an error detail.
pub(crate) fn token_for_detail(token: &str) -> String {
    token
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(40)
        .collect()
}

/// Standard base64 with padding (RFC 4648) of the concatenated `parts`.
fn base64(parts: &[&[u8]]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let sextet = |n: u32, shift: u32| char::from(ALPHABET[((n >> shift) & 63) as usize]);
    let mut bytes = parts.iter().flat_map(|p| p.iter().copied());
    let mut out = String::new();
    while let Some(a) = bytes.next() {
        let b = bytes.next();
        let c = b.and_then(|_| bytes.next());
        let n = (u32::from(a) << 16) | (u32::from(b.unwrap_or(0)) << 8) | u32::from(c.unwrap_or(0));
        out.push(sextet(n, 18));
        out.push(sextet(n, 12));
        out.push(if b.is_some() { sextet(n, 6) } else { '=' });
        out.push(if c.is_some() { sextet(n, 0) } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(value: &str) -> Challenge {
        let mut all = parse_challenges([value]);
        assert_eq!(all.len(), 1, "{value}");
        all.remove(0)
    }

    #[test]
    fn parses_quoted_and_token_params() {
        let c = one(r#"Digest realm="Login to 4M0", qop="auth", nonce="abc,def", opaque=xyz"#);
        assert_eq!(c.scheme, "digest");
        assert_eq!(c.param("realm"), Some("Login to 4M0"));
        assert_eq!(c.param("qop"), Some("auth"));
        assert_eq!(c.param("nonce"), Some("abc,def"));
        assert_eq!(c.param("opaque"), Some("xyz"));
        assert_eq!(c.algorithm(), "MD5");
        let escaped = one(r#"Digest realm="a \"b\" \\c", NONCE = "n",Stale=TRUE"#);
        assert_eq!(escaped.param("realm"), Some(r#"a "b" \c"#));
        assert_eq!(escaped.param("nonce"), Some("n"));
        assert!(escaped.is_stale());
    }

    #[test]
    fn parses_several_challenges_in_one_or_many_headers() {
        let both = parse_challenges([
            r#"Basic realm="IP Camera", Digest realm="IP Camera", nonce="n1", algorithm=MD5"#,
        ]);
        assert_eq!(both.len(), 2);
        assert!(both[0].is_basic());
        assert_eq!(both[0].param("realm"), Some("IP Camera"));
        assert!(both[1].is_digest());
        assert_eq!(both[1].param("nonce"), Some("n1"));

        let headers = parse_challenges([
            r#"Digest realm="r", nonce="n2", algorithm=SHA-256, qop="auth""#,
            "Negotiate",
            r#"Digest realm="r", nonce="n3""#,
            "Bearer abc123==",
        ]);
        let schemes: Vec<&str> = headers.iter().map(|c| c.scheme.as_str()).collect();
        assert_eq!(schemes, ["digest", "negotiate", "digest", "bearer"]);
        assert_eq!(headers[0].algorithm(), "SHA-256");
        assert_eq!(headers[2].param("nonce"), Some("n3"));

        // Garbage never panics and parameters without a scheme are dropped.
        assert!(parse_challenges([r#"realm="x", "unterminated"#]).is_empty());
        assert!(parse_challenges(["", " , ,", "=", "\""]).is_empty());
    }

    #[test]
    fn rfc2617_vector_with_qop() {
        // RFC 2617 section 3.5.
        let cred = DeviceCredential::new("Mufasa", "Circle Of Life");
        let c = one(
            r#"Digest realm="testrealm@host.com", qop="auth,auth-int", nonce="dcd98b7102dd2f0e8b11d0f600bfb0c093", opaque="5ccc069c403ebaf9f0171e9517f40e41""#,
        );
        assert!(http_digest_usable(&c));
        let h = http_digest(&c, "GET", "/dir/index.html", &cred, "0a4f113b").unwrap();
        assert_eq!(
            h,
            "Digest username=\"Mufasa\", realm=\"testrealm@host.com\", \
             nonce=\"dcd98b7102dd2f0e8b11d0f600bfb0c093\", uri=\"/dir/index.html\", \
             algorithm=MD5, qop=auth, nc=00000001, cnonce=\"0a4f113b\", \
             response=\"6629fae49393a05397450978507c4ef1\", \
             opaque=\"5ccc069c403ebaf9f0171e9517f40e41\""
        );
        assert!(!h.contains("Circle Of Life"));
    }

    #[test]
    fn http_digest_without_qop_and_md5_sess() {
        let cred = DeviceCredential::new("Mufasa", "Circle Of Life");
        let plain =
            one(r#"Digest realm="testrealm@host.com", nonce="dcd98b7102dd2f0e8b11d0f600bfb0c093""#);
        let h = http_digest(&plain, "GET", "/dir/index.html", &cred, "x").unwrap();
        let ha1 = md5_hex(&["Mufasa", "testrealm@host.com", "Circle Of Life"]);
        let ha2 = md5_hex(&["GET", "/dir/index.html"]);
        let expected = md5_hex(&[&ha1, "dcd98b7102dd2f0e8b11d0f600bfb0c093", &ha2]);
        assert!(h.ends_with(&format!("response=\"{expected}\"")), "{h}");
        assert!(!h.contains("qop") && !h.contains("cnonce"));

        let sess = one(r#"Digest realm="r", nonce="n", algorithm=MD5-sess, qop="auth""#);
        assert!(http_digest_usable(&sess));
        let h = http_digest(&sess, "GET", "/x", &cred, "c").unwrap();
        let ha1 = md5_hex(&[&md5_hex(&["Mufasa", "r", "Circle Of Life"]), "n", "c"]);
        let expected = md5_hex(&[&ha1, "n", "00000001", "c", "auth", &md5_hex(&["GET", "/x"])]);
        assert!(h.contains("algorithm=MD5-sess"));
        assert!(h.contains(&format!("response=\"{expected}\"")));
    }

    #[test]
    fn http_digest_usability() {
        assert!(!http_digest_usable(&one(
            r#"Digest realm="r", nonce="n", algorithm=SHA-256"#
        )));
        assert!(!http_digest_usable(&one(
            r#"Digest realm="r", nonce="n", qop="auth-int""#
        )));
        assert!(!http_digest_usable(&one(r#"Digest realm="r""#)));
        assert!(!http_digest_usable(&one(r#"Basic realm="r""#)));
        assert!(http_digest_usable(&one(
            r#"Digest realm="r", nonce="n", qop="auth-int, auth""#
        )));
    }

    #[test]
    fn rtsp_digest_matches_rtspsrc_byte_for_byte() {
        // Pinned vector: HA1 = MD5(admin:IP Camera(C6269):Passw0rd!) = f68a3d56…,
        // HA2 = MD5(DESCRIBE:<uri>) = b5032047…, response = MD5(HA1:nonce:HA2).
        let cred = DeviceCredential::new("admin", "Passw0rd!");
        let uri = "rtsp://192.168.1.64:554/Streaming/Channels/101";
        assert_eq!(
            md5_hex(&["admin", "IP Camera(C6269)", "Passw0rd!"]),
            "f68a3d569d18cb7a087ffc80472c4a74"
        );
        assert_eq!(
            md5_hex(&["DESCRIBE", uri]),
            "b5032047f3acc3227e88a91732cc21a9"
        );
        // qop is offered but rtspsrc 1.28 ignores it, and so do we.
        let challenges = parse_challenges([
            r#"Digest realm="IP Camera(C6269)", nonce="a7f3c0e1d2b4", qop="auth", stale="FALSE""#,
        ]);
        let h = rtsp_digest(&challenges, "DESCRIBE", uri, &cred).unwrap();
        assert_eq!(
            h,
            "Digest username=\"admin\", realm=\"IP Camera(C6269)\", nonce=\"a7f3c0e1d2b4\", \
             uri=\"rtsp://192.168.1.64:554/Streaming/Channels/101\", \
             response=\"7387cb723b89b482e03627c59e43ec42\""
        );
        let with_opaque = parse_challenges([
            r#"Digest realm="IP Camera(C6269)", nonce="a7f3c0e1d2b4", opaque="op1""#,
        ]);
        let h = rtsp_digest(&with_opaque, "DESCRIBE", uri, &cred).unwrap();
        assert!(h.ends_with(", response=\"7387cb723b89b482e03627c59e43ec42\", opaque=\"op1\""));
    }

    #[test]
    fn rtsp_digest_uses_the_last_digest_challenge() {
        let cred = DeviceCredential::new("admin", "pw");
        let challenges = parse_challenges([
            r#"Basic realm="cam""#,
            r#"Digest realm="cam", nonce="first""#,
            r#"Digest realm="cam", nonce="second""#,
        ]);
        let h = rtsp_digest(&challenges, "DESCRIBE", "rtsp://h:554/x", &cred).unwrap();
        assert!(h.contains("nonce=\"second\""));
        // SHA-256 listed last but an MD5 challenge with the same nonce: rtspsrc's MD5 answer works.
        let mixed = parse_challenges([
            r#"Digest realm="cam", nonce="n", algorithm=MD5"#,
            r#"Digest realm="cam", nonce="n", algorithm=SHA-256"#,
        ]);
        assert!(rtsp_digest(&mixed, "DESCRIBE", "rtsp://h:554/x", &cred).is_ok());
    }

    #[test]
    fn rtsp_refuses_what_live_view_cant_answer() {
        let cred = DeviceCredential::new("admin", "pw");
        for headers in [
            vec![r#"Basic realm="cam""#],
            vec![r#"Digest realm="cam", nonce="n", algorithm=MD5-sess"#],
            vec![r#"Digest realm="cam", nonce="n", algorithm=SHA-256"#],
            vec![
                r#"Digest realm="cam", nonce="n1", algorithm=MD5"#,
                r#"Digest realm="cam", nonce="n2", algorithm=SHA-256"#,
            ],
            vec![],
        ] {
            let err = rtsp_digest(
                &parse_challenges(headers.clone()),
                "DESCRIBE",
                "rtsp://h:554/x",
                &cred,
            )
            .unwrap_err();
            assert_eq!(
                err.device_problem(),
                DeviceProblem::UnsupportedAuth,
                "{headers:?}"
            );
        }
        let colon = DeviceCredential::new("ad:min", "pw");
        let md5 = parse_challenges([r#"Digest realm="cam", nonce="n""#]);
        assert!(matches!(
            rtsp_digest(&md5, "DESCRIBE", "rtsp://h:554/x", &colon),
            Err(VmsError::Validation(_))
        ));
        let quote = parse_challenges([r#"Digest realm="ca\"m", nonce="n""#]);
        assert_eq!(
            rtsp_digest(&quote, "DESCRIBE", "rtsp://h:554/x", &cred)
                .unwrap_err()
                .device_problem(),
            DeviceProblem::Other
        );
        let missing_nonce = parse_challenges([r#"Digest realm="cam""#]);
        assert!(rtsp_digest(&missing_nonce, "DESCRIBE", "rtsp://h:554/x", &cred).is_err());
    }

    #[test]
    fn base64_rfc4648_vectors() {
        for (plain, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(&[plain.as_bytes()]), encoded);
        }
        let cred = DeviceCredential::new("Aladdin", "open sesame");
        assert_eq!(basic(&cred).unwrap(), "Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ==");
        assert!(basic(&DeviceCredential::new("a:b", "c")).is_err());
    }

    #[test]
    fn unusable_usernames_are_refused_before_answering() {
        let c = one(r#"Digest realm="r", nonce="n""#);
        for username in ["", "ad\"min", "ad\\min", "ad\nmin"] {
            let cred = DeviceCredential::new(username, "pw");
            assert!(matches!(
                http_digest(&c, "GET", "/a", &cred, "c"),
                Err(VmsError::Validation(_))
            ));
            assert!(matches!(
                rtsp_digest(
                    std::slice::from_ref(&c),
                    "DESCRIBE",
                    "rtsp://h:554/x",
                    &cred
                ),
                Err(VmsError::Validation(_))
            ));
        }
        // HTTP Digest takes a ':' in the username; RTSP doesn't (rtspsrc refuses it).
        let colon = DeviceCredential::new("ad:min", "pw");
        assert!(http_digest(&c, "GET", "/a", &colon, "c").is_ok());
    }
}
