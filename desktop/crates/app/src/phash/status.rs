//! Status vocabulary for phash jobs and the per-scope status key.

pub(crate) fn is_active_state(state: &str) -> bool {
    let s = state.to_ascii_lowercase();
    matches!(s.as_str(), "submitting" | "queued" | "processing")
}

pub(crate) fn is_success_state(state: &str) -> bool {
    let s = state.to_ascii_lowercase();
    matches!(s.as_str(), "done" | "completed" | "succeeded")
}

pub(crate) fn is_terminal_state(state: &str) -> bool {
    let s = state.to_ascii_lowercase();
    matches!(
        s.as_str(),
        "done" | "completed" | "succeeded" | "failed" | "cancelled"
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhashUiStatus {
    pub message: String,
    pub terminal: bool,
}

pub(crate) fn make_resolver_scope(base_url: &str, token: Option<&str>) -> String {
    let normalized_url = url::Url::parse(base_url.trim())
        .map(|url| url.to_string().trim_end_matches('/').to_string())
        .unwrap_or_else(|_| base_url.trim().trim_end_matches('/').to_ascii_lowercase());
    let account_fingerprint = token
        .filter(|token| !token.is_empty())
        .map(|token| {
            let digest = ring::digest::digest(&ring::digest::SHA256, token.as_bytes());
            digest
                .as_ref()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        })
        .unwrap_or_else(|| "unauthenticated".into());
    format!("{normalized_url}|{account_fingerprint}")
}

pub(crate) fn status_key(resolver_scope: &str, video_id: &str) -> String {
    format!("{resolver_scope}\u{1f}{video_id}")
}
