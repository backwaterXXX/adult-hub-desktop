//! Process start-up: renderer selection, relaunch, shell handlers and the
//! decision about a session saved by an earlier build.

use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use adult_hub_client::{ServiceUrlPolicy, ServiceUrlValidation, TvItem};
use adult_hub_storage::{LocalStore, Session};
use slint::ComponentHandle;
use slint::Model;

use crate::MainWindow;
use crate::catalog::set_catalog;
use crate::context::AppContext;
use crate::fatal_startup_error;
use crate::handlers;
#[cfg(target_os = "windows")]
use crate::log_debug;
use crate::log_startup;
use crate::options::Options;
use crate::phash;
use crate::playback::show_error;
use crate::reporter::PlaybackReporter;
use crate::thumbnails;

/// Creates the main window with the OpenGL-backed winit renderer or the CPU
/// software renderer. Resolution order:
/// 1. `--renderer` from the command line, then `AH_RENDERER`; either one is
///    decisive for this run and never changes the stored preference.
/// 2. On Windows without an explicit choice, the [`probe_opengl`] result of
///    this session decides. The probe runs even when an earlier session stored
///    a software preference, so a failed GL test in an unusual execution
///    environment cannot pin a healthy desktop to the software renderer; the
///    stored `renderer_mode` is kept current for diagnostics.
/// 3. On other platforms without an explicit choice, the stored
///    `renderer_mode` preference avoids paying a failed GL start every run.
///
/// winit allows exactly one event loop per process, so a GL failure that the
/// pre-flight did not predict is answered by relaunching the process once in
/// software mode ([`try_relaunch_in_software_mode`]), never by a second
/// backend selection. Such a relaunch stores no preference. Only when a
/// relaunch is not allowed does one in-process software attempt remain, as
/// the last step before the fatal startup dialog.
pub(super) fn create_main_window(
    local_store: &LocalStore,
    options: &Options,
) -> Result<(MainWindow, bool), Box<dyn std::error::Error>> {
    let env_choice = std::env::var("AH_RENDERER")
        .ok()
        .map(|value| value.to_ascii_lowercase());
    let renderer_choice = options.renderer.clone().or(env_choice.clone());
    let stored_software = local_store
        .get_setting("renderer_mode")
        .ok()
        .flatten()
        .is_some_and(|value| value == "software");
    let explicit_gl = renderer_choice.as_deref() == Some("gl");
    let explicit_software = renderer_choice.as_deref() == Some("software");
    let explicit_choice = explicit_gl || explicit_software;

    // winit allows exactly one event loop per process, so a failed GL window
    // creation cannot be retried with a second backend selection. On Windows
    // the GPU path is therefore validated with a throwaway WGL context before
    // the one-shot selection below. An explicit `--renderer`/`AH_RENDERER`
    // choice skips the probe: the user, not the probe, decides that session.
    #[cfg(target_os = "windows")]
    let use_software = if explicit_software {
        true
    } else if explicit_gl {
        false
    } else {
        log_debug("OpenGL pre-flight probe starting");
        match probe_opengl() {
            Ok(info) => {
                log_startup(&format!("OpenGL pre-flight probe passed: {info}"));
                false
            }
            Err(reason) => {
                log_startup(&format!(
                    "OpenGL pre-flight probe failed ({reason}); selecting the software UI renderer"
                ));
                let _ = local_store.set_setting("renderer_mode", "software");
                true
            }
        }
    };
    #[cfg(not(target_os = "windows"))]
    let use_software = explicit_software || (!explicit_gl && stored_software);

    log_startup(&format!(
        "renderer decision: cli={}, AH_RENDERER={}, stored renderer_mode={}, chosen={}",
        options.renderer.as_deref().unwrap_or("unset"),
        env_choice.as_deref().unwrap_or("unset"),
        if stored_software { "software" } else { "gl" },
        if use_software { "software" } else { "gl" }
    ));

    if use_software {
        return match create_window(true) {
            Ok(ui) => Ok((ui, true)),
            Err(error) => {
                log_startup(&format!("software renderer start failed: {error}"));
                fatal_startup_error(&error.to_string());
                Err(error.into())
            }
        };
    }

    match create_window(false) {
        Ok(ui) => {
            if stored_software && !explicit_choice {
                let _ = local_store.set_setting("renderer_mode", "gl");
            }
            Ok((ui, false))
        }
        Err(gl_error) => {
            log_startup(&format!(
                "OpenGL renderer start failed after the pre-flight decision ({gl_error})"
            ));
            if explicit_gl {
                // An explicit GL choice is decisive: do not quietly switch to
                // software behind the user's back, and do not relaunch.
                fatal_startup_error(&format!(
                    "the explicitly requested OpenGL UI renderer failed: {gl_error}"
                ));
                return Err(gl_error.into());
            }
            // Exits this process when a software-mode child was spawned.
            try_relaunch_in_software_mode(&format!("OpenGL UI renderer failed: {gl_error}"));
            // Only reached when a relaunch is not allowed or could not spawn:
            // one last in-process attempt before declaring the start fatal.
            match create_window(true) {
                Ok(ui) => {
                    let _ = local_store.set_setting("renderer_mode", "software");
                    Ok((ui, true))
                }
                Err(fallback_error) => {
                    log_startup(&format!(
                        "software renderer fallback failed: {fallback_error}"
                    ));
                    fatal_startup_error(&format!(
                        "OpenGL renderer start failed ({gl_error}); \
                         software renderer fallback failed ({fallback_error})"
                    ));
                    Err(fallback_error.into())
                }
            }
        }
    }
}

