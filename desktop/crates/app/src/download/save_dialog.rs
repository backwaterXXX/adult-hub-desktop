//! Asking the user where a new download should be written.

use std::path::PathBuf;
#[cfg(not(windows))]
use std::process::Command;

#[cfg(not(windows))]
use super::paths::{default_download_directory, resolve_unique_path, sanitize_filename};

/// Ask user for destination file path using native save file dialog or fallback
pub fn prompt_save_file_destination(suggested_name: &str, ext: &str) -> Option<PathBuf> {
    let clean_ext = ext.trim().trim_start_matches('.').to_lowercase();
    let mut filters: Vec<&str> = vec![clean_ext.as_str()];
    for standard in &["mp4", "mkv", "ts", "webm"] {
        if !filters.contains(standard) {
            filters.push(standard);
        }
    }

    #[cfg(windows)]
    {
        let selected = rfd::FileDialog::new()
            .set_file_name(suggested_name)
            .add_filter("Video", &filters)
            .save_file();

        selected.map(|path| {
            if path.extension().is_none() {
                path.with_extension(&clean_ext)
            } else {
                path
            }
        })
    }
    #[cfg(not(windows))]
    {
        // On Linux, try zenity or kdialog if present, or fallback to default download dir
        let default_dir = default_download_directory();
        let default_path = default_dir.join(suggested_name);
        if let Ok(output) = Command::new("zenity")
            .args([
                "--file-selection",
                "--save",
                "--confirm-overwrite",
                &format!("--filename={}", default_path.to_string_lossy()),
                "--title=Save Video",
            ])
            .output()
        {
            if output.status.success() {
                let path_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if !path_str.is_empty() {
                    let p = PathBuf::from(path_str);
                    return Some(if p.extension().is_none() {
                        p.with_extension(&clean_ext)
                    } else {
                        p
                    });
                }
            } else {
                // User cancelled zenity dialog
                return None;
            }
        }
        let base_name =
            sanitize_filename(suggested_name.trim_end_matches(&format!(".{clean_ext}")));
        Some(resolve_unique_path(&default_dir, &base_name, &clean_ext))
    }
}
