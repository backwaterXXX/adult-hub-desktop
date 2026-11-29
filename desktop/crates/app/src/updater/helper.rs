//! The Windows helper script that swaps the executable and restarts.

#[cfg(not(windows))]
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

use super::UpdateError;
use super::packages::verify_file_integrity;

/// The PowerShell script that swaps the running executable.
///
/// The application quits as soon as it has started this helper, so by the time
/// the script runs the process is normally gone: waiting for it must therefore
/// poll `Get-Process` instead of `Wait-Process`, which raises when the PID no
/// longer exists and aborted the whole replacement.
///
/// Every step retries, a failed swap rolls back to `.previous`, and each
/// outcome is appended to `%TEMP%\adult-hub-update.log`.
#[cfg_attr(not(windows), allow(dead_code))]
const WINDOWS_UPDATE_SCRIPT: &str = r#"$ErrorActionPreference = 'Stop'
$log = Join-Path $env:TEMP 'adult-hub-update.log'
function Log([string]$message) {
    try { Add-Content -LiteralPath $log -Value ((Get-Date -Format 's') + ' ' + $message) -ErrorAction Stop } catch { }
}
function Move-WithRetry([string]$from, [string]$to) {
    for ($i = 0; $i -lt 40; $i++) {
        try { Move-Item -LiteralPath $from -Destination $to -Force -ErrorAction Stop; return $true } catch { Start-Sleep -Milliseconds 250 }
    }
    return $false
}
function Copy-WithRetry([string]$from, [string]$to) {
    for ($i = 0; $i -lt 40; $i++) {
        try { Copy-Item -LiteralPath $from -Destination $to -Force -ErrorAction Stop; return $true } catch { Start-Sleep -Milliseconds 250 }
    }
    return $false
}
function Restore-Previous {
    if ((Test-Path -LiteralPath $backup) -and -not (Test-Path -LiteralPath $dst)) {
        if (Move-WithRetry $backup $dst) { Log 'restored the previous executable' } else { Log 'could not restore the previous executable' }
    }
    if ($installRuntime -and (Test-Path -LiteralPath $runtimeBackup) -and -not (Test-Path -LiteralPath $runtimeDst)) {
        if (Move-WithRetry $runtimeBackup $runtimeDst) { Log 'restored the previous runtime library' } else { Log 'could not restore the previous runtime library' }
    }
}
$appPid = __APP_PID__
$installRuntime = __INSTALL_RUNTIME__
$src = $env:AH_UPDATE_SRC
$dst = $env:AH_UPDATE_DST
$stage = $dst + '.update'
$backup = $dst + '.previous'
$runtimeSrc = $env:AH_UPDATE_RUNTIME_SRC
$runtimeDst = $env:AH_UPDATE_RUNTIME_DST
$runtimeStage = $runtimeDst + '.update'
$runtimeBackup = $runtimeDst + '.previous'
Log ('start; pid=' + $appPid + '; src=' + $src + '; dst=' + $dst)
for ($i = 0; $i -lt 300; $i++) {
    if (-not (Get-Process -Id $appPid -ErrorAction SilentlyContinue)) { break }
    Start-Sleep -Milliseconds 200
}
$failure = ''
try {
    if (-not (Copy-WithRetry $src $stage)) { throw 'could not stage the downloaded executable' }
    Log 'staged executable'
    if ((Test-Path -LiteralPath $dst) -and -not (Move-WithRetry $dst $backup)) { throw 'could not move the running executable aside' }
    Log 'backed up executable'
    if ($installRuntime -and (Test-Path -LiteralPath $runtimeSrc)) {
        if (-not (Copy-WithRetry $runtimeSrc $runtimeStage)) { throw 'could not stage the runtime library' }
        if ((Test-Path -LiteralPath $runtimeDst) -and -not (Move-WithRetry $runtimeDst $runtimeBackup)) { throw 'could not move the runtime library aside' }
        Log 'staged runtime library'
    }
    if (-not (Move-WithRetry $stage $dst)) { throw 'could not install the new executable' }
    Log 'installed executable'
    if ($installRuntime -and (Test-Path -LiteralPath $runtimeStage)) {
        if (-not (Move-WithRetry $runtimeStage $runtimeDst)) { throw 'could not install the runtime library' }
        Log 'installed runtime library'
    }
} catch {
    $failure = $_.Exception.Message
}
if ($failure -ne '') {
    Log ('error: ' + $failure)
    Restore-Previous
    Remove-Item -LiteralPath $stage -Force -ErrorAction SilentlyContinue
    if ($installRuntime) { Remove-Item -LiteralPath $runtimeStage -Force -ErrorAction SilentlyContinue }
    exit 1
}
$started = $null
try { $started = Start-Process -FilePath $dst -WorkingDirectory (Split-Path -Parent $dst) -PassThru -ErrorAction Stop } catch { Log ('restart failed: ' + $_.Exception.Message) }
if (-not $started) {
    Log 'the new executable did not start; restoring the previous executable'
    if (Move-WithRetry $dst $stage) { Restore-Previous }
    exit 1
}
Start-Sleep -Seconds 4
if ($started.HasExited) {
    Log ('the new executable exited with code ' + $started.ExitCode + '; restoring the previous executable')
    if (Move-WithRetry $dst $stage) { Restore-Previous }
    exit 1
}
Remove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue
if ($installRuntime) { Remove-Item -LiteralPath $runtimeBackup -Force -ErrorAction SilentlyContinue }
Remove-Item -LiteralPath $src -Force -ErrorAction SilentlyContinue
if ($installRuntime) { Remove-Item -LiteralPath $runtimeSrc -Force -ErrorAction SilentlyContinue }
Log 'done'
exit 0
"#;

