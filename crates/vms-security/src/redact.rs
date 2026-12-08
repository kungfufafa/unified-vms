const SENSITIVE_KEYS: [&str; 9] = [
    "password=",
    "passwd=",
    "pwd=",
    "pass=",
    "passphrase=",
    "token=",
    "secret=",
    "auth=",
    "apikey=",
];

fn is_value_end(b: u8) -> bool {
    matches!(
        b,
        b'&' | b' ' | b'"' | b'\'' | b';' | b',' | b'\n' | b'\r' | b'\t' | b'>' | b'<'
    )
}

fn is_authority_end(b: u8) -> bool {
    matches!(
        b,
        b'/' | b'?' | b'#' | b' ' | b'"' | b'\'' | b'\n' | b'\r' | b'\t' | b'>' | b'<'
    )
}

/// Remove user-info from every `scheme://user:pass@host` and mask sensitive query values.
/// Applied to every log line, diagnostic and error shown to users.
pub fn redact_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if text[i..].starts_with("://") {
            out.push_str("://");
            i += 3;
            let start = i;
            let mut end = start;
            while end < bytes.len() && !is_authority_end(bytes[end]) {
                end += 1;
            }
            let authority = &text[start..end];
            match authority.rfind('@') {
                Some(at) => {
                    out.push_str("***@");
                    out.push_str(&authority[at + 1..]);
                }
                None => out.push_str(authority),
            }
            i = end;
            continue;
        }
        let lower = text[i..]
            .get(..12)
            .unwrap_or(&text[i..])
            .to_ascii_lowercase();
        let key = SENSITIVE_KEYS
            .iter()
            .find(|k| lower.starts_with(*k) && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()));
        if let Some(k) = key {
            out.push_str(&text[i..i + k.len()]);
            i += k.len();
            while i < bytes.len() && !is_value_end(bytes[i]) {
                i += 1;
            }
            out.push_str("***");
            continue;
        }
        let ch = text[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn redact_uri(uri: &str) -> String {
    if uri.starts_with("https://") {
        return "https://[redacted]".into();
    }
    redact_text(uri)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_userinfo() {
        assert_eq!(
            redact_uri("rtsp://admin:S3cr3t@10.0.0.5:554/cam/realmonitor?channel=1"),
            "rtsp://***@10.0.0.5:554/cam/realmonitor?channel=1"
        );
        assert_eq!(redact_uri("rtsp://10.0.0.5/x"), "rtsp://10.0.0.5/x");
    }

    #[test]
    fn masks_query_and_text_secrets() {
        let s = redact_text("GET http://h/a?user=x&password=abc&ok=1 failed; Pwd=zz");
        assert!(!s.contains("abc") && !s.contains("zz"), "{s}");
        assert!(s.contains("ok=1"));
        assert_eq!(redact_text("passwords are hidden"), "passwords are hidden");
    }

    #[test]
    fn masks_passphrases() {
        assert_eq!(
            redact_text("export failed passphrase=ABCDE-FGHJK-MNPQR-STVWX-YZ012 secrets=4"),
            "export failed passphrase=*** secrets=4"
        );
        assert_eq!(redact_text("Passphrase=hunter2&x=1"), "Passphrase=***&x=1");
        assert_eq!(redact_text("passphrases differ"), "passphrases differ");
    }

    #[test]
    fn handles_unicode_and_at_in_password() {
        let s = redact_text("gagal rtsp://adm:p@ss@kamera.lokal/ — coba lagi");
        assert_eq!(s, "gagal rtsp://***@kamera.lokal/ — coba lagi");
    }
}
