//! Resolver address handling: what the form accepts and what it keeps.
//!
//! `ServiceUrlPolicy` already rejects credentials, fragments, queries and
//! public cleartext HTTP; these helpers are the thin form-specific layer the
//! three Settings callbacks share.

use adult_hub_client::{ServiceUrlPolicy, ServiceUrlValidation};

/// What the user typed without the trailing slash the API paths add.
pub(super) fn normalize_resolver_url(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

/// The normalised address a request may use, or the reason the form must show.
/// An empty input means "no video service configured", which is not an error.
pub(super) fn validate_resolver_url(raw: &str) -> Result<Option<String>, String> {
    let candidate = normalize_resolver_url(raw);
    if candidate.is_empty() {
        return Ok(None);
    }
    match ServiceUrlPolicy::inspect(&candidate, false) {
        ServiceUrlValidation::Valid(service_url) => Ok(Some(service_url.normalized)),
        ServiceUrlValidation::Invalid(error) => Err(error),
    }
}

/// The address to probe: the form value, or the saved one while the form is
/// still empty.
pub(super) fn resolver_url_or_saved(input: &str, saved: Option<String>) -> String {
    let typed = normalize_resolver_url(input);
    if typed.is_empty() {
        saved.unwrap_or_default()
    } else {
        typed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_resolver_url_trims_whitespace_and_trailing_slashes() {
        assert_eq!(
            normalize_resolver_url("  https://media.example/  "),
            "https://media.example"
        );
        assert_eq!(
            normalize_resolver_url("https://media.example///"),
            "https://media.example"
        );
        assert_eq!(
            normalize_resolver_url("https://media.example/resolver/"),
            "https://media.example/resolver"
        );
        assert_eq!(normalize_resolver_url("   "), "");
    }

    #[test]
    fn an_empty_address_is_not_a_validation_error() {
        assert_eq!(validate_resolver_url(""), Ok(None));
        assert_eq!(validate_resolver_url("   "), Ok(None));
        assert_eq!(validate_resolver_url(" / "), Ok(None));
    }

    #[test]
    fn valid_addresses_are_returned_normalised() {
        assert_eq!(
            validate_resolver_url("  https://media.example/ "),
            Ok(Some("https://media.example".into()))
        );
        // Cleartext stays available for a loopback Resolver.
        assert_eq!(
            validate_resolver_url("http://127.0.0.1:8080/"),
            Ok(Some("http://127.0.0.1:8080".into()))
        );
    }

    #[test]
    fn addresses_with_secrets_or_the_wrong_scheme_are_rejected() {
        assert!(validate_resolver_url("ftp://media.example").is_err());
        assert!(validate_resolver_url("not a url").is_err());
        assert!(validate_resolver_url("https://user:pass@media.example").is_err());
        assert!(validate_resolver_url("https://media.example/?token=secret").is_err());
        assert!(validate_resolver_url("https://media.example/#fragment").is_err());
        // Cleartext to a public host must not be accepted silently.
        assert!(validate_resolver_url("http://media.example").is_err());
    }

    #[test]
    fn the_saved_address_is_only_used_while_the_form_is_empty() {
        let saved = Some("https://saved.example".to_string());
        assert_eq!(
            resolver_url_or_saved("  https://typed.example/ ", saved.clone()),
            "https://typed.example"
        );
        assert_eq!(resolver_url_or_saved("   ", saved), "https://saved.example");
        assert_eq!(resolver_url_or_saved("", None), "");
    }
}
