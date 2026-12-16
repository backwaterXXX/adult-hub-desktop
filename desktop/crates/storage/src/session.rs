//! The signed-in session: platform credential store and owner-only files.

use crate::default_db_path;
use crate::{LocalStore, Result, StorageError};
use std::path::Path;

/// CredentialStore handles active session tokens and user identity.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Session {
    pub server_url: String,
    pub user_id: String,
    pub username: String,
    pub access_token: String,
    pub server_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
}

pub struct CredentialStore {
    in_memory: std::sync::RwLock<Option<Session>>,
    /// Session file used on platforms without an OS credential store (Linux).
    /// Windows ignores it and uses Credential Manager.
    session_file: std::path::PathBuf,
}

impl Default for CredentialStore {
    fn default() -> Self {
        Self::new()
    }
}

impl CredentialStore {
    pub fn new() -> Self {
        Self::with_session_file(default_session_file())
    }

    pub fn with_session_file(session_file: std::path::PathBuf) -> Self {
        let loaded = load_platform_session(&session_file);
        Self {
            in_memory: std::sync::RwLock::new(loaded),
            session_file,
        }
    }

    pub fn save(&self, session: Session) -> Result<()> {
        let mut lock = self
            .in_memory
            .write()
            .map_err(|_| StorageError::Custom("lock error".into()))?;
        *lock = Some(session.clone());
        persist_platform_session(&self.session_file, &session)
    }

    /// Writes `updated` only while the store still holds `previous`.
    ///
    /// A sign-in that started earlier must not overwrite a session that a later
    /// sign-in, a sign-out or a token rotation has already established: the
    /// newest owner of the store wins, and the older attempt is told it lost
    /// instead of quietly replacing the account the user is now using.
    pub fn save_if_unchanged(&self, previous: Option<&Session>, updated: Session) -> Result<bool> {
        let mut current = self
            .in_memory
            .write()
            .map_err(|_| StorageError::Custom("lock error".into()))?;
        let unchanged = match (current.as_ref(), previous) {
            (None, None) => true,
            (Some(current), Some(previous)) => {
                current.access_token == previous.access_token
                    && current.server_url == previous.server_url
            }
            _ => false,
        };
        if !unchanged {
            return Ok(false);
        }
        *current = Some(updated.clone());
        persist_platform_session(&self.session_file, &updated)?;
        Ok(true)
    }

    pub fn save_if_current(&self, expected_token: &str, updated: Session) -> Result<bool> {
        let mut current = self
            .in_memory
            .write()
            .map_err(|_| StorageError::Custom("lock error".into()))?;
        if !current
            .as_ref()
            .is_some_and(|session| session.access_token == expected_token)
        {
            return Ok(false);
        }
        *current = Some(updated.clone());
        persist_platform_session(&self.session_file, &updated)?;
        Ok(true)
    }

    pub fn clear_if_current(&self, expected_token: &str) -> Result<bool> {
        let mut current = self
            .in_memory
            .write()
            .map_err(|_| StorageError::Custom("lock error".into()))?;
        if !current
            .as_ref()
            .is_some_and(|session| session.access_token == expected_token)
        {
            return Ok(false);
        }
        *current = None;
        clear_platform_session(&self.session_file)?;
        Ok(true)
    }

    pub fn get(&self) -> Result<Option<Session>> {
        let lock = self
            .in_memory
            .read()
            .map_err(|_| StorageError::Custom("lock error".into()))?;
        if lock.is_some() {
            return Ok(lock.clone());
        }
        drop(lock);
        let loaded = load_platform_session(&self.session_file);
        if loaded.is_some() {
            *self
                .in_memory
                .write()
                .map_err(|_| StorageError::Custom("lock error".into()))? = loaded.clone();
        }
        Ok(loaded)
    }

    pub fn clear(&self) -> Result<()> {
        let mut lock = self
            .in_memory
            .write()
            .map_err(|_| StorageError::Custom("lock error".into()))?;
        *lock = None;
        clear_platform_session(&self.session_file)
    }
}

/// Open options for a new file that only the owner can read and write (`0600`).
#[cfg(unix)]
fn private_file_options() -> std::fs::OpenOptions {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = std::fs::OpenOptions::new();
    options.mode(0o600);
    options
}

#[cfg(not(unix))]
fn private_file_options() -> std::fs::OpenOptions {
    std::fs::OpenOptions::new()
}

/// Create a directory that only the owner can enter (`0700` on Unix).
pub(crate) fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

/// Create an owner-only file when none exists yet, and tighten an existing
/// file to owner-only access (`0600` on Unix).
pub(crate) fn ensure_private_file(path: &Path) -> std::io::Result<()> {
    if path.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        return Ok(());
    }
    private_file_options()
        .write(true)
        .create_new(true)
        .open(path)
        .map(|_| ())
        .or_else(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                Ok(())
            } else {
                Err(error)
            }
        })
}

