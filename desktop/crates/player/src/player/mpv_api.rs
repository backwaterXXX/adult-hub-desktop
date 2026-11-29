//! Dynamic loading of libmpv and the shared error-string helper.

use super::*;
use crate::sys;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::path::PathBuf;

pub(super) unsafe fn error_string(api: &sys::MpvApi, status: c_int) -> String {
    let raw = unsafe { (api.mpv_error_string)(status) };
    if raw.is_null() {
        return format!("error code {status}");
    }
    unsafe { CStr::from_ptr(raw) }
        .to_string_lossy()
        .into_owned()
}

impl sys::MpvApi {
    pub(super) fn load() -> Result<Self> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        let mut errors = Vec::new();

        if let Ok(executable) = std::env::current_exe()
            && let Some(directory) = executable.parent()
        {
            if cfg!(windows) {
                candidates.push(directory.join("libmpv-2.dll"));
                candidates.push(directory.join("mpv-2.dll"));
            } else {
                candidates.push(directory.join("libmpv.so.2"));
                candidates.push(directory.join("libmpv.so.1"));
                candidates.push(directory.join("libmpv.so"));
                candidates.push(directory.join("../lib/libmpv.so.2"));
                candidates.push(directory.join("../lib/libmpv.so"));
                candidates.push(directory.join("../lib/x86_64-linux-gnu/libmpv.so.2"));
            }
        }

        // Bare library names are deliberately not searched on Windows: LoadLibrary
        // would then look in the current directory, which may be untrusted. Only
        // the copy beside the executable is loaded there.
        if !cfg!(windows) {
            for name in ["libmpv.so.2", "libmpv.so.1", "libmpv.so"] {
                candidates.push(PathBuf::from(name));
            }
        }

        for candidate in candidates {
            match unsafe { libloading::Library::new(&candidate) } {
                Ok(library) => match unsafe { Self::from_library(library) } {
                    Ok(api) => return Ok(api),
                    Err(error) => errors.push(error.to_string()),
                },
                Err(error) => {
                    let mut detail = format!("{}: {error}", candidate.display());
                    if cfg!(windows) && candidate.is_file() {
                        detail.push_str(
                            " (the DLL exists but Windows could not load it; check its dependent DLLs and update the graphics driver for the Vulkan loader)",
                        );
                    }
                    errors.push(detail);
                }
            }
        }

        Err(PlayerError::Library(format!(
            "no usable libmpv found ({}). Windows builds require libmpv-2.dll beside the executable; \
             on Linux, install the libmpv package.",
            errors.join("; ")
        )))
    }

    unsafe fn from_library(library: libloading::Library) -> Result<Self> {
        macro_rules! symbol {
            ($name:literal, $type:ty) => {{
                let symbol: libloading::Symbol<$type> = unsafe {
                    library
                        .get(concat!($name, "\0").as_bytes())
                        .map_err(|error| PlayerError::Library(format!("{}: {error}", $name)))?
                };
                *symbol
            }};
        }

        let client_api_version = symbol!("mpv_client_api_version", unsafe extern "C" fn() -> u64);
        let version = unsafe { client_api_version() };
        if version < CLIENT_API_VERSION {
            return Err(PlayerError::Library(format!(
                "libmpv client API {}.{} is too old; {}.{} or newer is required",
                version >> 16,
                version & 0xffff,
                CLIENT_API_VERSION >> 16,
                CLIENT_API_VERSION & 0xffff,
            )));
        }

        Ok(Self {
            mpv_create: symbol!("mpv_create", unsafe extern "C" fn() -> *mut sys::mpv_handle),
            mpv_initialize: symbol!(
                "mpv_initialize",
                unsafe extern "C" fn(*mut sys::mpv_handle) -> c_int
            ),
            mpv_terminate_destroy: symbol!(
                "mpv_terminate_destroy",
                unsafe extern "C" fn(*mut sys::mpv_handle)
            ),
            mpv_set_option_string: symbol!(
                "mpv_set_option_string",
                unsafe extern "C" fn(*mut sys::mpv_handle, *const c_char, *const c_char) -> c_int
            ),
            mpv_set_property_string: symbol!(
                "mpv_set_property_string",
                unsafe extern "C" fn(*mut sys::mpv_handle, *const c_char, *const c_char) -> c_int
            ),
            mpv_get_property_string: symbol!(
                "mpv_get_property_string",
                unsafe extern "C" fn(*mut sys::mpv_handle, *const c_char) -> *mut c_char
            ),
            mpv_get_property: symbol!(
                "mpv_get_property",
                unsafe extern "C" fn(
                    *mut sys::mpv_handle,
                    *const c_char,
                    c_int,
                    *mut c_void,
                ) -> c_int
            ),
            mpv_free_node_contents: symbol!(
                "mpv_free_node_contents",
                unsafe extern "C" fn(*mut sys::mpv_node)
            ),
            mpv_free: symbol!("mpv_free", unsafe extern "C" fn(*mut c_void)),
            mpv_command: symbol!(
                "mpv_command",
                unsafe extern "C" fn(*mut sys::mpv_handle, *const *const c_char) -> c_int
            ),
            mpv_wait_event: symbol!(
                "mpv_wait_event",
                unsafe extern "C" fn(*mut sys::mpv_handle, f64) -> *mut sys::mpv_event
            ),
            mpv_request_log_messages: symbol!(
                "mpv_request_log_messages",
                unsafe extern "C" fn(*mut sys::mpv_handle, *const c_char) -> c_int
            ),
            mpv_error_string: symbol!(
                "mpv_error_string",
                unsafe extern "C" fn(c_int) -> *const c_char
            ),
            mpv_client_api_version: client_api_version,
            mpv_render_context_create: symbol!(
                "mpv_render_context_create",
                unsafe extern "C" fn(
                    *mut *mut sys::mpv_render_context,
                    *mut sys::mpv_handle,
                    *mut sys::mpv_render_param,
                ) -> c_int
            ),
            mpv_render_context_set_update_callback: symbol!(
                "mpv_render_context_set_update_callback",
                unsafe extern "C" fn(
                    *mut sys::mpv_render_context,
                    Option<unsafe extern "C" fn(*mut c_void)>,
                    *mut c_void,
                )
            ),
            mpv_render_context_render: symbol!(
                "mpv_render_context_render",
                unsafe extern "C" fn(
                    *mut sys::mpv_render_context,
                    *mut sys::mpv_render_param,
                ) -> c_int
            ),
            mpv_render_context_free: symbol!(
                "mpv_render_context_free",
                unsafe extern "C" fn(*mut sys::mpv_render_context)
            ),
            _library: library,
        })
    }
}
