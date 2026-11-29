//! Native file dialogs.

#[cfg(not(windows))]
use std::path::PathBuf;

#[cfg(windows)]
pub fn pick_media_file() -> Option<String> {
    rfd::FileDialog::new()
        .set_title("Open media")
        .add_filter(
            "Media",
            &[
                "3g2", "3gp", "asf", "avi", "divx", "f4v", "flv", "m2ts", "m2v", "m3u", "m3u8",
                "m4v", "mkv", "mov", "mp4", "mpe", "mpeg", "mpg", "mts", "ogm", "ogv", "rm",
                "rmvb", "ts", "vob", "webm", "wmv",
            ],
        )
        .pick_file()
        .map(|path| path.to_string_lossy().into_owned())
}

#[cfg(not(windows))]
pub fn pick_media_file() -> Option<String> {
    None
}

#[cfg(windows)]
pub fn export_file_dialog(default_name: &str, ext: &str) -> String {
    rfd::FileDialog::new()
        .set_file_name(default_name)
        .add_filter(ext, &[ext])
        .save_file()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| default_name.to_string())
}

#[cfg(not(windows))]
pub fn export_file_dialog(default_name: &str, _ext: &str) -> String {
    if let Ok(home) = std::env::var("HOME") {
        let downloads = PathBuf::from(&home).join("Downloads");
        if downloads.is_dir() {
            return downloads.join(default_name).to_string_lossy().into_owned();
        }
        return PathBuf::from(&home)
            .join(default_name)
            .to_string_lossy()
            .into_owned();
    }
    default_name.to_string()
}

#[cfg(windows)]
pub fn pick_config_file() -> Option<String> {
    rfd::FileDialog::new()
        .set_title("Import Configuration")
        .add_filter("JSON", &["json"])
        .pick_file()
        .map(|path| path.to_string_lossy().into_owned())
}

#[cfg(not(windows))]
pub fn pick_config_file() -> Option<String> {
    let candidate = PathBuf::from("adult-hub-config.json");
    if candidate.exists() {
        Some(candidate.to_string_lossy().into_owned())
    } else {
        None
    }
}
