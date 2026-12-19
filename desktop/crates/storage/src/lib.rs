//! SQLite-backed local store: settings, progress, history, sessions and migrations.
//!
//! Everything public is re-exported here, so `adult_hub_storage::…` keeps working for
//! every caller.

mod config;
mod error;
mod maintenance;
mod phash_jobs;
mod progress;
mod schema;
mod session;
mod settings;

pub use config::AppConfigExport;
pub use error::{Result, StorageError};
pub use phash_jobs::StoredPhashJob;
pub use progress::{TelegramProgressRecord, normalize_telegram_provider_id};
pub use schema::{LocalStore, account_scope_key, default_db_path};
pub use session::{CredentialStore, Session, default_session_file};

#[cfg(test)]
pub(crate) use config::validate_imported_resolver_url;

#[cfg(test)]
mod account_scope_tests;
#[cfg(test)]
mod config_tests;
#[cfg(test)]
mod migration_tests;
#[cfg(test)]
mod tests;
