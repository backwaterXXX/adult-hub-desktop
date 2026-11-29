//! File names, the default folder and collision-free target paths.

use std::path::{Path, PathBuf};

/// Build suggested save filename:
/// - Windows illegal characters stripped
/// - Polish characters and spaces preserved
/// - Extension appended once (no duplicate .ext if already present)
pub fn build_suggested_filename(title: &str, ext: &str) -> String {
    let clean_ext = ext.trim().trim_start_matches('.').to_lowercase();
    let sanitized_title = sanitize_filename(title);

    let title_lower = sanitized_title.to_lowercase();
    if title_lower.ends_with(&format!(".{clean_ext}")) {
        return sanitized_title;
    }

    const KNOWN_EXTS: &[&str] = &[
        ".mp4", ".mkv", ".webm", ".ts", ".mov", ".avi", ".flv", ".wmv", ".m4v",
    ];
    for known in KNOWN_EXTS {
        if title_lower.ends_with(known) {
            return sanitized_title;
        }
    }

    format!("{sanitized_title}.{clean_ext}")
}

/// Sanitize filename for safe local disk storage
pub fn sanitize_filename(name: &str) -> String {
    let sanitized: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if (c as u32) < 32 => '_',
            other => other,
        })
        .collect();
    let trimmed = sanitized.trim().trim_matches('.').trim();
    if trimmed.is_empty() {
        return "video".to_string();
    }

    let base_stem = trimmed.split('.').next().unwrap_or(trimmed).to_uppercase();
    const RESERVED_NAMES: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED_NAMES.contains(&base_stem.as_str()) {
        format!("{trimmed}_video")
    } else {
        trimmed.to_string()
    }
}

/// Choose default download destination directory
#[allow(dead_code)]
pub fn default_download_directory() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(userprofile) = std::env::var("USERPROFILE") {
            let dl = PathBuf::from(userprofile).join("Downloads");
            if dl.exists() {
                return dl;
            }
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(home) = std::env::var("HOME") {
            let dl = PathBuf::from(home).join("Downloads");
            if dl.exists() {
                return dl;
            }
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Generate unique non-colliding filename if file exists
pub fn resolve_unique_path(dir: &Path, base_name: &str, ext: &str) -> PathBuf {
    let mut candidate = dir.join(format!("{base_name}.{ext}"));
    if !candidate.exists() {
        return candidate;
    }
    let mut counter = 1;
    loop {
        candidate = dir.join(format!("{base_name} ({counter}).{ext}"));
        if !candidate.exists() {
            return candidate;
        }
        counter += 1;
    }
}
