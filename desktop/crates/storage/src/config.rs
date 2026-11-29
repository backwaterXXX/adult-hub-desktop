//! Import and export of the non-secret configuration.

use crate::{LocalStore, Result, StorageError};
use rusqlite::params;

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfigExport {
    #[serde(default = "default_config_version")]
    pub version: i32,
    #[serde(default)]
    pub selected_library_id: Option<String>,
    #[serde(default)]
    pub selected_library_name: Option<String>,
    #[serde(default)]
    pub resolver_base_url: Option<String>,
    #[serde(default = "default_cache_limit_mb")]
    pub cache_limit_mb: i32,
    #[serde(default)]
    pub phash_on_playback: bool,
    #[serde(default = "default_buffer_profile")]
    pub buffer_profile: String,
    #[serde(default)]
    pub low_ram_mode: bool,
    #[serde(default = "default_seek_step_sec")]
    pub seek_step_sec: i32,
    #[serde(default)]
    pub autoplay_next: bool,
    #[serde(default)]
    pub selected_home_category_ids: Option<Vec<String>>,
    #[serde(default)]
    pub hidden_channel_ids: Vec<String>,
    #[serde(default)]
    pub excluded_tags: Vec<String>,
    #[serde(default = "default_auto_update_enabled")]
    pub auto_update_enabled: bool,
}

fn default_config_version() -> i32 {
    1
}

fn default_cache_limit_mb() -> i32 {
    256
}

fn default_buffer_profile() -> String {
    "standard".into()
}

fn default_seek_step_sec() -> i32 {
    15
}

fn default_auto_update_enabled() -> bool {
    true
}

impl Default for AppConfigExport {
    fn default() -> Self {
        Self {
            version: default_config_version(),
            selected_library_id: None,
            selected_library_name: None,
            resolver_base_url: None,
            cache_limit_mb: default_cache_limit_mb(),
            phash_on_playback: false,
            buffer_profile: default_buffer_profile(),
            low_ram_mode: false,
            seek_step_sec: default_seek_step_sec(),
            autoplay_next: false,
            selected_home_category_ids: None,
            hidden_channel_ids: Vec::new(),
            excluded_tags: Vec::new(),
            auto_update_enabled: default_auto_update_enabled(),
        }
    }
}

