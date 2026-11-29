//! OpenGL render-context wrapper around the libmpv render API.

use super::mpv_api::error_string;
use super::*;
use crate::sys;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::Arc;

/// OpenGL render context. Use only while the Slint renderer's GL context is
/// current, i.e. inside the rendering notifier callbacks.
pub struct RenderContext {
    api: Arc<sys::MpvApi>,
    context: *mut sys::mpv_render_context,
    flip_y: bool,
    update_callback: Option<Box<UpdateCallback>>,
    _player: Arc<Player>,
}

struct UpdateCallback(Box<dyn Fn() + Send>);

pub type ProcAddressFn<'a> = dyn Fn(&CStr) -> *const c_void + 'a;

impl RenderContext {
    /// Must be called during `RenderingSetup` with the OpenGL context current.
    pub fn new(
        player: &Arc<Player>,
        get_proc_address: &ProcAddressFn<'_>,
        flip_y: bool,
    ) -> Result<Self> {
        struct Resolver<'a> {
            function: &'a ProcAddressFn<'a>,
        }

        unsafe extern "C" fn resolve(ctx: *mut c_void, name: *const c_char) -> *mut c_void {
            let resolver = unsafe { &*(ctx.cast::<Resolver<'_>>()) };
            (resolver.function)(unsafe { CStr::from_ptr(name) }).cast_mut()
        }

        // SAFETY: Slint's RenderingSetup provides a borrowed `get_proc_address`
        // valid for the duration of setup; libmpv's OpenGL backend resolves all
        // GL symbols synchronously inside `mpv_render_context_create`.
        let mut resolver = Resolver {
            function: get_proc_address,
        };
        let mut init_params = sys::mpv_opengl_init_params {
            get_proc_address: Some(resolve),
            get_proc_address_ctx: (&mut resolver as *mut Resolver<'_>).cast(),
        };
        let mut params = [
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_API_TYPE,
                data: sys::MPV_RENDER_API_TYPE_OPENGL.as_ptr().cast_mut().cast(),
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
                data: (&mut init_params as *mut sys::mpv_opengl_init_params).cast(),
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_INVALID,
                data: std::ptr::null_mut(),
            },
        ];
        let mut context = std::ptr::null_mut();
        let status = unsafe {
            (player.api.mpv_render_context_create)(&mut context, player.handle, params.as_mut_ptr())
        };
        if status < 0 {
            return Err(PlayerError::Mpv(unsafe {
                error_string(&player.api, status)
            }));
        }

        Ok(Self {
            api: Arc::clone(&player.api),
            context,
            flip_y,
            update_callback: None,
            _player: Arc::clone(player),
        })
    }

    pub fn set_update_callback(&mut self, callback: impl Fn() + Send + 'static) {
        // Replace any previous callback only after clearing it in libmpv.
        unsafe {
            (self.api.mpv_render_context_set_update_callback)(
                self.context,
                None,
                std::ptr::null_mut(),
            )
        };
        let mut boxed = Box::new(UpdateCallback(Box::new(callback)));
        let data = (&mut *boxed as *mut UpdateCallback).cast();
        unsafe {
            (self.api.mpv_render_context_set_update_callback)(
                self.context,
                Some(update_trampoline),
                data,
            )
        };
        self.update_callback = Some(boxed);
    }

    /// Standard OpenGL GL_RGBA8 internal format (0x8058).
    pub const GL_RGBA8: i32 = 0x8058;

    /// Render the current mpv frame into `fbo`. The framebuffer and viewport
    /// must already be bound and set by the caller.
    pub fn render(&self, fbo: i32, width: u32, height: u32) -> Result<()> {
        self.render_with_format(fbo, width, height, Self::GL_RGBA8)
    }

    /// Render the current mpv frame into `fbo` with an explicit texture internal format.
    pub fn render_with_format(
        &self,
        fbo: i32,
        width: u32,
        height: u32,
        internal_format: i32,
    ) -> Result<()> {
        let mut fbo = sys::mpv_opengl_fbo {
            fbo,
            w: width as c_int,
            h: height as c_int,
            internal_format,
        };
        let mut flip_y: c_int = i32::from(self.flip_y);
        let mut params = [
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_OPENGL_FBO,
                data: (&mut fbo as *mut sys::mpv_opengl_fbo).cast(),
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_FLIP_Y,
                data: (&mut flip_y as *mut c_int).cast(),
            },
            sys::mpv_render_param {
                type_: sys::MPV_RENDER_PARAM_INVALID,
                data: std::ptr::null_mut(),
            },
        ];
        let status =
            unsafe { (self.api.mpv_render_context_render)(self.context, params.as_mut_ptr()) };
        if status < 0 {
            return Err(PlayerError::Mpv(unsafe { error_string(&self.api, status) }));
        }
        Ok(())
    }
}

unsafe extern "C" fn update_trampoline(data: *mut c_void) {
    let callback = unsafe { &*(data.cast::<UpdateCallback>()) };
    (callback.0)();
}

impl Drop for RenderContext {
    fn drop(&mut self) {
        unsafe {
            (self.api.mpv_render_context_set_update_callback)(
                self.context,
                None,
                std::ptr::null_mut(),
            );
            (self.api.mpv_render_context_free)(self.context);
        }
        self.update_callback = None;
    }
}