fn create_window(software: bool) -> Result<MainWindow, slint::PlatformError> {
    let selector = slint::BackendSelector::new().backend_name("winit".into());
    let selector = if software {
        selector.renderer_name("software".into())
    } else {
        selector.require_opengl()
    };
    selector.select()?;
    MainWindow::new()
}

/// Relaunches this process exactly once with the software UI renderer and
/// exits; a successful relaunch never returns. Used when the GPU path fails
/// too late for the pre-flight to predict (window creation, show or event
/// loop start): winit forbids a second event loop in this process, so a fresh
/// process is the only controlled recovery. The fallback stores no
/// preference — an unusual execution environment must not pin later runs —
/// and the `AH_RENDERER_RELAUNCH` marker travels to the child, so relaunches
/// cannot chain. Returns false when relaunching is not permitted or failed.
pub(super) fn try_relaunch_in_software_mode(reason: &str) -> bool {
    if std::env::var("AH_RENDERER_RELAUNCH").is_ok_and(|value| !value.is_empty()) {
        log_startup("a software-mode relaunch already ran this session; not relaunching again");
        return false;
    }
    if std::env::var("AH_RENDERER").is_ok_and(|value| value.eq_ignore_ascii_case("gl")) {
        log_startup("AH_RENDERER=gl was requested explicitly; not relaunching in software mode");
        return false;
    }
    let Ok(executable) = std::env::current_exe() else {
        log_startup("cannot resolve the current executable for a software-mode relaunch");
        return false;
    };
    let spawned = std::process::Command::new(executable)
        .args(std::env::args_os().skip(1))
        .env("AH_RENDERER", "software")
        .env("AH_RENDERER_RELAUNCH", "1")
        .spawn();
    match spawned {
        Ok(_) => {
            log_startup(&format!(
                "relaunching once in software UI mode ({reason}); no persistent preference stored"
            ));
            std::process::exit(0);
        }
        Err(error) => {
            log_startup(&format!("software-mode relaunch could not spawn: {error}"));
            false
        }
    }
}

