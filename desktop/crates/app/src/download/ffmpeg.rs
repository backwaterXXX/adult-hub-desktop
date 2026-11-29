//! Locating ffmpeg and building the HLS remux arguments.

use std::path::PathBuf;
use std::process::Command;

/// Arguments for downloading an HLS stream with ffmpeg.
///
/// The accepted F-01 trade-off in the audit: ffmpeg only reads headers from
/// its command line, so a Bearer token is visible to processes of the same
/// user (and root) while the download runs. Playback avoids this because mpv
/// receives headers over IPC. A loopback proxy would remove it at the cost of
/// another moving part; see the audit report.
pub(crate) fn ffmpeg_hls_args(
    download_url: &str,
    temp_path: &std::path::Path,
    headers: &[(String, String)],
) -> Vec<std::ffi::OsString> {
    let mut args = vec![std::ffi::OsString::from("-y")];
    if !headers.is_empty() {
        let header_str = headers
            .iter()
            .map(|(key, value)| format!("{key}: {value}\r\n"))
            .collect::<String>();
        args.push("-headers".into());
        args.push(header_str.into());
    }
    for value in ["-i", download_url, "-c", "copy", "-bsf:a", "aac_adtstoasc"] {
        args.push(value.into());
    }
    args.push(temp_path.as_os_str().to_owned());
    args
}

/// Check if ffmpeg executable is available on PATH
pub fn is_ffmpeg_available() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("ADULT_HUB_FFMPEG") {
        let p = PathBuf::from(path);
        if p.is_file() {
            return Some(p);
        }
    }
    let bin = "ffmpeg";
    if let Ok(output) = Command::new(bin).arg("-version").output() {
        if output.status.success() {
            return Some(PathBuf::from(bin));
        }
    }
    None
}
