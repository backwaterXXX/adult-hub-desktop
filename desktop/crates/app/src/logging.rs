//! Startup log, the `--debug` gate and panic reporting.
//!
//! Every line goes through one writer so the file format, the rotation and the
//! redaction cannot drift between call sites.

use std::sync::atomic::AtomicBool;

use adult_hub_storage::default_db_path;

/// A panic used to leave nothing behind: the window vanished and the startup
/// log stayed silent. Every panic is now recorded (redacted) before the default
/// hook prints it, so a support case starts from the log line.
pub(super) fn install_panic_logger() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|location| format!("{}:{}", location.file(), location.line()))
            .unwrap_or_else(|| "unknown location".to_string());
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .map(|message| (*message).to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "non-string panic payload".to_string());
        let thread = std::thread::current();
        let message = format_panic(thread.name().unwrap_or("unnamed"), &location, &payload);
        log_startup(&crate::diagnostics::redact(&message));
        default_hook(info);
    }));
}

/// Keeps the shape of the logged line in one place; dropping the location would
/// make a reported crash impossible to place.
fn format_panic(thread: &str, location: &str, payload: &str) -> String {
    format!("panic in thread '{thread}' at {location}: {payload}")
}

pub(crate) fn startup_log_path() -> std::path::PathBuf {
    let mut path = default_db_path();
    path.set_file_name("startup.log");
    path
}

/// `--debug` verbosity switch, set in `main` before the first log write.
/// Debug mode only adds detail to the log file; it never changes behaviour.
pub(super) static DEBUG_MODE: AtomicBool = AtomicBool::new(false);

/// Random per-process identifier so every line of one run can be correlated
/// across the startup log and the in-memory diagnostics ring.
static SESSION_ID: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    uuid::Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(8)
        .collect()
});

pub(crate) fn debug_logging_enabled() -> bool {
    DEBUG_MODE.load(std::sync::atomic::Ordering::Relaxed)
}

/// Detailed diagnostics line; written to the startup log only under `--debug`.
/// Debug mode only adds detail to the log file; it never changes behaviour.
/// Every message is redacted first so library-echoed URLs, tokens and paths
/// can never reach the log file verbatim.
pub(crate) fn log_debug(message: &str) {
    if debug_logging_enabled() {
        log_startup(&crate::diagnostics::redact(message));
    }
}

#[allow(clippy::print_stderr)]
pub(crate) fn log_startup(message: &str) {
    let path = startup_log_path();
    if let Some(dir) = path.parent() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            let _ = std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir);
        }
        #[cfg(not(unix))]
        {
            let _ = std::fs::create_dir_all(dir);
        }
    }
    // Bound the log growth: one rotation keeps the previous tail for the
    // support case where the failure right before the current one matters.
    const MAX_LOG_BYTES: u64 = 512 * 1024;
    if std::fs::metadata(&path).is_ok_and(|meta| meta.len() >= MAX_LOG_BYTES) {
        let mut old = path.clone();
        old.set_file_name("startup.log.old");
        let _ = std::fs::remove_file(&old);
        let _ = std::fs::rename(&path, &old);
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let commit = env!("ADULT_HUB_COMMIT_HASH");
    let dirty = if env!("ADULT_HUB_DIRTY") == "1" {
        "-dirty"
    } else {
        ""
    };
    let line = format!(
        "[{stamp}] v{} ({commit}{dirty}) build={} session={} {message}\n",
        env!("CARGO_PKG_VERSION"),
        env!("ADULT_HUB_BUILD_ID"),
        *SESSION_ID,
    );
    eprint!("{line}");
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    if let Ok(mut file) = options.open(&path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        let _ = std::io::Write::write_all(&mut file, line.as_bytes());
    }
}

#[allow(clippy::print_stderr)]
pub(super) fn fatal_startup_error(message: &str) {
    log::error!("fatal startup error: {message}");
    let text = format!(
        "Adult Hub Desktop cannot start.\n\n{message}\n\n\
         Log file: {}\n\
         Relaunch as `adult-hub-desktop.exe --debug` for detailed diagnostics.",
        startup_log_path().display()
    );
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
        let encode = |value: &str| -> Vec<u16> {
            value
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect::<Vec<u16>>()
        };
        let title = encode("Adult Hub Desktop - startup failure");
        let body = encode(&text);
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                body.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }
    #[cfg(not(target_os = "windows"))]
    eprintln!("{text}");
}

#[cfg(test)]
mod tests {
    use super::format_panic;

    #[test]
    fn panic_log_line_carries_thread_location_and_payload() {
        let line = format_panic("main", "src/main.rs:42", "index out of bounds");
        assert_eq!(
            line,
            "panic in thread 'main' at src/main.rs:42: index out of bounds"
        );
    }
}