/// Creates a throwaway hidden window and WGL context the same way Slint's
/// glutin-backed renderer does, and reports the resulting driver strings.
/// Returns `Err` when the machine cannot support an OpenGL UI renderer.
#[cfg(target_os = "windows")]
fn probe_opengl() -> Result<String, String> {
    use std::ffi::CStr;
    use windows_sys::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{GetDC, HDC, ReleaseDC};
    use windows_sys::Win32::Graphics::OpenGL::{
        ChoosePixelFormat, GL_RENDERER, GL_VERSION, HGLRC, PFD_DOUBLEBUFFER, PFD_MAIN_PLANE,
        PFD_SUPPORT_OPENGL, PFD_TYPE_RGBA, PIXELFORMATDESCRIPTOR, SetPixelFormat, wglCreateContext,
        wglDeleteContext, wglGetProcAddress, wglMakeCurrent,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CS_OWNDC, CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassExW,
        UnregisterClassW, WNDCLASSEXW, WS_POPUP,
    };

    const PFD_DRAWING_WINDOW: u32 = 0x0010;
    const WGL_CONTEXT_MAJOR_VERSION_ARB: i32 = 0x2091;
    const WGL_CONTEXT_MINOR_VERSION_ARB: i32 = 0x2092;
    const WGL_CONTEXT_PROFILE_MASK_ARB: i32 = 0x9126;
    const WGL_CONTEXT_COMPATIBILITY_PROFILE_BIT_ARB: i32 = 0x0002;

    unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, w, l) }
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe fn gl_string(name: u32) -> String {
        use windows_sys::Win32::Graphics::OpenGL::glGetString;
        let ptr = unsafe { glGetString(name) };
        if ptr.is_null() {
            return String::new();
        }
        unsafe {
            CStr::from_ptr(ptr.cast::<i8>())
                .to_string_lossy()
                .into_owned()
        }
    }

    let last_error = || format!("Windows error {}", unsafe { GetLastError() });

    let class_name = wide("AdultHubGlProbe");
    let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
    let class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_OWNDC,
        lpfnWndProc: Some(wnd_proc),
        hInstance: instance,
        lpszClassName: class_name.as_ptr(),
        ..Default::default()
    };
    if unsafe { RegisterClassExW(&class) } == 0 {
        return Err(format!("RegisterClassExW failed: {}", last_error()));
    }
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            WS_POPUP,
            0,
            0,
            64,
            64,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        unsafe { UnregisterClassW(class_name.as_ptr(), instance) };
        return Err(format!("CreateWindowExW failed: {}", last_error()));
    }

    let result: Result<String, String>;
    let hdc = unsafe { GetDC(hwnd) };
    if hdc.is_null() {
        result = Err("GetDC failed".to_owned());
    } else {
        let mut pfd: PIXELFORMATDESCRIPTOR = unsafe { std::mem::zeroed() };
        pfd.nSize = size_of::<PIXELFORMATDESCRIPTOR>() as u16;
        pfd.nVersion = 1;
        pfd.dwFlags = PFD_SUPPORT_OPENGL | PFD_DRAWING_WINDOW | PFD_DOUBLEBUFFER;
        pfd.iPixelType = PFD_TYPE_RGBA;
        pfd.cColorBits = 32;
        pfd.cDepthBits = 24;
        pfd.cStencilBits = 8;
        pfd.iLayerType = PFD_MAIN_PLANE as u8;
        let format = unsafe { ChoosePixelFormat(hdc, &pfd) };
        if format == 0 {
            result =
                Err("no OpenGL-capable pixel format (broken or missing GPU driver)".to_owned());
        } else if unsafe { SetPixelFormat(hdc, format, &pfd) } != 1 {
            result = Err("SetPixelFormat failed".to_owned());
        } else {
            let context: HGLRC = unsafe { wglCreateContext(hdc) };
            if context.is_null() {
                result = Err(format!("wglCreateContext failed: {}", last_error()));
            } else if unsafe { wglMakeCurrent(hdc, context) } != 1 {
                unsafe { wglDeleteContext(context) };
                result = Err(format!("wglMakeCurrent failed: {}", last_error()));
            } else {
                result = (|| -> Result<String, String> {
                    // Slint's renderer needs modern WGL entry points; a driver
                    // that only offers legacy GL 1.1 cannot back it.
                    let entry =
                        unsafe { wglGetProcAddress(c"wglCreateContextAttribsARB".as_ptr().cast()) };
                    let Some(entry) = entry else {
                        return Err(
                            "wglCreateContextAttribsARB missing from the OpenGL driver".to_owned()
                        );
                    };
                    type CreateAttribs = unsafe extern "system" fn(HDC, HGLRC, *const i32) -> HGLRC;
                    let create: CreateAttribs = unsafe { std::mem::transmute(entry) };
                    let attributes = [
                        WGL_CONTEXT_MAJOR_VERSION_ARB,
                        2,
                        WGL_CONTEXT_MINOR_VERSION_ARB,
                        1,
                        WGL_CONTEXT_PROFILE_MASK_ARB,
                        WGL_CONTEXT_COMPATIBILITY_PROFILE_BIT_ARB,
                        0,
                    ];
                    let modern = unsafe { create(hdc, std::ptr::null_mut(), attributes.as_ptr()) };
                    if modern.is_null() {
                        return Err("driver refused an OpenGL 2.1 compatibility context".to_owned());
                    }
                    unsafe { wglDeleteContext(modern) };
                    let version = unsafe { gl_string(GL_VERSION) };
                    let renderer = unsafe { gl_string(GL_RENDERER) };
                    if version.is_empty() {
                        return Err("glGetString(GL_VERSION) returned nothing".to_owned());
                    }
                    Ok(format!("{version} / {renderer}"))
                })();
                unsafe {
                    wglMakeCurrent(std::ptr::null_mut(), std::ptr::null_mut());
                    wglDeleteContext(context);
                }
            }
        }
        unsafe { ReleaseDC(hwnd, hdc) };
    }
    unsafe {
        DestroyWindow(hwnd);
        UnregisterClassW(class_name.as_ptr(), instance);
    }
    result
}

