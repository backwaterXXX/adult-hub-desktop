//! Matching a manifest package against the files that are installed.

use ring::digest::{self, SHA256};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::path::PathBuf;

use super::manifest::hex_string;
use super::{UpdateError, UpdatePackage};

/// Select best package for current platform and environment.
pub fn select_best_package<'a>(
    packages: &'a [UpdatePackage],
    target_os: &str,
    target_arch: &str,
    is_appimage: bool,
) -> Option<&'a UpdatePackage> {
    let matching: Vec<&'a UpdatePackage> = packages
        .iter()
        .filter(|p| {
            p.platform.eq_ignore_ascii_case(target_os) && p.arch.eq_ignore_ascii_case(target_arch)
        })
        .collect();

    if target_os == "windows" {
        matching.iter().find(|p| p.package_type == "exe").copied()
    } else if target_os == "linux" {
        if is_appimage {
            matching
                .iter()
                .find(|p| p.package_type == "appimage")
                .copied()
                .or_else(|| matching.iter().find(|p| p.package_type == "deb").copied())
        } else {
            matching
                .iter()
                .find(|p| p.package_type == "deb")
                .copied()
                .or_else(|| {
                    matching
                        .iter()
                        .find(|p| p.package_type == "appimage")
                        .copied()
                })
        }
    } else {
        matching.first().copied()
    }
}

/// Check file size and SHA-256 integrity.
pub fn verify_file_integrity(
    file_path: &Path,
    expected_sha256: &str,
    expected_size: u64,
) -> Result<(), UpdateError> {
    let mut file = File::open(file_path).map_err(|e| UpdateError::Io(e.to_string()))?;
    let metadata = file
        .metadata()
        .map_err(|e| UpdateError::Io(e.to_string()))?;
    if metadata.len() != expected_size {
        return Err(UpdateError::SizeMismatch {
            expected: expected_size,
            actual: metadata.len(),
        });
    }

    let mut context = digest::Context::new(&SHA256);
    let mut buffer = [0u8; 65536];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|e| UpdateError::Io(e.to_string()))?;
        if count == 0 {
            break;
        }
        context.update(&buffer[..count]);
    }

    let digest_result = context.finish();
    let computed_hex = hex_string(digest_result.as_ref());

    if !computed_hex.eq_ignore_ascii_case(expected_sha256) {
        return Err(UpdateError::HashMismatch {
            expected: expected_sha256.to_string(),
            actual: computed_hex,
        });
    }

    Ok(())
}

/// The mpv runtime that ships next to the executable.
fn installed_runtime_library() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    let candidate = executable.parent()?.join("libmpv-2.dll");
    candidate.is_file().then_some(candidate)
}

/// True when the runtime already installed next to the executable matches the
/// signed package, so the release's copy does not need downloading again.
/// The mpv build is pinned per release and its bytes repeat between versions;
/// a missing or stale copy fails this check and is fetched as usual.
pub fn installed_runtime_matches(package: &UpdatePackage) -> bool {
    installed_runtime_library().is_some_and(|path| file_matches_package(&path, package))
}

/// Digest and size check shared by the download flow and the runtime probe.
fn file_matches_package(path: &Path, package: &UpdatePackage) -> bool {
    verify_file_integrity(path, &package.sha256, package.size_bytes).is_ok()
}

