//! Player events and the thread that translates libmpv events.

use super::mpv_api::error_string;
use crate::sys;
use std::ffi::{CStr, CString, c_char};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self};

#[derive(Debug, Clone)]
pub enum PlayerEvent {
    LogMessage {
        level: String,
        prefix: String,
        text: String,
    },
    FileLoaded {
        width: Option<u32>,
        height: Option<u32>,
    },
    VideoReconfig {
        width: Option<u32>,
        height: Option<u32>,
    },
    EndFile {
        eof: bool,
        error: Option<String>,
    },
    Shutdown,
}

/// The raw libmpv handle is safe to use from the event thread: libmpv
/// documents that calls on the same handle from different threads are safe.
pub(super) struct SendHandle(pub(super) *mut sys::mpv_handle);
unsafe impl Send for SendHandle {}

pub(super) fn event_loop(
    api: Arc<sys::MpvApi>,
    handle: SendHandle,
    sender: mpsc::Sender<PlayerEvent>,
    quit: Arc<AtomicBool>,
    reopen_pending: Arc<AtomicBool>,
) {
    let handle = handle.0;
    while !quit.load(Ordering::Acquire) {
        let event = unsafe { (api.mpv_wait_event)(handle, 0.25) };
        if event.is_null() {
            continue;
        }
        let event_id = unsafe { (*event).event_id };
        match event_id {
            sys::MPV_EVENT_NONE => {}
            sys::MPV_EVENT_LOG_MESSAGE => {
                let data = unsafe { (*event).data.cast::<sys::mpv_event_log_message>() };
                if data.is_null() {
                    continue;
                }
                let message = unsafe { &*data };
                let copy = |value: *const c_char| {
                    if value.is_null() {
                        String::new()
                    } else {
                        unsafe { CStr::from_ptr(value) }
                            .to_string_lossy()
                            .trim()
                            .to_owned()
                    }
                };
                let _ = sender.send(PlayerEvent::LogMessage {
                    level: copy(message.level),
                    prefix: copy(message.prefix),
                    text: copy(message.text),
                });
            }
            sys::MPV_EVENT_SHUTDOWN => {
                let _ = sender.send(PlayerEvent::Shutdown);
                break;
            }
            sys::MPV_EVENT_FILE_LOADED => {
                // The reopen attempt landed: a stop after this point is a real
                // teardown, not the replaced file's own EndFile.
                reopen_pending.store(false, Ordering::Release);
                let dwidth = get_u32_handle(&api, handle, "dwidth");
                let dheight = get_u32_handle(&api, handle, "dheight");
                let width = get_u32_handle(&api, handle, "width");
                let height = get_u32_handle(&api, handle, "height");
                let _ = sender.send(PlayerEvent::FileLoaded {
                    width: dwidth.or(width),
                    height: dheight.or(height),
                });
            }
            sys::MPV_EVENT_VIDEO_RECONFIG | sys::MPV_EVENT_PLAYBACK_RESTART => {
                let dwidth = get_u32_handle(&api, handle, "dwidth");
                let dheight = get_u32_handle(&api, handle, "dheight");
                let width = get_u32_handle(&api, handle, "width");
                let height = get_u32_handle(&api, handle, "height");
                let _ = sender.send(PlayerEvent::VideoReconfig {
                    width: dwidth.or(width),
                    height: dheight.or(height),
                });
            }
            sys::MPV_EVENT_END_FILE => {
                let data = unsafe { (*event).data.cast::<sys::mpv_event_end_file>() };
                if data.is_null() {
                    continue;
                }
                let reason = unsafe { (*data).reason };
                let error_code = unsafe { (*data).error };
                let error = if reason == sys::MPV_END_FILE_REASON_ERROR && error_code < 0 {
                    Some(unsafe { error_string(&api, error_code) })
                } else {
                    None
                };
                let _ = sender.send(PlayerEvent::EndFile {
                    eof: reason == sys::MPV_END_FILE_REASON_EOF,
                    error,
                });
            }
            _ => {}
        }
    }
}

fn get_u32_handle(api: &sys::MpvApi, handle: *mut sys::mpv_handle, name: &str) -> Option<u32> {
    let name = CString::new(name).ok()?;
    let raw = unsafe { (api.mpv_get_property_string)(handle, name.as_ptr()) };
    if raw.is_null() {
        return None;
    }
    let value = unsafe { CStr::from_ptr(raw) }
        .to_string_lossy()
        .into_owned();
    unsafe { (api.mpv_free)(raw.cast()) };
    value.parse().ok()
}
