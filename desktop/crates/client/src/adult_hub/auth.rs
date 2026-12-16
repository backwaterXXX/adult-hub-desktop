//! Login, token refresh and revocation.

use super::*;
use reqwest::header::CONTENT_TYPE;

impl AdultHubClient {
    /// Authenticates with username and password, storing the issued Bearer access token.
    pub fn login(&self, username: &str, password: &str) -> Result<AuthTokenResponse> {
        self.login_with_device(
            username,
            password,
            self.device_name.as_deref(),
            self.device_id.as_deref(),
        )
    }

    /// Authenticates with explicit device info, storing the issued access token on success.
    pub fn login_with_device(
        &self,
        username: &str,
        password: &str,
        device_name: Option<&str>,
        device_id: Option<&str>,
    ) -> Result<AuthTokenResponse> {
        let url = self.build_url("/api/v1/auth/login")?;
        let payload = LoginRequest {
            username,
            password,
            device_name,
            device_id,
        };

        let res = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .json(&payload)
            .send()?;

        let token_resp: AuthTokenResponse = self.handle_response(res, None)?;
        self.set_token(Some(token_resp.access_token.clone()));
        Ok(token_resp)
    }

    /// Rotates a single-use refresh token, obtaining a fresh access token and refresh token.
    pub fn refresh_token(&self, refresh_token: &str) -> Result<AuthRefreshResponse> {
        let url = self.build_url("/api/v1/auth/refresh")?;
        let payload = RefreshTokenRequest { refresh_token };

        let res = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .json(&payload)
            .send()?;

        let token_resp: AuthRefreshResponse = self.handle_response(res, None)?;
        self.set_token(Some(token_resp.access_token.clone()));
        Ok(token_resp)
    }

    /// Explicitly revokes a refresh token family.
    pub fn revoke_token(&self, refresh_token: &str) -> Result<RevokeResponse> {
        let url = self.build_url("/api/v1/auth/revoke")?;
        let payload = RefreshTokenRequest { refresh_token };

        let res = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .json(&payload)
            .send()?;

        let revoke_resp: RevokeResponse = self.handle_response(res, None)?;
        if revoke_resp.revoked {
            self.set_token(None);
        }
        Ok(revoke_resp)
    }
}
