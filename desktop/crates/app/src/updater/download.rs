//! Bounded, resumable download of a verified package.

use std::fs::File;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use super::packages::verify_file_integrity;
use super::{DEFAULT_ALLOWED_HOSTS, UpdateError, UpdatePackage};

/// A stalled connection must not leave the progress bar running forever, and a
/// slow link must still be able to finish a legitimate package.
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

const DOWNLOAD_TOTAL_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// One retry per transient failure: a reset or a dropped connection during a
/// 170 MB transfer used to end the whole update.
const DOWNLOAD_ATTEMPTS: u32 = 3;

/// Download package into a temporary staging file and verify SHA-256 & size before returning verified path.
///
/// Transient transport failures are retried; `is_cancelled` is polled before the
/// request and between chunks so the UI can abort a transfer.
pub fn download_and_verify_package(
    package: &UpdatePackage,
    is_cancelled: &dyn Fn() -> bool,
    progress_callback: impl Fn(u64, u64),
) -> Result<PathBuf, UpdateError> {
    let progress: &dyn Fn(u64, u64) = &progress_callback;
    let mut last_error = UpdateError::DownloadFailed("download did not start".into());
    for attempt in 1..=DOWNLOAD_ATTEMPTS {
        match download_package_once(package, is_cancelled, progress) {
            Ok(path) => return Ok(path),
            Err(error) if error.is_retryable() && attempt < DOWNLOAD_ATTEMPTS => {
                log::warn!(
                    "update download attempt {attempt}/{DOWNLOAD_ATTEMPTS} failed ({error}); retrying"
                );
                last_error = error;
                std::thread::sleep(Duration::from_millis(500 * u64::from(attempt)));
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_error)
}

fn download_package_once(
    package: &UpdatePackage,
    is_cancelled: &dyn Fn() -> bool,
    progress_callback: &dyn Fn(u64, u64),
) -> Result<PathBuf, UpdateError> {
    if is_cancelled() {
        return Err(UpdateError::Cancelled);
    }
    let temp_dir = std::env::temp_dir();
    let unique = uuid::Uuid::new_v4();
    let file_stem = format!("adult-hub-update-{}-{unique}", package.package_type);
    let staging_path = temp_dir.join(format!("{file_stem}.staging"));
    let final_ext = match package.package_type.as_str() {
        "exe" => "exe",
        "deb" => "deb",
        "appimage" => "AppImage",
        "runtime-dll" => "dll",
        "zip" => "zip",
        _ => "bin",
    };
    let verified_path = temp_dir.join(format!("{file_stem}.{final_ext}"));

    // Cleanup previous staging if any
    let _ = std::fs::remove_file(&staging_path);

    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 {
                return attempt.error("too many redirects");
            }
            // Ensure redirects remain HTTPS and within allowed hosts
            let host = attempt.url().host_str().unwrap_or("").to_string();
            let is_https = attempt.url().scheme() == "https";
            let is_allowed = DEFAULT_ALLOWED_HOSTS
                .iter()
                .any(|allowed| host == *allowed || host.ends_with(&format!(".{allowed}")));
            if !is_allowed || !is_https {
                attempt.error(format!("disallowed redirect to {host}"))
            } else {
                attempt.follow()
            }
        }))
        .connect_timeout(DOWNLOAD_CONNECT_TIMEOUT)
        .timeout(DOWNLOAD_TOTAL_TIMEOUT)
        .build()
        .map_err(|e| UpdateError::DownloadFailed(e.to_string()))?;

    if is_cancelled() {
        return Err(UpdateError::Cancelled);
    }

    let mut response = client
        .get(&package.url)
        .send()
        .map_err(|e| UpdateError::DownloadFailed(e.to_string()))?;

    if !response.status().is_success() {
        return Err(UpdateError::DownloadFailed(format!(
            "HTTP status {}",
            response.status()
        )));
    }

    let total_size = response.content_length().unwrap_or(package.size_bytes);
    let mut downloaded = 0u64;
    let mut file = File::create(&staging_path).map_err(|e| UpdateError::Io(e.to_string()))?;
    let mut buffer = [0u8; 65536];

    loop {
        let count = response.read(&mut buffer).map_err(|e| {
            let _ = std::fs::remove_file(&staging_path);
            UpdateError::DownloadFailed(e.to_string())
        })?;
        if count == 0 {
            break;
        }
        if is_cancelled() {
            drop(file);
            let _ = std::fs::remove_file(&staging_path);
            return Err(UpdateError::Cancelled);
        }
        // The manifest's size is signed, so a body larger than it is never valid.
        // Stop before writing it instead of filling the disk.
        if downloaded + count as u64 > package.size_bytes {
            drop(file);
            let _ = std::fs::remove_file(&staging_path);
            return Err(UpdateError::SizeMismatch {
                expected: package.size_bytes,
                actual: downloaded + count as u64,
            });
        }
        file.write_all(&buffer[..count]).map_err(|e| {
            let _ = std::fs::remove_file(&staging_path);
            UpdateError::Io(e.to_string())
        })?;
        downloaded += count as u64;
        progress_callback(downloaded, total_size);
    }
    drop(file);

    // Verify integrity of the downloaded file
    if let Err(err) = verify_file_integrity(&staging_path, &package.sha256, package.size_bytes) {
        let _ = std::fs::remove_file(&staging_path);
        return Err(err);
    }

    // Move to verified path
    let _ = std::fs::remove_file(&verified_path);
    std::fs::rename(&staging_path, &verified_path).map_err(|e| UpdateError::Io(e.to_string()))?;

    Ok(verified_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update_package(url: &str, size_bytes: u64) -> UpdatePackage {
        UpdatePackage {
            platform: "windows".into(),
            arch: "x86_64".into(),
            package_type: "exe".into(),
            url: url.into(),
            sha256: "0".repeat(64),
            size_bytes,
            runtime_dll: None,
        }
    }

    #[test]
    fn test_cancelled_download_never_reaches_the_network() {
        let package = update_package(
            "https://github.com/adult-hub/adult-hub-desktop/releases/download/desktop-v0.0.0/adult-hub-desktop.exe",
            1024,
        );
        let result = download_and_verify_package(&package, &|| true, |_, _| {});
        assert!(
            matches!(result, Err(UpdateError::Cancelled)),
            "an already-cancelled download must not open a connection"
        );
    }

    #[test]
    fn test_only_transport_failures_are_retried() {
        assert!(UpdateError::DownloadFailed("connection reset".into()).is_retryable());
        assert!(UpdateError::Io("disk full".into()).is_retryable());
        assert!(!UpdateError::Cancelled.is_retryable());
        assert!(
            !UpdateError::HashMismatch {
                expected: "a".repeat(64),
                actual: "b".repeat(64),
            }
            .is_retryable(),
            "a digest mismatch means the release or the CDN is wrong, not the link"
        );
        assert!(!UpdateError::InvalidSignature.is_retryable());
    }
}