/// Applies the persisted configuration before the first frame, so the UI
/// never flashes defaults that the user already changed.
pub(super) fn sync_initial_settings(
    ui: &MainWindow,
    local_store: &LocalStore,
    autoplay_active: &Arc<AtomicBool>,
    initial_resolver_url: &str,
) {
    // Synchronize initial settings to UI
    match local_store.export_non_secret_config() {
        Ok(config) => {
            let limit_mb = config.cache_limit_mb;
            thumbnails::set_cache_limit_mb_async(limit_mb.max(0) as usize);
            thumbnails::set_low_ram_mode(config.low_ram_mode);
            autoplay_active.store(config.autoplay_next, std::sync::atomic::Ordering::SeqCst);
            ui.set_autoplay_active(config.autoplay_next);
            ui.set_seek_step_sec(config.seek_step_sec);
            ui.set_seek_step_label(format!("Step: {}s", config.seek_step_sec).into());
            let limit_str = thumbnails::format_cache_limit(limit_mb);
            ui.set_cache_limit_label(format!("Cache Limit: {limit_str}").into());
            ui.set_cache_limit_mb(limit_mb);
            let used_bytes = thumbnails::current_cache_size_bytes();
            let used_str = thumbnails::format_cache_bytes(used_bytes);
            ui.set_cache_usage_text(format!("Used: {used_str} / Limit: {limit_str}").into());
            ui.set_phash_active(config.phash_on_playback);
            ui.set_low_ram_active(config.low_ram_mode);
            if let Some(url) = config
                .resolver_base_url
                .clone()
                .or_else(|| local_store.get_setting("resolver_url").ok().flatten())
            {
                ui.set_resolver_url_input(url.clone().into());
                ui.set_saved_resolver_url(url.into());
                ui.set_resolver_url_dirty(false);
            } else if !initial_resolver_url.is_empty() {
                ui.set_resolver_url_input(initial_resolver_url.into());
                ui.set_saved_resolver_url(initial_resolver_url.into());
                ui.set_resolver_url_dirty(false);
            }
            if let Some(lib_name) = config.selected_library_name {
                ui.set_current_library(lib_name.into());
            }
            let tags_model = Rc::new(slint::VecModel::from(
                config
                    .excluded_tags
                    .into_iter()
                    .map(slint::SharedString::from)
                    .collect::<Vec<_>>(),
            ));
            ui.set_excluded_tags_list(tags_model.into());
            let channels_model = Rc::new(slint::VecModel::from(
                config
                    .hidden_channel_ids
                    .into_iter()
                    .map(slint::SharedString::from)
                    .collect::<Vec<_>>(),
            ));
            ui.set_hidden_channels_list(channels_model.into());
        }
        Err(err) => {
            log::error!("Failed to load configuration: {err}");
            ui.set_status(format!("Failed to load configuration: {err}").into());
            ui.set_status_color(slint::Color::from_rgb_u8(240, 100, 100));
        }
    }
    handlers::refresh_approved_http_origins(ui, local_store);
}

