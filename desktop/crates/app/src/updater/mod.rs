//! Self-update: verify a signed release manifest, download the package and hand it to the
//! helper script that swaps the executable.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Embedded release verification Ed25519 public key (32 bytes).
pub const EMBEDDED_RELEASE_PUBLIC_KEY: [u8; 32] = [
    0xc7, 0x20, 0x1f, 0xeb, 0xbc, 0x61, 0x25, 0x0b, 0x56, 0x27, 0x33, 0x78, 0x68, 0xea, 0xa3, 0xce,
    0xbd, 0x36, 0x43, 0x9d, 0xa7, 0x27, 0x57, 0x39, 0xa4, 0x4f, 0x7f, 0xfc, 0xf0, 0x7a, 0x8e, 0x43,
];

/// Default allowed release hosts for HTTPS downloads.
pub const DEFAULT_ALLOWED_HOSTS: &[&str] = &[
    "github.com",
    "githubusercontent.com",
    "raw.githubusercontent.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-cloud.s3.amazonaws.com",
    "github-production-release-asset-2e65be.s3.amazonaws.com",
];

#[derive(Debug, Error)]
pub enum UpdateError {
    #[error("unsupported manifest schema version: {0} (expected 1)")]
    InvalidSchemaVersion(u32),

    #[error("manifest signature verification failed")]
    InvalidSignature,

    #[error("insecure update URL: {0} (only HTTPS is permitted)")]
    InsecureUrl(String),

    #[error("update URL host not in allowed release hosts: {0}")]
    DisallowedHost(String),

    /// Constructed only by the release-time gate below, never on the client path.
    #[allow(dead_code)]
    #[error("manifest version {actual} does not match the release being published ({expected})")]
    VersionMismatch { expected: String, actual: String },

    #[allow(dead_code)]
    #[error("manifest URL {url} is not from the release repository {repository}")]
    ForeignRelease { url: String, repository: String },

    /// Constructed only by the release-time gate below, never on the client path.
    #[allow(dead_code)]
    #[error("manifest URL {url} is not served from the release tag {expected_tag}")]
    WrongReleaseTag { url: String, expected_tag: String },

    #[allow(dead_code)]
    #[error("no matching package found for platform '{0}' and architecture '{1}'")]
    NoMatchingPackage(String, String),

    #[error("SHA-256 hash mismatch: expected {expected}, computed {actual}")]
    HashMismatch { expected: String, actual: String },

    #[error("file size mismatch: expected {expected} bytes, got {actual} bytes")]
    SizeMismatch { expected: u64, actual: u64 },

    #[error("download failed: {0}")]
    DownloadFailed(String),

    #[error("update download cancelled")]
    Cancelled,

    #[error("I/O error during update: {0}")]
    Io(String),

    #[error("manifest JSON parse error: {0}")]
    Json(String),

    #[error("cannot install update while playback is active")]
    PlaybackActive,

    #[error("AppImage installation path is read-only: {0}")]
    #[allow(dead_code)]
    AppImageReadOnly(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateManifest {
    pub schema_version: u32,
    pub version: String,
    pub release_notes_url: String,
    #[serde(default)]
    pub release_notes: Option<String>,
    pub packages: Vec<UpdatePackage>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdatePackage {
    pub platform: String,     // "windows" or "linux"
    pub arch: String,         // "x86_64"
    pub package_type: String, // "exe", "runtime-dll", "deb", "appimage"
    pub url: String,          // HTTPS download URL
    pub sha256: String,       // 64-character lowercase hex string
    pub size_bytes: u64,
    /// Optional sidecar needed by a Windows executable, verified and installed together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_dll: Option<Box<UpdatePackage>>,
}

impl UpdateError {
    /// A lost connection or a failed write is worth another attempt; a rejected
    /// manifest, a cancelled transfer or a digest mismatch is not.
    fn is_retryable(&self) -> bool {
        matches!(self, Self::DownloadFailed(_) | Self::Io(_))
    }
}

mod download;
mod helper;
mod manifest;
mod packages;
mod staging;
mod versions;

pub use download::download_and_verify_package;
pub use helper::launch_installation;
pub use manifest::parse_and_verify_manifest;
pub use packages::{installed_runtime_matches, package_already_installed, select_best_package};
pub use staging::{last_helper_failure, prune_stale_packages, update_helper_log_path};
pub use versions::is_newer_version;
