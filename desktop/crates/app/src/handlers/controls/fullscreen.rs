//! Fullscreen: window target, Win32 borderless style and geometry.

use crate::MainWindow;
use slint::ComponentHandle;
use slint::winit_030::WinitWindowAccessor;
use slint::winit_030::winit;
use std::cell::Cell;
use std::rc::Rc;

/// Window state shared by the fullscreen toggle: the current mode plus the
/// geometry that leaving fullscreen restores.
#[derive(Clone)]
struct FullscreenState {
    fullscreen: Rc<Cell<bool>>,
    was_maximized: Rc<Cell<bool>>,
    saved_normal_size: Rc<Cell<(f32, f32)>>,
    saved_normal_phys: Rc<Cell<Option<(u32, u32)>>>,
    saved_normal_pos: Rc<Cell<Option<(i32, i32)>>>,
    #[cfg(target_os = "windows")]
    saved_win32_placement:
        Rc<Cell<Option<windows_sys::Win32::UI::WindowsAndMessaging::WINDOWPLACEMENT>>>,
}

impl FullscreenState {
    fn new() -> Self {
        Self {
            fullscreen: Rc::new(Cell::new(false)),
            was_maximized: Rc::new(Cell::new(false)),
            saved_normal_size: Rc::new(Cell::new((1180.0_f32, 760.0_f32))),
            saved_normal_phys: Rc::new(Cell::new(Option::<(u32, u32)>::None)),
            saved_normal_pos: Rc::new(Cell::new(Option::<(i32, i32)>::None)),
            #[cfg(target_os = "windows")]
            saved_win32_placement: Rc::new(Cell::new(
                Option::<windows_sys::Win32::UI::WindowsAndMessaging::WINDOWPLACEMENT>::None,
            )),
        }
    }
}

pub fn install_fullscreen(ui: &MainWindow) {
    let state = FullscreenState::new();

    let toggle_fullscreen = {
        let ui_weak = ui.as_weak();
        let state = state.clone();

        Rc::new(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let is_currently_fs =
                state.fullscreen.get() || ui.get_is_fullscreen() || ui.window().is_fullscreen();
            let next_fs = !is_currently_fs;

            if next_fs {
                enter_fullscreen(&ui, &state);
            } else {
                exit_fullscreen(&ui, &state);
            }
        })
    };

    {
        let toggle = toggle_fullscreen.clone();
        ui.on_toggle_fullscreen(move || {
            toggle();
        });
    }

    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        let toggle = toggle_fullscreen.clone();
        ui.on_escape_pressed(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            handle_escape_pressed(&ui, &state, &*toggle);
        });
    }
}

/// Enters borderless fullscreen, saving the geometry that `exit_fullscreen`
/// puts back.
fn enter_fullscreen(ui: &MainWindow, state: &FullscreenState) {
    let is_max = ui.window().is_maximized();
    state.was_maximized.set(is_max);

    ui.window().with_winit_window(|window| {
        let scale = window.scale_factor();
        save_normal_geometry(ui, window, state, scale);
        apply_monitor_window_target(ui, window, scale);

        let (logical_w, logical_h) = state.saved_normal_size.get();
        crate::log_debug(&format!(
            "fullscreen: entering fullscreen (was_maximized: {is_max}, normal target size: {logical_w:.0}x{logical_h:.0})"
        ));

        state.fullscreen.set(true);
        ui.set_is_fullscreen(true);
        ui.window().set_fullscreen(true);
        window.set_fullscreen(Some(winit::window::Fullscreen::Borderless(None)));

        #[cfg(target_os = "windows")]
        apply_win32_borderless_fullscreen(window);

        window.focus_window();
        log_fullscreen_diagnostics(ui, window, true);
    });

    // Immediate frame redraw during pause or playing
    ui.window().request_redraw();
    ui.invoke_focus_keys();
}

/// Leaves fullscreen and restores the geometry saved on entry.
fn exit_fullscreen(ui: &MainWindow, state: &FullscreenState) {
    crate::log_debug("fullscreen: exiting fullscreen mode");
    state.fullscreen.set(false);
    ui.set_is_fullscreen(false);
    ui.window().set_fullscreen(false);

    ui.window().with_winit_window(|window| {
        window.set_fullscreen(None);

        #[cfg(target_os = "windows")]
        restore_win32_window_style(window, state);

        window.focus_window();
        restore_window_geometry(ui, window, state);
        log_fullscreen_diagnostics(ui, window, false);
    });

    // Immediate frame redraw during pause or playing
    ui.window().request_redraw();
    ui.invoke_focus_keys();
}