#[cfg(windows)]
fn load_platform_session(_session_file: &std::path::Path) -> Option<Session> {
    use std::ffi::c_void;
    use windows_sys::Win32::Security::Credentials::{
        CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW,
    };

    let target: Vec<u16> = "AdultHubDesktop/session"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
    let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) };
    if ok == 0 || credential.is_null() {
        return None;
    }
    let value = unsafe {
        let blob = (*credential).CredentialBlob;
        let len = (*credential).CredentialBlobSize as usize;
        if blob.is_null() || len == 0 {
            None
        } else {
            serde_json::from_slice(std::slice::from_raw_parts(blob, len)).ok()
        }
    };
    unsafe { CredFree(credential.cast::<c_void>()) };
    value
}

#[cfg(not(windows))]
#[allow(clippy::print_stderr)]
fn load_platform_session(session_file: &std::path::Path) -> Option<Session> {
    if !session_file.exists() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(session_file, std::fs::Permissions::from_mode(0o600));
    }
    let bytes = match std::fs::read(session_file) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("adult-hub-storage: failed to read session file: {e}");
            return None;
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(session) => Some(session),
        Err(e) => {
            eprintln!("adult-hub-storage: ignoring invalid session file: {e}");
            None
        }
    }
}

#[cfg(windows)]
fn persist_platform_session(_session_file: &std::path::Path, session: &Session) -> Result<()> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredWriteW,
    };

    let serialized = serde_json::to_vec(session)?;
    let blob_size = u32::try_from(serialized.len())
        .map_err(|_| StorageError::Custom("session data is too large".into()))?;
    let target: Vec<u16> = "AdultHubDesktop/session"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let username: Vec<u16> = session.username.encode_utf16().chain(Some(0)).collect();
    let credential = CREDENTIALW {
        Flags: 0,
        Type: CRED_TYPE_GENERIC,
        TargetName: target.as_ptr().cast_mut(),
        Comment: std::ptr::null_mut(),
        LastWritten: FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        },
        CredentialBlobSize: blob_size,
        CredentialBlob: serialized.as_ptr().cast_mut(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        AttributeCount: 0,
        Attributes: std::ptr::null_mut(),
        TargetAlias: std::ptr::null_mut(),
        UserName: username.as_ptr().cast_mut(),
    };
    let ok = unsafe { CredWriteW(&credential, 0) };
    if ok == 0 {
        return Err(StorageError::Custom(format!(
            "Windows Credential Manager rejected the session (error {})",
            std::io::Error::last_os_error()
        )));
    }
    Ok(())
}

#[cfg(not(windows))]
fn persist_platform_session(session_file: &std::path::Path, session: &Session) -> Result<()> {
    use std::io::Write;

    let serialized = serde_json::to_vec(session)?;
    let dir = session_file
        .parent()
        .ok_or_else(|| StorageError::Custom("session file has no parent directory".into()))?;
    create_private_dir(dir)?;

    // Write to a fresh owner-only file, then rename over the old one so a crash
    // never leaves a half-written session. `create_new` refuses to follow a
    // pre-existing symlink or reuse a file another process created.
    let temp = session_file.with_extension(format!("json.tmp.{}", std::process::id()));
    let _ = std::fs::remove_file(&temp);
    let mut file = private_file_options()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    file.write_all(&serialized)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temp, session_file)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(session_file, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

#[cfg(windows)]
fn clear_platform_session(_session_file: &std::path::Path) -> Result<()> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CredDeleteW};

    let target: Vec<u16> = "AdultHubDesktop/session"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
    if ok == 0 {
        let error = unsafe { GetLastError() };
        if error != 1168 {
            return Err(StorageError::Custom(format!(
                "cannot clear saved session (Windows error {error})"
            )));
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn clear_platform_session(session_file: &std::path::Path) -> Result<()> {
    match std::fs::remove_file(session_file) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Session file location next to `store.db` (used only where no OS credential
/// store is available).
pub fn default_session_file() -> std::path::PathBuf {
    default_db_path().with_file_name("session.json")
}

impl LocalStore {
    pub fn load_legacy_session(&self) -> Result<Option<Session>> {
        let Some(server_url) = self.get_setting("session_server_url")? else {
            return Ok(None);
        };
        let Some(user_id) = self.get_setting("session_user_id")? else {
            return Ok(None);
        };
        let username = self.get_setting("session_username")?.unwrap_or_default();
        let Some(access_token) = self.get_setting("session_access_token")? else {
            return Ok(None);
        };
        let server_name = self.get_setting("session_server_name")?.unwrap_or_default();
        if server_url.trim().is_empty() || access_token.trim().is_empty() {
            return Ok(None);
        }
        Ok(Some(Session {
            server_url,
            user_id,
            username,
            access_token,
            server_name,
            refresh_token: None,
        }))
    }
    pub fn clear_session(&self) -> Result<()> {
        self.remove_setting("session_server_url")?;
        self.remove_setting("session_user_id")?;
        self.remove_setting("session_username")?;
        self.remove_setting("session_access_token")?;
        self.remove_setting("session_server_name")?;
        Ok(())
    }
    pub fn get_or_create_device_id(&self) -> Result<String> {
        if let Some(id) = self.get_setting("device_id")? {
            if !id.trim().is_empty() {
                return Ok(id);
            }
        }
        let new_id = uuid::Uuid::new_v4().to_string();
        self.set_setting("device_id", &new_id)?;
        Ok(new_id)
    }
}