/// An imported resolver URL must be a plain HTTP(S) base URL. Credentials, query
/// strings and fragments are rejected. Cleartext and host checks happen when the
/// app loads the setting at startup.
pub(crate) fn validate_imported_resolver_url(raw: &str) -> Result<()> {
    let parsed = url::Url::parse(raw)
        .map_err(|_| StorageError::Custom("resolverBaseUrl is not a valid URL".into()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(StorageError::Custom(
            "resolverBaseUrl must use http or https".into(),
        ));
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(StorageError::Custom(
            "resolverBaseUrl must include a host".into(),
        ));
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(StorageError::Custom(
            "resolverBaseUrl cannot include credentials, a query, or a fragment".into(),
        ));
    }
    Ok(())
}

impl LocalStore {
    pub fn export_non_secret_config(&self) -> Result<AppConfigExport> {
        let selected_library_id = self.get_setting("selected_library_id")?;
        let selected_library_name = self.get_setting("selected_library_name")?;
        let resolver_base_url = match self.get_setting("resolver_base_url")? {
            Some(url) => Some(url),
            None => self.get_setting("resolver_url")?,
        };
        let cache_limit_mb = self
            .get_setting("cache_limit_mb")?
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(256);
        let phash_on_playback = self
            .get_setting("phash_on_playback")?
            .map(|s| s == "true" || s == "1")
            .unwrap_or(false);
        let buffer_profile = self
            .get_setting("buffer_profile")?
            .unwrap_or_else(|| "standard".into());
        let low_ram_mode = self
            .get_setting("low_ram_mode")?
            .map(|s| s == "true" || s == "1")
            .unwrap_or(false);
        let seek_step_sec = self
            .get_setting("seek_step_sec")?
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(15);
        let autoplay_next = self
            .get_setting("autoplay_next")?
            .map(|s| s == "true" || s == "1")
            .unwrap_or(false);
        let selected_home_category_ids = self.get_home_categories()?;
        let hidden_channel_ids = self.get_hidden_channels()?;
        let excluded_tags = self.get_excluded_tags()?;
        let auto_update_enabled = self
            .get_setting("auto_update_enabled")?
            .map(|s| s == "true" || s == "1")
            .unwrap_or(true);
        Ok(AppConfigExport {
            version: 1,
            selected_library_id,
            selected_library_name,
            resolver_base_url,
            cache_limit_mb,
            phash_on_playback,
            buffer_profile,
            low_ram_mode,
            seek_step_sec,
            autoplay_next,
            selected_home_category_ids,
            hidden_channel_ids,
            excluded_tags,
            auto_update_enabled,
        })
    }
    pub fn export_non_secret_config_json(&self) -> Result<String> {
        let config = self.export_non_secret_config()?;
        Ok(serde_json::to_string_pretty(&config)?)
    }
    pub fn import_non_secret_config(&self, config: &AppConfigExport) -> Result<()> {
        // Reject unsupported versions without partial application
        if config.version != 1 {
            return Err(StorageError::Custom(format!(
                "Unsupported configuration version: {}",
                config.version
            )));
        }
        if config.cache_limit_mb < 0 {
            return Err(StorageError::Custom(
                "cacheLimitMb must be non-negative".into(),
            ));
        }
        if config.seek_step_sec <= 0 {
            return Err(StorageError::Custom("seekStepSec must be positive".into()));
        }
        let profile = config.buffer_profile.as_str();
        if profile != "fast_start"
            && profile != "standard"
            && profile != "large"
            && profile != "low_memory"
        {
            return Err(StorageError::Custom(format!(
                "Unsupported buffer profile: {}",
                config.buffer_profile
            )));
        }

        // Apply all-or-nothing in a single transaction
        let mut conn = self.conn()?;
        let tx = conn.transaction()?;

        if let (Some(lib_id), Some(lib_name)) =
            (&config.selected_library_id, &config.selected_library_name)
        {
            tx.execute(
                "INSERT INTO settings (key, value) VALUES ('selected_library_id', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = ?1",
                params![lib_id],
            )?;
            tx.execute(
                "INSERT INTO settings (key, value) VALUES ('selected_library_name', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = ?1",
                params![lib_name],
            )?;
        }
        if let Some(resolver_url) = &config.resolver_base_url {
            let sanitized = resolver_url.trim_end_matches('/');
            if sanitized.is_empty() {
                tx.execute("DELETE FROM settings WHERE key = 'resolver_base_url'", [])?;
                tx.execute("DELETE FROM settings WHERE key = 'resolver_url'", [])?;
            } else {
                validate_imported_resolver_url(sanitized)?;

                tx.execute(
                    "INSERT INTO settings (key, value) VALUES ('resolver_base_url', ?1)
                     ON CONFLICT(key) DO UPDATE SET value = ?1",
                    params![sanitized],
                )?;
                tx.execute(
                    "INSERT INTO settings (key, value) VALUES ('resolver_url', ?1)
                     ON CONFLICT(key) DO UPDATE SET value = ?1",
                    params![sanitized],
                )?;
            }
        }
        tx.execute(
            "INSERT INTO settings (key, value) VALUES ('cache_limit_mb', ?1)
             ON CONFLICT(key) DO UPDATE SET value = ?1",
            params![config.cache_limit_mb.to_string()],
        )?;
        tx.execute(
            "INSERT INTO settings (key, value) VALUES ('phash_on_playback', ?1)
             ON CONFLICT(key) DO UPDATE SET value = ?1",
            params![if config.phash_on_playback {
                "true"
            } else {
                "false"
            }],
        )?;
        tx.execute(
            "INSERT INTO settings (key, value) VALUES ('buffer_profile', ?1)
             ON CONFLICT(key) DO UPDATE SET value = ?1",
            params![config.buffer_profile],
        )?;
        tx.execute(
            "INSERT INTO settings (key, value) VALUES ('low_ram_mode', ?1)
             ON CONFLICT(key) DO UPDATE SET value = ?1",
            params![if config.low_ram_mode { "true" } else { "false" }],
        )?;
        tx.execute(
            "INSERT INTO settings (key, value) VALUES ('seek_step_sec', ?1)
             ON CONFLICT(key) DO UPDATE SET value = ?1",
            params![config.seek_step_sec.to_string()],
        )?;
        tx.execute(
            "INSERT INTO settings (key, value) VALUES ('autoplay_next', ?1)
             ON CONFLICT(key) DO UPDATE SET value = ?1",
            params![if config.autoplay_next {
                "true"
            } else {
                "false"
            }],
        )?;
        tx.execute(
            "INSERT INTO settings (key, value) VALUES ('auto_update_enabled', ?1)
             ON CONFLICT(key) DO UPDATE SET value = ?1",
            params![if config.auto_update_enabled {
                "true"
            } else {
                "false"
            }],
        )?;
        if let Some(cat_ids) = &config.selected_home_category_ids {
            let json_cats = serde_json::to_string(cat_ids)?;
            tx.execute(
                "INSERT INTO settings (key, value) VALUES ('selected_home_category_ids', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = ?1",
                params![json_cats],
            )?;
        }

        let json_hidden = serde_json::to_string(&config.hidden_channel_ids)?;
        tx.execute(
            "INSERT INTO settings (key, value) VALUES ('hidden_channel_ids', ?1)
             ON CONFLICT(key) DO UPDATE SET value = ?1",
            params![json_hidden],
        )?;

        let json_tags = serde_json::to_string(&config.excluded_tags)?;
        tx.execute(
            "INSERT INTO settings (key, value) VALUES ('excluded_tags', ?1)
             ON CONFLICT(key) DO UPDATE SET value = ?1",
            params![json_tags],
        )?;

        tx.commit()?;
        Ok(())
    }
    pub fn import_non_secret_config_json(&self, json_str: &str) -> Result<()> {
        let config: AppConfigExport = serde_json::from_str(json_str)
            .map_err(|e| StorageError::Custom(format!("Invalid configuration JSON: {e}")))?;
        self.import_non_secret_config(&config)
    }
}