/// Restores the saved session only when the user already approved cleartext
/// HTTP for its origin. Validation runs off-thread and signs the user out
/// only on definitive auth failures.
pub(super) fn restore_saved_session(
    ui: &MainWindow,
    ctx: &AppContext,
    session_origin_approved: bool,
    initial_resolver_url: &str,
    pending_http_restore: &Arc<Mutex<Option<Session>>>,
) {
    let credential_store = ctx.credential_store.clone();
    let local_store = ctx.local_store.clone();
    let home_catalog = ctx.catalog.home_catalog.clone();
    let catalog_capabilities = ctx.catalog_capabilities.clone();
    let reporter = ctx.reporter.clone();
    let phash_coord = ctx.phash_coord.clone();
    let initial_resolver_url = initial_resolver_url.to_string();
    if let Ok(Some(session)) = credential_store.get() {
        if session_origin_approved {
            activate_session(
                ui,
                &session,
                &reporter,
                &phash_coord,
                &initial_resolver_url,
                &local_store,
                &home_catalog,
                &catalog_capabilities,
                &ctx.quality_metrics,
                &ctx.session,
            );
            // A session saved by a pre-API build can point at a Jellyfin
            // server, or carry an expired Adult Hub token. Validate it in the
            // background and clear it only for definitive auth/API failures;
            // transient network errors must not log the user out.
            let weak = ui.as_weak();
            let credential_store = credential_store.clone();
            let local_store = local_store.clone();
            let server_url = session.server_url.clone();
            let access_token = session.access_token.clone();
            let expected = session.clone();
            let ctx_refresh = ctx.clone();
            std::thread::spawn(move || {
                let check = adult_hub_client::AdultHubClient::new(&server_url)
                    .map(|client| client.with_token(&access_token))
                    .and_then(|client| {
                        client.get_categories(&adult_hub_client::CatalogTaxonomyQuery {
                            offset: Some(0),
                            limit: Some(1),
                            q: None,
                        })
                    });
                match saved_session_action(&check) {
                    SavedSessionAction::Keep => return,
                    SavedSessionAction::Refresh => {
                        // Prefer the refresh token over a forced logout: access
                        // tokens live 15 minutes while the refresh token lives
                        // 30 days. Only a definitive rejection signs the user
                        // out; a transient failure keeps the session.
                        match crate::download::refresh_adult_hub_session_if_current(
                            &ctx_refresh,
                            &expected,
                        ) {
                            Ok(_) => {
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(ui) = weak.upgrade() {
                                        ui.invoke_refresh_home();
                                    }
                                });
                                return;
                            }
                            Err(error) if error.requires_sign_in() => {}
                            Err(error) => {
                                crate::log_debug(&format!(
                                    "auth: startup refresh kept the saved session: {error:?}"
                                ));
                                return;
                            }
                        }
                    }
                    SavedSessionAction::SignOut => {}
                }
                if !credential_store
                    .clear_if_current(&access_token)
                    .unwrap_or(false)
                {
                    return;
                }
                let _ = local_store.clear_session();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_is_logged_in(false);
                        ui.set_logged_in_user("".into());
                        ui.set_login_modal_visible(true);
                        ui.set_login_modal_message(
                            "The saved session is not an Adult Hub server. Sign in again.".into(),
                        );
                        ui.set_toast_message(
                        "Saved session expired or belongs to an old server. Sign in to Adult Hub again.".into(),
                    );
                        ui.set_toast_type("warning".into());
                        ui.set_toast_action_text("Sign In".into());
                        ui.set_toast_visible(true);
                    }
                });
            });
        } else {
            *pending_http_restore
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(session.clone());
            if let ServiceUrlValidation::Valid(url) =
                ServiceUrlPolicy::inspect(&session.server_url, false)
            {
                ui.set_cleartext_consent_url(url.normalized.into());
                ui.set_cleartext_consent_action("restore-session".into());
                ui.set_cleartext_consent_visible(true);
            }
            ui.set_server_url_input(session.server_url.into());
            ui.set_logged_in_user(session.username.into());
        }
    } else {
        set_catalog(ui, Vec::new());
    }
}

