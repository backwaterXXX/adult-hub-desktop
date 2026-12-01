use super::start::safe_error_category;
use adult_hub_client::{AdultHubClient, AdultHubError};
use adult_hub_storage::Session;
use std::sync::Mutex;

static AH_TOKEN_REFRESH_MUTEX: Mutex<()> = Mutex::new(());

#[derive(Debug)]
#[allow(dead_code)]
pub(crate) enum RefreshSessionError {
    SessionChanged,
    NoRefreshToken,
    Rejected,
    ClientError(String),
    RefreshFailed(String),
}

impl RefreshSessionError {
    pub(crate) fn requires_sign_in(&self) -> bool {
        matches!(self, Self::NoRefreshToken | Self::Rejected)
    }
}

pub(crate) fn same_session_account(current: &Session, expected: &Session) -> bool {
    current.server_url == expected.server_url
        && current.user_id == expected.user_id
        && current.username == expected.username
}

/// Serialize a refresh across workers so a single-use token cannot be replayed.
pub(crate) fn refresh_adult_hub_session_if_current(
    ctx: &crate::context::AppContext,
    expected: &Session,
) -> Result<Session, RefreshSessionError> {
    let _lock = AH_TOKEN_REFRESH_MUTEX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut current = ctx
        .credential_store
        .get()
        .ok()
        .flatten()
        .filter(|session| same_session_account(session, expected))
        .ok_or(RefreshSessionError::SessionChanged)?;
    if current.access_token != expected.access_token {
        return Ok(current);
    }

    let refresh_token = current
        .refresh_token
        .as_deref()
        .ok_or(RefreshSessionError::NoRefreshToken)?;
    let client = AdultHubClient::new(&current.server_url)
        .map_err(|err| RefreshSessionError::ClientError(safe_error_category(&err).into()))?;
    let refreshed = client.refresh_token(refresh_token).map_err(|err| {
        let category = safe_error_category(&err);
        crate::diagnostics::GLOBAL_LOG.w(
            "Auth",
            &format!("Adult Hub token refresh failed: category={category}"),
        );
        if matches!(err, AdultHubError::Unauthorized { status: 401, .. }) {
            RefreshSessionError::Rejected
        } else {
            RefreshSessionError::RefreshFailed(category.into())
        }
    })?;
    let previous = std::mem::replace(&mut current.access_token, refreshed.access_token);
    current.refresh_token = Some(refreshed.refresh_token);
    match ctx
        .credential_store
        .save_if_current(&previous, current.clone())
    {
        Ok(false) => return Err(RefreshSessionError::SessionChanged),
        Err(_) => {
            // The new token is active in memory even if writing the platform store failed.
            crate::diagnostics::GLOBAL_LOG.w("Auth", "Could not persist the renewed session");
        }
        Ok(true) => {}
    }
    ctx.reporter.set_auth(
        Some(current.server_url.clone()),
        Some(current.access_token.clone()),
    );
    crate::thumbnails::set_resolver_auth_token(Some(&current.access_token));
    ctx.phash_coord
        .update_auth(&current.server_url, Some(&current.access_token));

    if let Some(player) = &ctx.player {
        player.rotate_stream_bearer(&previous, &current.access_token, |url| {
            url::Url::parse(url).is_ok_and(|parsed| {
                parsed.path().contains("/api/v1/playback/stream/")
                    && client.resolve_stream_url(url).is_ok()
            })
        });
    }
    Ok(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_definitive_refresh_failure_requires_sign_in() {
        assert!(RefreshSessionError::NoRefreshToken.requires_sign_in());
        assert!(RefreshSessionError::Rejected.requires_sign_in());
        assert!(!RefreshSessionError::SessionChanged.requires_sign_in());
        assert!(!RefreshSessionError::RefreshFailed("Http".into()).requires_sign_in());
        assert!(!RefreshSessionError::RefreshFailed("Unauthorized".into()).requires_sign_in());
    }
}
