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