/// Handlers for the toast, modal and focus chrome that does not belong to a
/// single screen.
pub(super) fn install_shell_handlers(
    ui: &MainWindow,
    ctx: &AppContext,
    pending_http_restore: &Arc<Mutex<Option<Session>>>,
    initial_resolver_url: &str,
    phash_coord: &Arc<phash::PhashCoordinator>,
) {
    let local_store = ctx.local_store.clone();
    let home_catalog = ctx.catalog.home_catalog.clone();
    let catalog_capabilities = ctx.catalog_capabilities.clone();
    let quality_metrics = ctx.quality_metrics.clone();
    let reporter = ctx.reporter.clone();
    let session_state = ctx.session.clone();
    let initial_resolver_url = initial_resolver_url.to_string();
    let pending_http_restore = pending_http_restore.clone();
    {
        let weak = ui.as_weak();
        ui.on_open_resolver_settings(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_resolver_prompt_dialog_visible(false);
            ui.set_toast_visible(false);
            ui.set_active_screen("settings".into());
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_close_resolver_prompt(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_resolver_prompt_dialog_visible(false);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_close_login_modal(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_login_modal_visible(false);
        });
    }
    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        let home_catalog = home_catalog.clone();
        let pending_http_restore = pending_http_restore.clone();
        let reporter = reporter.clone();
        let phash_coord = phash_coord.clone();
        let session_state = session_state.clone();
        let initial_resolver_url = initial_resolver_url.clone();
        ui.on_accept_cleartext_http_consent(move || {
            let Some(ui) = weak.upgrade() else { return };
            let url = ui.get_cleartext_consent_url().to_string();
            let service_url = match ServiceUrlPolicy::inspect(&url, false) {
                ServiceUrlValidation::Valid(url) if url.uses_cleartext => url,
                ServiceUrlValidation::Valid(_) => {
                    ui.set_cleartext_consent_visible(false);
                    show_error(&ui, "Consent is only required for local HTTP servers");
                    return;
                }
                ServiceUrlValidation::Invalid(error) => {
                    ui.set_cleartext_consent_visible(false);
                    show_error(&ui, error);
                    return;
                }
            };
            if let Err(error) = local_store.approve_cleartext_origin(&service_url.origin) {
                show_error(&ui, format!("Could not save HTTP consent: {error}"));
                return;
            }
            let action = ui.get_cleartext_consent_action().to_string();
            ui.set_cleartext_consent_visible(false);
            ui.set_cleartext_consent_action("".into());
            handlers::refresh_approved_http_origins(&ui, &local_store);
            match action.as_str() {
                "login" => ui.invoke_perform_login(
                    ui.get_server_url_input(),
                    ui.get_username_input(),
                    ui.get_password_input(),
                ),
                "resolver-save" => ui.invoke_save_resolver_url(ui.get_resolver_url_input()),
                "resolver-test" => ui.invoke_test_resolver_connection(),
                "check-connections" => ui.invoke_check_connections(),
                "restore-session" => {
                    if let Some(session) = pending_http_restore
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take()
                    {
                        let resolver_url = if initial_resolver_url.is_empty() {
                            session.server_url.clone()
                        } else {
                            initial_resolver_url.clone()
                        };
                        activate_session(
                            &ui,
                            &session,
                            &reporter,
                            &phash_coord,
                            &resolver_url,
                            &local_store,
                            &home_catalog,
                            &catalog_capabilities,
                            &quality_metrics,
                            &session_state,
                        );
                    }
                }
                _ => {}
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_dismiss_cleartext_http_consent(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_cleartext_consent_visible(false);
            ui.set_cleartext_consent_action("".into());
        });
    }
    {
        let weak = ui.as_weak();
        let local_store = local_store.clone();
        ui.on_toast_action_clicked(move || {
            let Some(ui) = weak.upgrade() else { return };
            let action = ui.get_toast_action_text().to_string();
            let remove_id = ui.get_toast_remove_item_id().to_string();
            ui.set_toast_visible(false);
            ui.set_toast_remove_item_id("".into());
            if action == "Configure" {
                ui.set_resolver_prompt_dialog_visible(false);
                ui.set_active_screen("settings".into());
            } else if action == "Sign In" {
                ui.set_login_modal_visible(true);
            } else if action == "Remove" && !remove_id.is_empty() {
                if let Err(error) = local_store.forget_item(&remove_id) {
                    ui.set_status(format!("Could not remove unavailable item: {error}").into());
                    ui.set_status_color(slint::Color::from_rgb_u8(244, 67, 54));
                } else {
                    ui.set_status("Unavailable item removed from history".into());
                    ui.set_status_color(slint::Color::from_rgb_u8(140, 200, 160));
                    ui.invoke_refresh_home();
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_toast_dismiss(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_toast_visible(false);
            ui.set_toast_remove_item_id("".into());
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_activate_focused_card(move || {
            let Some(ui) = weak.upgrade() else { return };
            let idx = ui.get_focused_card_index();
            if idx < 0 {
                return;
            }
            let items = ui.get_catalog_items();
            if let Some(card) = items.row_data(idx as usize) {
                ui.invoke_play_item(card.id);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_activate_focused_channel_card(move || {
            let Some(ui) = weak.upgrade() else { return };
            let idx = ui.get_focused_channel_card_index() as usize;
            let items = ui.get_channel_items();
            if let Some(card) = items.row_data(idx) {
                ui.invoke_play_item(card.id);
            }
        });
    }
}

/// Runs on a background thread at start-up: hands SQLite free pages back to the
/// filesystem once enough of them piled up.
pub(super) fn compact_local_store(local_store: &adult_hub_storage::LocalStore) {
    match local_store.reclaimable_bytes() {
        Ok(bytes) if bytes >= MIN_RECLAIM_BYTES => match local_store.vacuum() {
            Ok(()) => crate::log_debug(&format!("store: vacuum reclaimed {bytes} bytes")),
            Err(error) => crate::log_debug(&format!("store: vacuum failed: {error}")),
        },
        Ok(_) => {}
        Err(error) => crate::log_debug(&format!("store: cannot read freelist: {error}")),
    }
}

/// Below this the rewrite costs more than it frees.
const MIN_RECLAIM_BYTES: i64 = 16 * 1024 * 1024;

pub(super) fn apply_session_thumbnail_urls(session: &Session, resolver_url: &str) {
    let effective_resolver_url = if resolver_url.is_empty() {
        session.server_url.as_str()
    } else {
        resolver_url
    };
    crate::thumbnails::set_resolver_base_url(effective_resolver_url);
    crate::thumbnails::set_resolver_auth_token(Some(&session.access_token));
}

/// What startup should do with a session saved by an earlier build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SavedSessionAction {
    /// The server accepted the token (or failed transiently): stay signed in.
    Keep,
    /// The access token expired: try the refresh token before signing out.
    Refresh,
    /// The server does not know this session at all (old Jellyfin server).
    SignOut,
}

fn saved_session_action<T>(
    check: &Result<T, adult_hub_client::AdultHubError>,
) -> SavedSessionAction {
    match check {
        Ok(_) => SavedSessionAction::Keep,
        Err(adult_hub_client::AdultHubError::Unauthorized { .. }) => SavedSessionAction::Refresh,
        Err(adult_hub_client::AdultHubError::NotFound(_)) => SavedSessionAction::SignOut,
        // Timeouts, connection failures and 5xx responses must never log the
        // user out; the next request can still succeed.
        Err(_) => SavedSessionAction::Keep,
    }
}

#[allow(clippy::too_many_arguments)]
fn activate_session(
    ui: &MainWindow,
    session: &Session,
    reporter: &PlaybackReporter,
    phash_coord: &phash::PhashCoordinator,
    resolver_url: &str,
    local_store: &LocalStore,
    home_catalog: &Arc<Mutex<Vec<TvItem>>>,
    catalog_capabilities: &crate::handlers::browsing::capabilities::SharedCapabilities,
    quality_metrics: &crate::quality_metrics::SharedQualityMetrics,
    session_state: &crate::context::SessionState,
) {
    // A restored session is a session like any other: it opens a generation, so
    // a screen painted by it can be told apart from one painted by an account
    // that signs in later, and everything learned for the previous account is
    // dropped before the cache below is read.
    session_state.begin(crate::context::SessionIdentity::new(
        session.server_url.clone(),
        session.username.clone(),
    ));
    // A restored session reads the same per-account local rows as a fresh
    // sign-in, and never the rows of the account before it.
    local_store.set_account_scope(&adult_hub_storage::account_scope_key(
        &session.server_url,
        &session.username,
    ));
    reporter.set_auth(
        Some(session.server_url.clone()),
        Some(session.access_token.clone()),
    );
    let effective_resolver_url = if resolver_url.is_empty() {
        session.server_url.as_str()
    } else {
        resolver_url
    };
    apply_session_thumbnail_urls(session, effective_resolver_url);
    phash_coord.update_auth(effective_resolver_url, Some(&session.access_token));
    ui.set_is_logged_in(true);
    ui.set_logged_in_user(session.username.clone().into());
    ui.set_server_url_input(session.server_url.clone().into());
    crate::handlers::browsing::restore_saved_home_data(
        ui,
        local_store,
        &session.server_url,
        &session.username,
        home_catalog,
    );
    ui.invoke_filter_category("Latest".into());
    ui.invoke_refresh_home();
    publish_catalog_capabilities(ui, session, catalog_capabilities, quality_metrics);
}

/// Asks the server what it supports and reflects that in the filter chips.
///
/// Runs off the UI thread once per session; a failed probe leaves the chips as
/// they are rather than guessing, and the answer is remembered for the whole
/// session so no later request repeats it.
fn publish_catalog_capabilities(
    ui: &MainWindow,
    session: &Session,
    capabilities: &crate::handlers::browsing::capabilities::SharedCapabilities,
    quality_metrics: &crate::quality_metrics::SharedQualityMetrics,
) {
    use crate::handlers::browsing::capabilities;
    // One probe answers both questions, so it is repeated only while either
    // answer is missing.
    if capabilities::cached_capabilities(capabilities).is_some()
        && crate::quality_metrics::cached_quality_metrics(
            quality_metrics,
            Some(&crate::quality_metrics::scope_key(
                &session.server_url,
                &session.username,
            )),
        )
        .is_some()
    {
        return;
    }
    let server_url = session.server_url.clone();
    let quality_key = crate::quality_metrics::scope_key(&session.server_url, &session.username);
    let capabilities = capabilities.clone();
    let quality_metrics = quality_metrics.clone();
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let Ok(client) = adult_hub_client::AdultHubClient::new(&server_url) else {
            return;
        };
        let Ok(version) = client.discover_version() else {
            return;
        };
        let caps = capabilities::capabilities_for_version(&version.server_version);
        capabilities::remember_capabilities(&capabilities, caps);
        // A server that announced no metrics contract stores `None`, which keeps
        // every later report on v1 instead of guessing.
        crate::quality_metrics::remember_from_version(&quality_metrics, &quality_key, &version);
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_catalog_extended_filters_available(caps.extended_filters);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use adult_hub_client::AdultHubError;

    #[test]
    fn startup_session_decisions_keep_transient_failures_signed_in() {
        let ok: Result<(), AdultHubError> = Ok(());
        assert_eq!(saved_session_action(&ok), SavedSessionAction::Keep);

        let timeout: Result<(), AdultHubError> = Err(AdultHubError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "timeout",
        )));
        assert_eq!(saved_session_action(&timeout), SavedSessionAction::Keep);

        let server_error: Result<(), AdultHubError> = Err(AdultHubError::Api {
            status: 503,
            message: "unavailable".into(),
            code: None,
        });
        assert_eq!(
            saved_session_action(&server_error),
            SavedSessionAction::Keep
        );
    }

    #[test]
    fn startup_session_decisions_refresh_expired_tokens_and_drop_unknown_sessions() {
        let expired: Result<(), AdultHubError> = Err(AdultHubError::Unauthorized {
            status: 401,
            message: "expired".into(),
        });
        assert_eq!(saved_session_action(&expired), SavedSessionAction::Refresh);

        let old_server: Result<(), AdultHubError> =
            Err(AdultHubError::NotFound("not an Adult Hub server".into()));
        assert_eq!(
            saved_session_action(&old_server),
            SavedSessionAction::SignOut
        );
    }

    #[test]
    fn test_apply_session_thumbnail_urls_configures_resolver_origin_and_token() {
        let session = Session {
            server_url: "https://adulthub.example:8090".into(),
            user_id: "user-1".into(),
            username: "tester".into(),
            access_token: "token-abc".into(),
            server_name: "Adult Hub".into(),
            refresh_token: None,
        };

        apply_session_thumbnail_urls(&session, "");
        assert!(crate::thumbnails::resolve_resolver_thumbnail_url("/img/poster.jpg").is_some());

        apply_session_thumbnail_urls(&session, "https://resolver.example");
        assert_eq!(
            crate::thumbnails::resolve_resolver_thumbnail_url("/img/poster.jpg"),
            Some("https://resolver.example/img/poster.jpg".into())
        );

        crate::thumbnails::set_resolver_auth_token(None);
        crate::thumbnails::set_resolver_base_url("");
    }
}