/// Saves the window rect, position and native placement before they change.
fn save_normal_geometry(
    ui: &MainWindow,
    window: &winit::window::Window,
    state: &FullscreenState,
    scale: f64,
) {
    let inner = window.inner_size();
    let normal_size = if scale > 0.0 {
        (
            (inner.width as f64 / scale) as f32,
            (inner.height as f64 / scale) as f32,
        )
    } else {
        (ui.get_window_target_width(), ui.get_window_target_height())
    };
    state.saved_normal_size.set(normal_size);
    state
        .saved_normal_phys
        .set(Some((inner.width, inner.height)));
    state
        .saved_normal_pos
        .set(window.outer_position().ok().map(|p| (p.x, p.y)));

    #[cfg(target_os = "windows")]
    {
        use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowPlacement, WINDOWPLACEMENT};

        if let Ok(handle) = window.window_handle() {
            if let RawWindowHandle::Win32(win32_handle) = handle.as_raw() {
                let hwnd = win32_handle.hwnd.get() as windows_sys::Win32::Foundation::HWND;
                let mut wp: WINDOWPLACEMENT = unsafe { std::mem::zeroed() };
                wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
                if unsafe { GetWindowPlacement(hwnd, &mut wp) } != 0 {
                    state.saved_win32_placement.set(Some(wp));
                }
            }
        }
    }
}

fn apply_monitor_window_target(ui: &MainWindow, window: &winit::window::Window, scale: f64) {
    // Query monitor dimensions and update window-target-width/height so Slint's preferred layout expands
    if let Some(mon) = window.current_monitor() {
        let msize = mon.size();
        let (mw, mh) = if scale > 0.0 {
            (
                (msize.width as f64 / scale) as f32,
                (msize.height as f64 / scale) as f32,
            )
        } else {
            (msize.width as f32, msize.height as f32)
        };
        ui.set_window_target_width(mw);
        ui.set_window_target_height(mh);
    }
}

