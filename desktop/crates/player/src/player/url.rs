//! Media URL sanitising, load requests and HTTP header parsing.

use super::*;

pub fn sanitize_media_url(raw: &str) -> String {
    let without_query = match raw.find('?') {
        Some(idx) => &raw[..idx],
        None => raw,
    };
    let without_hash = match without_query.find('#') {
        Some(idx) => &without_query[..idx],
        None => without_query,
    };
    if let Some(pos) = without_hash.find("://") {
        let scheme = &without_hash[..pos + 3];
        let rest = &without_hash[pos + 3..];
        if let Some(at_idx) = rest.find('@') {
            format!("{scheme}{}", &rest[at_idx + 1..])
        } else {
            without_hash.to_string()
        }
    } else {
        without_hash.to_string()
    }
}

/// Options for a load request.
#[derive(Debug, Clone, Default)]
pub struct LoadRequest {
    pub url: String,
    pub headers: Vec<String>,
    pub start_position: Option<f64>,
    pub(super) credentials_changed: bool,
}

impl LoadRequest {
    pub(super) fn replace_bearer(&mut self, previous: &str, updated: &str) -> bool {
        let Some(header) = self.headers.iter_mut().find(|line| {
            line.split_once(':').is_some_and(|(name, value)| {
                name.eq_ignore_ascii_case("authorization")
                    && value.trim().strip_prefix("Bearer ") == Some(previous)
            })
        }) else {
            return false;
        };
        *header = format!("Authorization: Bearer {updated}");
        self.credentials_changed = true;
        true
    }
}

pub fn parse_header(value: &str) -> Result<String> {
    let value = value.trim();
    if value.is_empty() || !value.contains(':') {
        return Err(PlayerError::InvalidArgument(format!(
            "HTTP header must use 'Name: value' format, got {value:?}"
        )));
    }
    Ok(value.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_only_the_matching_stream_bearer_for_the_next_range_open() {
        let mut request = LoadRequest {
            headers: vec![
                "authorization: Bearer before".into(),
                "X-Test: before".into(),
            ],
            ..Default::default()
        };
        assert!(!request.replace_bearer("different", "after"));
        assert!(!request.credentials_changed);
        assert!(request.replace_bearer("before", "after"));
        assert!(request.credentials_changed);
        assert_eq!(
            request.headers,
            ["Authorization: Bearer after", "X-Test: before"]
        );
        assert!(!request.replace_bearer("before", "older"));
    }

    /// A rotation moves the token and nothing else.
    ///
    /// `issue_load` hands these very lines to `http-header-fields` when a seek reopens the
    /// stream, so a session line dropped here would silently unbind every range the reopened
    /// position books - the case the desktop's session header exists to prevent.
    #[test]
    fn rotating_the_stream_bearer_leaves_the_playback_session_in_place() {
        let mut request = LoadRequest {
            headers: vec![
                "Authorization: Bearer before".into(),
                "X-Playback-Session-Id: 0e9d3f1a-2b4c-4d5e-8f90-112233445566".into(),
            ],
            ..Default::default()
        };
        assert!(request.replace_bearer("before", "after"));
        assert_eq!(
            request.headers,
            [
                "Authorization: Bearer after",
                "X-Playback-Session-Id: 0e9d3f1a-2b4c-4d5e-8f90-112233445566"
            ]
        );
    }
}