/// True when this package is already what runs and sits next to the executable:
/// the running file matches the signed digest and, when the package carries a
/// runtime DLL, that DLL is in place too. A previous update that finished while
/// the old process kept running lands here, so the client does not pull the same
/// 50 MB again.
pub fn package_already_installed(package: &UpdatePackage) -> bool {
    let executable_matches = std::env::current_exe()
        .ok()
        .filter(|path| path.is_file())
        .is_some_and(|path| file_matches_package(&path, package));
    if !executable_matches {
        return false;
    }
    match package.runtime_dll.as_deref() {
        Some(dll) => installed_runtime_matches(dll),
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_package_selection() {
        let packages = vec![
            UpdatePackage {
                platform: "windows".into(),
                arch: "x86_64".into(),
                package_type: "zip".into(),
                url: "https://github.com/adult-hub/adult-hub-desktop/releases/download/v0.2.0/win.zip".into(),
                sha256: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                size_bytes: 100,
                runtime_dll: None,
            },
            UpdatePackage {
                platform: "windows".into(),
                arch: "x86_64".into(),
                package_type: "exe".into(),
                url: "https://github.com/adult-hub/adult-hub-desktop/releases/download/v0.2.0/adult-hub-desktop.exe".into(),
                sha256: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                size_bytes: 200,
                runtime_dll: None,
            },
            UpdatePackage {
                platform: "linux".into(),
                arch: "x86_64".into(),
                package_type: "deb".into(),
                url: "https://github.com/adult-hub/adult-hub-desktop/releases/download/v0.2.0/linux.deb".into(),
                sha256: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                size_bytes: 300,
                runtime_dll: None,
            },
            UpdatePackage {
                platform: "linux".into(),
                arch: "x86_64".into(),
                package_type: "appimage".into(),
                url: "https://github.com/adult-hub/adult-hub-desktop/releases/download/v0.2.0/linux.AppImage".into(),
                sha256: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                size_bytes: 400,
                runtime_dll: None,
            },
        ];

        // Windows selects the executable; its optional runtime sidecar stays attached.
        let win = select_best_package(&packages, "windows", "x86_64", false).unwrap();
        assert_eq!(win.package_type, "exe");

        // Linux non-appimage selects deb
        let linux_deb = select_best_package(&packages, "linux", "x86_64", false).unwrap();
        assert_eq!(linux_deb.package_type, "deb");

        // Linux appimage selects appimage
        let linux_ai = select_best_package(&packages, "linux", "x86_64", true).unwrap();
        assert_eq!(linux_ai.package_type, "appimage");
    }

    #[test]
    fn package_matching_accepts_identical_files_only() {
        let temp_dir = std::env::temp_dir();
        let file = temp_dir.join("adult-hub-package-match-test.bin");
        let content = b"already installed package payload";
        std::fs::write(&file, content).unwrap();

        let mut ctx = digest::Context::new(&SHA256);
        ctx.update(content);
        let digest_hex = hex_string(ctx.finish().as_ref());

        let package = UpdatePackage {
            platform: "windows".into(),
            arch: "x86_64".into(),
            package_type: "exe".into(),
            url: "https://example.invalid/app.exe".into(),
            sha256: digest_hex.clone(),
            size_bytes: content.len() as u64,
            runtime_dll: None,
        };
        assert!(file_matches_package(&file, &package));

        let stale = UpdatePackage {
            sha256: "0".repeat(64),
            ..package.clone()
        };
        assert!(!file_matches_package(&file, &stale));
        assert!(
            !package_already_installed(&stale),
            "a digest that does not describe the running file must trigger a download"
        );

        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn test_file_integrity_verification() {
        let temp_dir = std::env::temp_dir();
        let test_file = temp_dir.join("adult-hub-integrity-test.bin");
        let content = b"Adult Hub Release Integrity Verification Payload 12345";
        std::fs::write(&test_file, content).unwrap();

        let mut ctx = digest::Context::new(&SHA256);
        ctx.update(content);
        let digest_hex = hex_string(ctx.finish().as_ref());

        // Correct verification
        assert!(verify_file_integrity(&test_file, &digest_hex, content.len() as u64).is_ok());

        // Size mismatch
        assert!(
            verify_file_integrity(&test_file, &digest_hex, (content.len() + 1) as u64).is_err()
        );

        // Hash mismatch
        let wrong_hash = "0000000000000000000000000000000000000000000000000000000000000000";
        assert!(verify_file_integrity(&test_file, wrong_hash, content.len() as u64).is_err());

        let _ = std::fs::remove_file(&test_file);
    }

    #[test]
    fn test_runtime_probe_accepts_only_the_installed_build() {
        let dir = std::env::temp_dir().join(format!("adult-hub-runtime-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let runtime = dir.join("libmpv-2.dll");
        let content = b"pinned libmpv build";
        std::fs::write(&runtime, content).unwrap();

        let mut ctx = digest::Context::new(&SHA256);
        ctx.update(content);
        let package = UpdatePackage {
            platform: "windows".into(),
            arch: "x86_64".into(),
            package_type: "runtime-dll".into(),
            url: "https://github.com/adult-hub/adult-hub-desktop/releases/download/desktop-v0.0.0/libmpv-2.dll".into(),
            sha256: hex_string(ctx.finish().as_ref()),
            size_bytes: content.len() as u64,
            runtime_dll: None,
        };

        // Installed by the same release the manifest describes: skip the download.
        assert!(file_matches_package(&runtime, &package));

        // Bumping the pinned mpv build changes the bytes, so it is fetched again.
        std::fs::write(&runtime, b"next libmpv build").unwrap();
        assert!(!file_matches_package(&runtime, &package));

        // A runtime the user removed or moved is never treated as current.
        std::fs::remove_file(&runtime).unwrap();
        assert!(!file_matches_package(&runtime, &package));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