/// Fills in the process id and the runtime flag; paths stay in the environment
/// so no quote character can end a PowerShell string literal.
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_update_script(app_pid: u32, install_runtime: bool) -> String {
    WINDOWS_UPDATE_SCRIPT
        .replace("__APP_PID__", &app_pid.to_string())
        .replace(
            "__INSTALL_RUNTIME__",
            if install_runtime { "$true" } else { "$false" },
        )
}

/// Launch installation according to platform.
pub fn launch_installation(
    package_type: &str,
    file_path: &Path,
    expected_integrity: Option<(&str, u64)>,
    runtime_dll_path: Option<&Path>,
    expected_runtime_integrity: Option<(&str, u64)>,
    is_playback_active: bool,
) -> Result<(), UpdateError> {
    #[cfg(not(windows))]
    let _ = (runtime_dll_path, expected_runtime_integrity);

    if is_playback_active {
        return Err(UpdateError::PlaybackActive);
    }

    if let Some((sha256, size_bytes)) = expected_integrity {
        verify_file_integrity(file_path, sha256, size_bytes)?;
    }
    #[cfg(windows)]
    if let (Some(dll_path), Some((sha256, size_bytes))) =
        (runtime_dll_path, expected_runtime_integrity)
    {
        verify_file_integrity(dll_path, sha256, size_bytes)?;
    }

    #[cfg(windows)]
    {
        if package_type == "exe" {
            let current_exe = std::env::current_exe()
                .map_err(|e| UpdateError::Io(format!("cannot locate current executable: {e}")))?;
            let parent = current_exe.parent().ok_or_else(|| {
                UpdateError::Io("current executable has no parent directory".into())
            })?;
            let write_probe = parent.join(format!(
                ".adult-hub-update-{}-{}.tmp",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            std::fs::write(&write_probe, b"update-write-check").map_err(|e| {
                UpdateError::Io(format!(
                    "application directory is not writable for the update: {e}"
                ))
            })?;
            let _ = std::fs::remove_file(write_probe);

            // Paths reach PowerShell only through environment variables. They are
            // never spliced into the script text, so no quote character in a path
            // can end a string literal.
            let runtime_destination = parent.join("libmpv-2.dll");
            let replace_script =
                windows_update_script(std::process::id(), runtime_dll_path.is_some());
            let powershell_bin = std::env::var_os("SystemRoot")
                .map(PathBuf::from)
                .map(|root| {
                    root.join("System32")
                        .join("WindowsPowerShell")
                        .join("v1.0")
                        .join("powershell.exe")
                })
                .filter(|p| p.is_file())
                .unwrap_or_else(|| PathBuf::from("powershell.exe"));
            let mut command = std::process::Command::new(powershell_bin);
            command
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-NoLogo",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-Command",
                    &replace_script,
                ])
                .env("AH_UPDATE_SRC", file_path)
                .env("AH_UPDATE_DST", &current_exe)
                .env(
                    "AH_UPDATE_RUNTIME_SRC",
                    runtime_dll_path.unwrap_or(file_path),
                )
                .env("AH_UPDATE_RUNTIME_DST", &runtime_destination);
            // CREATE_NO_WINDOW: a helper that flashes a console window looks
            // like a crash to the user, and there is nothing to read there.
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
            command
                .spawn()
                .map_err(|e| UpdateError::Io(format!("failed to schedule EXE replacement: {e}")))?;
            std::process::exit(0);
        } else {
            Err(UpdateError::DownloadFailed(format!(
                "Windows updates require an EXE package, got package type '{package_type}'"
            )))
        }
    }

    #[cfg(not(windows))]
    {
        if package_type == "deb" {
            // Hand off to system installer (e.g. xdg-open or software center)
            let _ = std::process::Command::new("xdg-open")
                .arg(file_path)
                .spawn();
        } else if package_type == "appimage" {
            // Check if AppImage path is writable
            if let Ok(appimage_env) = std::env::var("APPIMAGE") {
                let current_path = PathBuf::from(&appimage_env);
                if let Some(parent) = current_path.parent() {
                    let test_file = parent.join(".adult-hub-write-test.tmp");
                    if std::fs::write(&test_file, b"test").is_err() {
                        return Err(UpdateError::AppImageReadOnly(parent.display().to_string()));
                    }
                    let _ = std::fs::remove_file(&test_file);
                }

                // Prepare replacement script inside a private, randomised
                // directory. A fixed path in /tmp would be vulnerable to a
                // local symlink or file-replacement race.
                let helper_dir =
                    std::env::temp_dir().join(format!("adult-hub-update-{}", uuid::Uuid::new_v4()));
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    std::fs::DirBuilder::new()
                        .recursive(true)
                        .mode(0o700)
                        .create(&helper_dir)
                        .map_err(|e| UpdateError::Io(e.to_string()))?;
                }
                #[cfg(not(unix))]
                {
                    std::fs::create_dir_all(&helper_dir)
                        .map_err(|e| UpdateError::Io(e.to_string()))?;
                }

                let helper_script = helper_dir.join("replace-appimage.sh");
                let pid = std::process::id();
                let escape_arg = |p: &Path| -> String {
                    format!("'{}'", p.to_string_lossy().replace('\'', "'\\''"))
                };
                let cur_esc = escape_arg(&current_path);
                let cur_old_esc = escape_arg(&current_path.with_extension("AppImage.old"));
                let file_esc = escape_arg(file_path);
                let script_content = format!(
                    "#!/bin/sh\nwhile kill -0 {pid} 2>/dev/null; do sleep 0.2; done\ncp -f {cur_esc} {cur_old_esc}\nmv -f {file_esc} {cur_esc}\nchmod +x {cur_esc}\nrm -f \"$0\"\nrmdir \"$(dirname \"$0\")\" 2>/dev/null || true\nexec {cur_esc} &\n"
                );
                let mut helper_options = std::fs::OpenOptions::new();
                helper_options.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    helper_options.mode(0o700);
                }
                let mut helper_file = helper_options
                    .open(&helper_script)
                    .map_err(|e| UpdateError::Io(e.to_string()))?;
                helper_file
                    .write_all(script_content.as_bytes())
                    .map_err(|e| UpdateError::Io(e.to_string()))?;
                drop(helper_file);

                let _ = std::process::Command::new("/bin/sh")
                    .arg(&helper_script)
                    .spawn();

                std::process::exit(0);
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_windows_update_script_waits_without_a_live_process() {
        let script = windows_update_script(4242, true);
        assert!(script.contains("$appPid = 4242"));
        assert!(
            !script.contains("Wait-Process"),
            "Wait-Process raises once the PID is gone, which is the normal case"
        );
        assert!(script.contains("Get-Process -Id $appPid -ErrorAction SilentlyContinue"));
        assert!(script.contains("function Move-WithRetry"));
        assert!(script.contains("function Copy-WithRetry"));
        assert!(script.contains("Restore-Previous"));
        assert!(script.contains("adult-hub-update.log"));
    }

    #[test]
    fn test_windows_update_script_stays_parseable_and_flagged() {
        for install_runtime in [true, false] {
            let script = windows_update_script(7, install_runtime);
            assert_eq!(
                script.matches('{').count(),
                script.matches('}').count(),
                "unbalanced braces would make PowerShell reject the whole script"
            );
            let flag = if install_runtime { "$true" } else { "$false" };
            assert!(script.contains(&format!("$installRuntime = {flag}")));
            assert!(script.contains("$src = $env:AH_UPDATE_SRC"));
            assert!(script.contains("$dst = $env:AH_UPDATE_DST"));
            // Paths travel through the environment only; inlining them would let
            // a quote in a user path break the script.
            assert!(!script.contains("__APP_PID__"));
        }
    }

    #[test]
    fn test_windows_update_script_restores_the_previous_build_on_failure() {
        let script = windows_update_script(1, true);
        // Every failure path must roll back rather than leave the installation
        // without an executable.
        assert!(script.contains("Move-WithRetry $backup $dst"));
        assert!(script.contains("Move-WithRetry $runtimeBackup $runtimeDst"));
        assert!(script.contains("$started.HasExited"));
        // The backup is only dropped after the new build is known to run.
        let cleanup = script
            .find("Remove-Item -LiteralPath $backup -Force")
            .unwrap();
        let liveness = script.find("$started.HasExited").unwrap();
        assert!(cleanup > liveness);
    }
}
