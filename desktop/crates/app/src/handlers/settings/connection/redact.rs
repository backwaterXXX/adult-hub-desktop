//! Removing credentials from anything that reaches the UI or the log.

/// Diagnostic text must never carry credentials: image and stream URLs embed
/// `api_key=`, and transport errors echo the full request URL and auth headers.
pub(super) fn redact_diagnostics(text: &str) -> String {
    const SECRETS: [&str; 5] = [
        "api_key",
        "apikey",
        "access_token",
        "authorization",
        "token",
    ];
    let lowered = text.to_ascii_lowercase();
    let lowered_bytes = lowered.as_bytes();
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let key = SECRETS
            .iter()
            .find(|key| lowered_bytes[index..].starts_with(key.as_bytes()));
        let Some(key) = key else {
            out.push(bytes[index]);
            index += 1;
            continue;
        };
        out.extend_from_slice(&bytes[index..index + key.len()]);
        index += key.len();
        while index < bytes.len() && matches!(bytes[index], b' ' | b'\t') {
            out.push(bytes[index]);
            index += 1;
        }
        let value_form = index < bytes.len() && (bytes[index] == b'=' || bytes[index] == b':');
        if !value_form {
            continue;
        }
        out.push(bytes[index]);
        index += 1;
        while index < bytes.len() && matches!(bytes[index], b' ' | b'\t') {
            out.push(bytes[index]);
            index += 1;
        }
        if index >= bytes.len() {
            continue;
        }
        if matches!(bytes[index], b'"' | b'\'') {
            let quote = bytes[index];
            out.push(quote);
            index += 1;
            out.extend_from_slice(b"[redacted]");
            while index < bytes.len() && bytes[index] != quote {
                index += 1;
            }
            continue;
        }
        out.extend_from_slice(b"[redacted]");
        if key.eq_ignore_ascii_case("authorization") {
            // Authorization values may contain several space-separated parts,
            // e.g. "Bearer <token>" or "MediaBrowser Client=..., Token=...".
            // Mask the whole header value, not just its first word.
            while index < bytes.len() && !matches!(bytes[index], b',' | b';' | b'\n' | b'\r') {
                index += 1;
            }
        } else {
            while index < bytes.len()
                && !matches!(
                    bytes[index],
                    b' ' | b'\t' | b'&' | b'"' | b'\'' | b',' | b';' | b')' | b'\n' | b'\r'
                )
            {
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_never_reveal_credentials() {
        // Regression: diagnostics strings are copied into the exported log and
        // shown in the expandable Settings section, so every credential form
        // the server uses has to be masked at the source.
        let text = "GET https://media.example/api/v1/artwork/poster.jpg?tag=abc&api_key=SECRET1 failed, headers Authorization: Bearer SECRET2, token: SECRET3";
        let redacted = redact_diagnostics(text);
        assert!(!redacted.contains("SECRET1"), "{redacted}");
        assert!(!redacted.contains("SECRET2"), "{redacted}");
        assert!(!redacted.contains("SECRET3"), "{redacted}");
        // The non-secret part of the diagnosis survives.
        assert!(redacted.contains("https://media.example/api/v1/artwork/poster.jpg"));
        assert!(redacted.contains("failed"), "{redacted}");
    }

    #[test]
    fn diagnostics_leave_plain_words_untouched() {
        let text = "Adult Hub server: connected (3 libraries), no token required";
        assert_eq!(redact_diagnostics(text), text);
    }

    #[test]
    fn diagnostics_redact_credentials_after_multibyte_text() {
        let text = "Błąd: stream failed · api_key=SECRET4";
        let redacted = redact_diagnostics(text);
        assert!(!redacted.contains("SECRET4"), "{redacted}");
        assert!(redacted.contains("Błąd: stream failed"), "{redacted}");
    }
}
