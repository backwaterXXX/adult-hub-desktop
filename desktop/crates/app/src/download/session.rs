//! Keeping the saved Adult Hub session usable while downloads are queued.

use super::start::safe_error_category;
use std::sync::Mutex;

static AH_TOKEN_REFRESH_MUTEX: Mutex<()> = Mutex::new(());

#[derive(Debug)]
#[allow(dead_code)]
pub(crate) enum RefreshSessionError {
    NoSessionOrToken,
    ClientError(String),
    RefreshFailed(String),
    PersistenceFailed(String),
}

/// Synchronously refreshes the Adult Hub session if the token has not already been refreshed
/// by another task. Returns the active session on success.
pub(crate) fn refresh_adult_hub_session_if_current(
    ctx: &crate::context::AppContext,
    failed_access_token: &str,
) -> Result<adult_hub_storage::Session, RefreshSessionError> {
    let _lock = AH_TOKEN_REFRESH_MUTEX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    // Reread current session after acquiring lock (double-checked pattern)
    let mut current_sess = ctx
        .credential_store
        .get()
        .ok()
        .flatten()
        .ok_or(RefreshSessionError::NoSessionOrToken)?;

    // If another task already rotated the access token, adopt the new session
    if current_sess.access_token != failed_access_token {
        crate::log_debug(
            "download: session token was already rotated by another task; reusing new token",
        );
        return Ok(current_sess);
    }

    let rt = current_sess
        .refresh_token
        .as_ref()
        .ok_or(RefreshSessionError::NoSessionOrToken)?;
    let hub_client = match adult_hub_client::AdultHubClient::new(&current_sess.server_url) {
        Ok(c) => c,
        Err(e) => {
            crate::diagnostics::GLOBAL_LOG.w(
                "Auth",
                &format!("Cannot create client for token refresh: {e}"),
            );
            return Err(RefreshSessionError::ClientError(e.to_string()));
        }
    };

    match hub_client.refresh_token(rt) {
        Ok(refreshed) => {
            current_sess.access_token = refreshed.access_token.clone();
            current_sess.refresh_token = Some(refreshed.refresh_token.clone());
            if let Err(e) = ctx.credential_store.save(current_sess.clone()) {
                crate::diagnostics::GLOBAL_LOG.e(
                    "Auth",
                    &format!("Failed to persist rotated credentials: {e}"),
                );
                return Err(RefreshSessionError::PersistenceFailed(format!(
                    "Failed to save refreshed credentials: {e}"
                )));
            }
            ctx.reporter.set_auth(
                Some(current_sess.server_url.clone()),
                Some(current_sess.access_token.clone()),
            );
            crate::thumbnails::set_resolver_auth_token(Some(&current_sess.access_token));
            ctx.phash_coord
                .update_auth(&current_sess.server_url, Some(&current_sess.access_token));
            Ok(current_sess)
        }
        Err(e) => {
            // Log refresh error category safely: no tokens
            crate::diagnostics::GLOBAL_LOG.w(
                "Auth",
                &format!(
                    "Adult Hub token refresh failed: category={}",
                    safe_error_category(&e)
                ),
            );
            Err(RefreshSessionError::RefreshFailed(
                safe_error_category(&e).to_string(),
            ))
        }
    }
}