#[cfg(target_os = "windows")]
fn apply_win32_borderless_fullscreen(window: &winit::window::Window) {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, GetWindowLongW, HWND_TOP, SWP_FRAMECHANGED, SWP_NOOWNERZORDER, SWP_SHOWWINDOW,
        SetWindowLongW, SetWindowPos, WS_MAXIMIZE, WS_OVERLAPPEDWINDOW, WS_POPUP,
    };

    if let Ok(handle) = window.window_handle() {
        if let RawWindowHandle::Win32(win32_handle) = handle.as_raw() {
            let hwnd = win32_handle.hwnd.get() as windows_sys::Win32::Foundation::HWND;
            let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
            let mut mi: MONITORINFO = unsafe { std::mem::zeroed() };
            mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if unsafe { GetMonitorInfoW(hmon, &mut mi) } != 0 {
                let x = mi.rcMonitor.left;
                let y = mi.rcMonitor.top;
                let w = mi.rcMonitor.right - mi.rcMonitor.left;
                let h = mi.rcMonitor.bottom - mi.rcMonitor.top;

                let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
                unsafe {
                    SetWindowLongW(
                        hwnd,
                        GWL_STYLE,
                        ((style & !(WS_OVERLAPPEDWINDOW | WS_MAXIMIZE)) | WS_POPUP) as i32,
                    );
                    SetWindowPos(
                        hwnd,
                        HWND_TOP,
                        x,
                        y,
                        w,
                        h,
                        SWP_FRAMECHANGED | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
                    );
                    windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(hwnd);
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(hwnd);
                }
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn restore_win32_window_style(window: &winit::window::Window, state: &FullscreenState) {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, GetWindowLongW, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
        SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowLongW, SetWindowPlacement, SetWindowPos,
        WS_OVERLAPPEDWINDOW, WS_POPUP,
    };

    if let Ok(handle) = window.window_handle() {
        if let RawWindowHandle::Win32(win32_handle) = handle.as_raw() {
            let hwnd = win32_handle.hwnd.get() as windows_sys::Win32::Foundation::HWND;
            let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
            unsafe {
                SetWindowLongW(
                    hwnd,
                    GWL_STYLE,
                    ((style & !WS_POPUP) | WS_OVERLAPPEDWINDOW) as i32,
                );
            }
            if let Some(mut wp) = state.saved_win32_placement.take() {
                unsafe {
                    if !state.was_maximized.get() {
                        wp.showCmd =
                            windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL as u32;
                        SetWindowPlacement(hwnd, &wp);
                        let norm_w =
                            (wp.rcNormalPosition.right - wp.rcNormalPosition.left).max(100);
                        let norm_h =
                            (wp.rcNormalPosition.bottom - wp.rcNormalPosition.top).max(100);
                        let norm_x = wp.rcNormalPosition.left;
                        let norm_y = wp.rcNormalPosition.top;
                        SetWindowPos(
                            hwnd,
                            0 as _,
                            norm_x,
                            norm_y,
                            norm_w,
                            norm_h,
                            SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED | SWP_SHOWWINDOW,
                        );
                    } else {
                        wp.showCmd =
                            windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWMAXIMIZED as u32;
                        SetWindowPlacement(hwnd, &wp);
                        SetWindowPos(
                            hwnd,
                            0 as _,
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE
                                | SWP_NOSIZE
                                | SWP_NOZORDER
                                | SWP_NOOWNERZORDER
                                | SWP_FRAMECHANGED,
                        );
                    }
                }
            }
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(hwnd);
                windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(hwnd);
            }
        }
    }
}

/// Puts the window back to the rect, position and maximized flag saved on entry.
fn restore_window_geometry(
    ui: &MainWindow,
    window: &winit::window::Window,
    state: &FullscreenState,
) {
    if state.was_maximized.get() {
        crate::log_debug("fullscreen: restoring previous maximized state");
        ui.window().set_maximized(true);
        window.set_maximized(true);
    } else {
        let (w, h) = state.saved_normal_size.get();
        crate::log_debug(&format!(
            "fullscreen: restoring previous normal rect: {w:.0}x{h:.0}"
        ));
        ui.set_window_target_width(w);
        ui.set_window_target_height(h);
        if let Some((pw, ph)) = state.saved_normal_phys.get() {
            let _ = window.request_inner_size(winit::dpi::PhysicalSize::new(pw, ph));
        }
        if let Some((x, y)) = state.saved_normal_pos.get() {
            window.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
            ui.window().set_position(slint::WindowPosition::Physical(
                slint::PhysicalPosition::new(x, y),
            ));
        }
        ui.window().set_maximized(false);
        window.set_maximized(false);
    }
}

/// Logs what the window manager actually did, right after a mode change.
fn log_fullscreen_diagnostics(ui: &MainWindow, window: &winit::window::Window, requested: bool) {
    let actual_winit = window.fullscreen().is_some();
    let actual_slint = ui.window().is_fullscreen();
    let inner = window.inner_size();
    let outer = window.outer_position().ok();
    let surface = ui.window().size();
    let scale = window.scale_factor();
    let monitor_info = window.current_monitor().map(|m| (m.position(), m.size()));

    let diag = format_fullscreen_diagnostics(
        requested,
        actual_winit,
        actual_slint,
        inner.width,
        inner.height,
        outer.map(|p| (p.x, p.y)),
        surface.width,
        surface.height,
        scale,
        monitor_info.map(|(p, s)| ((p.x, p.y), (s.width, s.height))),
    );
    crate::log_debug(&diag);
}

/// Escape dismisses whatever panel is layered over the player first, and only
/// leaves fullscreen when nothing else is open.
fn handle_escape_pressed(ui: &MainWindow, state: &FullscreenState, toggle: &dyn Fn()) {
    if ui.get_player_quality_panel_open() {
        ui.set_player_quality_panel_open(false);
        return;
    }
    if ui.get_player_quality_subpage_open() {
        ui.set_player_quality_subpage_open(false);
        return;
    }
    if ui.get_player_more_controls_visible() {
        ui.set_player_more_controls_visible(false);
        ui.set_player_quality_subpage_open(false);
        return;
    }
    if ui.get_player_volume_flyout_open() {
        ui.set_player_volume_flyout_open(false);
        return;
    }
    if ui.get_download_panel_open() {
        ui.set_download_panel_open(false);
        return;
    }
    if state.fullscreen.get() || ui.get_is_fullscreen() || ui.window().is_fullscreen() {
        toggle();
    } else {
        ui.invoke_navigate_back();
    }
}

pub fn format_fullscreen_diagnostics(
    requested: bool,
    actual_winit: bool,
    actual_slint: bool,
    inner_w: u32,
    inner_h: u32,
    outer_pos: Option<(i32, i32)>,
    surface_w: u32,
    surface_h: u32,
    scale: f64,
    monitor: Option<((i32, i32), (u32, u32))>,
) -> String {
    format!(
        "fullscreen diagnostics: requested={requested}, actual_winit={actual_winit}, actual_slint={actual_slint}, inner_size=({inner_w},{inner_h}), outer_pos={outer_pos:?}, surface_size=({surface_w},{surface_h}), scale={scale:.2}, monitor={monitor:?}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullscreen_diagnostics_formatting_contains_all_required_fields() {
        let text = format_fullscreen_diagnostics(
            true,
            true,
            true,
            1920,
            1080,
            Some((0, 0)),
            1920,
            1080,
            1.25,
            Some(((0, 0), (1920, 1080))),
        );
        assert!(text.contains("requested=true"));
        assert!(text.contains("actual_winit=true"));
        assert!(text.contains("actual_slint=true"));
        assert!(text.contains("inner_size=(1920,1080)"));
        assert!(text.contains("outer_pos=Some((0, 0))"));
        assert!(text.contains("surface_size=(1920,1080)"));
        assert!(text.contains("scale=1.25"));
        assert!(text.contains("monitor=Some(((0, 0), (1920, 1080)))"));
    }

    #[test]
    fn fullscreen_exit_diagnostics_preserves_unfullscreen_values() {
        let text = format_fullscreen_diagnostics(
            false,
            false,
            false,
            1180,
            790,
            Some((100, 100)),
            1180,
            790,
            1.0,
            None,
        );
        assert!(text.contains("requested=false"));
        assert!(text.contains("actual_winit=false"));
        assert!(text.contains("actual_slint=false"));
        assert!(text.contains("inner_size=(1180,790)"));
        assert!(text.contains("outer_pos=Some((100, 100))"));
        assert!(text.contains("scale=1.00"));
        assert!(text.contains("monitor=None"));
    }
}
