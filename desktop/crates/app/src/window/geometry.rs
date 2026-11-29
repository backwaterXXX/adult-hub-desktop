//! Persist and restore the native window rectangle.
//!
//! Geometry is stored in physical pixels: the unit winit reports and the only
//! one that survives a DPI change without compounding.

use adult_hub_storage::LocalStore;
use slint::ComponentHandle;
use slint::winit_030::{WinitWindowAccessor, winit};

use crate::MainWindow;
use crate::log_startup;

const WINDOW_GEOMETRY_KEY: &str = "window_geometry";

/// Smallest window accepted when restoring a saved rect, in physical pixels.
const MIN_RESTORE_WIDTH: u32 = 640;

const MIN_RESTORE_HEIGHT: u32 = 480;

/// Above any real window a saved extent can reach. Values past this came from
/// the historic physical/logical double-scaling bug and are rejected so the
/// restore falls back to the default size.
const MAX_GEOMETRY_EXTENT: u32 = 16384;

/// Overlap a saved rect must keep with a live monitor to be considered
/// reachable. Anything less comes back without a grabbable title bar.
const MIN_VISIBLE_OVERLAP_WIDTH: i32 = 120;

const MIN_VISIBLE_OVERLAP_HEIGHT: i32 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MonitorRect {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

impl MonitorRect {
    fn right(self) -> i32 {
        self.x + self.width as i32
    }

    fn bottom(self) -> i32 {
        self.y + self.height as i32
    }
}

/// Window rectangle in physical pixels (winit's native unit), plus the
/// maximized flag. The ordinary (un-maximized) rect is always stored:
/// [`geometry_to_store`] keeps the last normal rect while the window is
/// maximized, so un-maximizing after a restart returns to that size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WindowGeometry {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    maximized: bool,
}

impl WindowGeometry {
    fn right(self) -> i32 {
        self.x
            .saturating_add(self.width.min(i32::MAX as u32) as i32)
    }

    fn bottom(self) -> i32 {
        self.y
            .saturating_add(self.height.min(i32::MAX as u32) as i32)
    }

    fn reaches(self, monitor: MonitorRect) -> bool {
        let overlap_width = self.right().min(monitor.right()) - self.x.max(monitor.x);
        let overlap_height = self.bottom().min(monitor.bottom()) - self.y.max(monitor.y);
        overlap_width >= MIN_VISIBLE_OVERLAP_WIDTH && overlap_height >= MIN_VISIBLE_OVERLAP_HEIGHT
    }

    fn encode(self) -> String {
        format!(
            "{},{},{},{},{}",
            self.x, self.y, self.width, self.height, self.maximized as u8
        )
    }

    fn decode(value: &str) -> Option<Self> {
        let mut fields = value.trim().split(',');
        let geometry = Self {
            x: fields.next()?.parse().ok()?,
            y: fields.next()?.parse().ok()?,
            width: fields.next()?.parse().ok()?,
            height: fields.next()?.parse().ok()?,
            maximized: fields.next()?.parse::<u8>().ok()? != 0,
        };
        let sane = geometry.width > 0
            && geometry.height > 0
            && geometry.width <= MAX_GEOMETRY_EXTENT
            && geometry.height <= MAX_GEOMETRY_EXTENT;
        sane.then_some(geometry)
    }

    /// Fit a saved rect to the monitors that are connected right now.
    /// Clamps bloated/corrupted dimensions to the monitor's usable work area
    /// and ensures the title bar remains accessible even on multi-monitor
    /// layouts with negative coordinates.
    fn constrained_to(self, monitors: &[MonitorRect]) -> Self {
        let Some(largest) = monitors
            .iter()
            .max_by_key(|monitor| u64::from(monitor.width) * u64::from(monitor.height))
            .copied()
        else {
            return self;
        };
        // Windows anchors the desktop origin at the primary monitor, so a window
        // that lived there should come back there rather than on a second screen.
        let home = monitors
            .iter()
            .find(|monitor| monitor.x == 0 && monitor.y == 0)
            .copied()
            .unwrap_or(largest);
        let mut restored = self;

        if let Some(target) = monitors.iter().find(|monitor| restored.reaches(**monitor)) {
            // Constrain normal window size to avoid exceeding monitor work area
            // (e.g. from historical scale compounding bugs like 3614x2328).
            let max_w = target.width.saturating_sub(40).max(MIN_RESTORE_WIDTH);
            let max_h = target.height.saturating_sub(60).max(MIN_RESTORE_HEIGHT);
            restored.width = restored.width.clamp(MIN_RESTORE_WIDTH.min(max_w), max_w);
            restored.height = restored.height.clamp(MIN_RESTORE_HEIGHT.min(max_h), max_h);

            // Ensure title bar is reachable and grabbable vertically
            if restored.y < target.y {
                restored.y = target.y;
            } else if restored.y > target.bottom() - MIN_VISIBLE_OVERLAP_HEIGHT {
                restored.y = target.bottom() - MIN_VISIBLE_OVERLAP_HEIGHT;
            }
            // Ensure title bar has horizontal overlap
            if restored.right() < target.x + MIN_VISIBLE_OVERLAP_WIDTH {
                restored.x = target.x;
            } else if restored.x > target.right() - MIN_VISIBLE_OVERLAP_WIDTH {
                restored.x = target.right() - MIN_VISIBLE_OVERLAP_WIDTH;
            }
            return restored;
        }

        // Window was outside all current monitors: clamp to home monitor work area and center
        let max_w = home.width.saturating_sub(40).max(MIN_RESTORE_WIDTH);
        let max_h = home.height.saturating_sub(60).max(MIN_RESTORE_HEIGHT);
        restored.width = restored.width.clamp(MIN_RESTORE_WIDTH.min(max_w), max_w);
        restored.height = restored.height.clamp(MIN_RESTORE_HEIGHT.min(max_h), max_h);
        restored.x = home.x + (home.width as i32 - restored.width as i32) / 2;
        restored.y = home.y + (home.height as i32 - restored.height as i32) / 2;
        if restored.y < home.y {
            restored.y = home.y;
        }
        restored
    }
}

fn default_normal_geometry(scale: f64) -> WindowGeometry {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    WindowGeometry {
        x: 100,
        y: 100,
        width: (1180.0 * scale).round() as u32,
        height: (760.0 * scale).round() as u32,
        maximized: false,
    }
}

/// A maximized window reports the whole monitor as its rectangle, so storing
/// that report would turn a later un-maximize into a full-screen sized window.
/// Keep the last ordinary rectangle and update only the flag.
fn geometry_to_store(
    current: WindowGeometry,
    previous: Option<WindowGeometry>,
    fallback_scale: f64,
) -> WindowGeometry {
    if current.maximized {
        let normal = previous.unwrap_or_else(|| default_normal_geometry(fallback_scale));
        WindowGeometry {
            maximized: true,
            x: normal.x,
            y: normal.y,
            width: normal.width,
            height: normal.height,
        }
    } else {
        current
    }
}

/// Convert a saved physical-pixel rect into the logical size that must be fed
/// to Slint's window `preferred-width`/`preferred-height` properties. Slint
/// multiplies these logical values back by the window scale factor to reach the
/// physical size the window manager creates, so dividing here exactly cancels
/// that multiplication. Feeding the physical value directly (the old bug) made
/// the window grow by `scale` on every restart. The result is clamped to the
/// restore bounds so a corrupt scale cannot blow the window up again.
fn restore_logical_size(geometry: WindowGeometry, scale: f64) -> (f32, f32) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let width = (f64::from(geometry.width) / scale)
        .round()
        .clamp(320.0, f64::from(MAX_GEOMETRY_EXTENT)) as f32;
    let height = (f64::from(geometry.height) / scale)
        .round()
        .clamp(240.0, f64::from(MAX_GEOMETRY_EXTENT)) as f32;
    (width, height)
}

fn winit_monitor_rect(monitor: winit::monitor::MonitorHandle) -> MonitorRect {
    let position = monitor.position();
    let size = monitor.size();
    MonitorRect {
        x: position.x,
        y: position.y,
        width: size.width,
        height: size.height,
    }
}

/// Real, usable monitor rectangles in physical pixels. X servers without
/// usable RandR CRTCs (e.g. plain Xvfb) report an empty monitor list; winit's
/// dummy fallback monitor is a 1x1 placeholder and is filtered out, with the
/// window's own current monitor tried next.
fn monitor_rects(ui: &MainWindow) -> Vec<MonitorRect> {
    ui.window()
        .with_winit_window(|window| {
            let usable = |rect: MonitorRect| rect.width > 1 && rect.height > 1;
            let mut rects: Vec<MonitorRect> = window
                .available_monitors()
                .map(winit_monitor_rect)
                .filter(|rect| usable(*rect))
                .collect();
            if rects.is_empty() {
                rects = window
                    .current_monitor()
                    .map(winit_monitor_rect)
                    .filter(|rect| usable(*rect))
                    .into_iter()
                    .collect();
            }
            if rects.is_empty() {
                rects = window
                    .primary_monitor()
                    .map(winit_monitor_rect)
                    .filter(|rect| usable(*rect))
                    .into_iter()
                    .collect();
            }
            #[cfg(target_os = "windows")]
            if rects.is_empty() {
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
                };
                let w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
                let h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
                if w > 1 && h > 1 {
                    rects.push(MonitorRect {
                        x: 0,
                        y: 0,
                        width: w as u32,
                        height: h as u32,
                    });
                }
            }
            rects
        })
        .unwrap_or_default()
}

fn current_window_geometry(ui: &MainWindow) -> Option<WindowGeometry> {
    ui.window().with_winit_window(|window| {
        if window.is_minimized().unwrap_or(false) || window.fullscreen().is_some() {
            return None;
        }
        let position = window.outer_position().ok()?;
        let size = window.inner_size();
        // Guard: if an unmaximized window matches or exceeds the monitor dimensions,
        // it is in a transient fullscreen exit state before native resize completes;
        // reject it to protect the saved normal window geometry.
        if !window.is_maximized() {
            if let Some(mon) = window.current_monitor() {
                let mon_size = mon.size();
                if size.width >= mon_size.width && size.height >= mon_size.height {
                    crate::log_debug("current_window_geometry: window dimensions match or exceed monitor in unmaximized state; rejecting as transient");
                    return None;
                }
            }
        }
        // Physical pixels: this is the single unit the saved geometry uses.
        let sane = size.width > 0
            && size.height > 0
            && size.width <= MAX_GEOMETRY_EXTENT
            && size.height <= MAX_GEOMETRY_EXTENT;
        sane.then_some(WindowGeometry {
            x: position.x,
            y: position.y,
            width: size.width,
            height: size.height,
            maximized: window.is_maximized(),
        })
    })?
}

pub(super) fn persist_window_geometry(ui: &MainWindow, local_store: &LocalStore, reason: &str) {
    if ui.get_is_fullscreen() {
        return;
    }
    let is_fullscreen_winit = ui
        .window()
        .with_winit_window(|w| w.fullscreen().is_some())
        .unwrap_or(false);
    if is_fullscreen_winit {
        return;
    }
    let Some(current) = current_window_geometry(ui) else {
        return;
    };
    let scale = ui
        .window()
        .with_winit_window(|window| window.scale_factor())
        .unwrap_or(1.0);
    let previous = local_store
        .get_setting(WINDOW_GEOMETRY_KEY)
        .ok()
        .flatten()
        .and_then(|value| WindowGeometry::decode(&value));
    let stored = geometry_to_store(current, previous, scale);
    if previous == Some(stored) {
        return;
    }
    log_startup(&format!(
        "window geometry saved ({reason}): {} (physical px)",
        stored.encode()
    ));
    let _ = local_store.set_setting(WINDOW_GEOMETRY_KEY, &stored.encode());
}

fn calculate_restored_geometry(
    saved: WindowGeometry,
    monitors: &[MonitorRect],
    scale: f64,
    allow_fallback: bool,
) -> Option<(WindowGeometry, f32, f32)> {
    if monitors.is_empty() {
        if allow_fallback {
            let fallback_rect = WindowGeometry {
                x: 100,
                y: 100,
                width: 1180,
                height: 760,
                maximized: saved.maximized,
            };
            let (w, h) = restore_logical_size(fallback_rect, scale);
            Some((fallback_rect, w, h))
        } else {
            None
        }
    } else {
        let validated = saved.constrained_to(monitors);
        let (w, h) = restore_logical_size(validated, scale);
        Some((validated, w, h))
    }
}

/// Apply the saved window rectangle once the winit window exists. It must run
/// after the window has been created: only then are the live monitor list and
/// the DPI scale factor queryable, which the validation and the physical to
/// logical size conversion both depend on.
///
/// Returns `true` when the geometry was applied with real monitor data (or safe
/// fallback when permitted), or when there is nothing saved (no action needed).
/// Returns `false` when the monitor list was temporarily empty and fallback was
/// not yet allowed: the caller should retry rather than treating this as a
/// final result, and must not persist the transient window state until `true` is
/// returned.
pub(super) fn apply_saved_window_geometry(
    ui: &MainWindow,
    local_store: &LocalStore,
    allow_fallback: bool,
) -> bool {
    let Some(raw) = local_store.get_setting(WINDOW_GEOMETRY_KEY).ok().flatten() else {
        log_startup("window geometry: nothing saved, keeping the default window rect");
        ui.set_app_ready(true);
        return true;
    };
    let Some(saved) = WindowGeometry::decode(&raw) else {
        log_startup(&format!(
            "window geometry: stored value \"{raw}\" is not a valid physical rect, \
             keeping the default window rect"
        ));
        ui.set_app_ready(true);
        return true;
    };

    // Query the live scale factor. On Windows the compositor sets the DPI
    // for a window only after it has been associated with a monitor; before
    // that, winit returns 1.0 as a placeholder. We detect this race by
    // checking the monitor list: if no real monitors are visible yet, the
    // scale factor is also unreliable, so defer the restore unless fallback is forced.
    let monitors = monitor_rects(ui);
    let scale = ui
        .window()
        .with_winit_window(|window| window.scale_factor())
        .unwrap_or(1.0);
    let scale = if scale.is_finite() && (0.1..=10.0).contains(&scale) {
        scale
    } else {
        log_startup(&format!(
            "window geometry: implausible scale factor {scale}, assuming 1.0"
        ));
        1.0
    };

    if monitors.is_empty() {
        if !allow_fallback {
            log_startup(&format!(
                "window geometry: no monitor information available yet for {}, \
                 deferring restore until monitors are queryable",
                saved.encode()
            ));
            return false;
        } else {
            log_startup(&format!(
                "window geometry: monitor query timeout after retries, applying safe fallback for {}",
                saved.encode()
            ));
        }
    }

    let Some((validated, width, height)) =
        calculate_restored_geometry(saved, &monitors, scale, allow_fallback)
    else {
        return false;
    };

    if !monitors.is_empty() && validated != saved {
        log_startup(&format!(
            "window geometry: repaired saved rect {} to fit {} live monitor(s) -> {}",
            saved.encode(),
            monitors.len(),
            validated.encode()
        ));
    }

    // Drive the restored size through Slint's preferred-size properties: a raw
    // winit request is overridden when Slint applies the .slint defaults. The
    // property is a logical length, so the physical rect is divided by the
    // window's scale factor here and nowhere else.
    ui.set_window_target_width(width);
    ui.set_window_target_height(height);
    ui.window().set_position(slint::WindowPosition::Physical(
        slint::PhysicalPosition::new(validated.x, validated.y),
    ));
    if validated.maximized {
        ui.window().set_maximized(true);
        ui.window()
            .with_winit_window(|window| window.set_maximized(true));
    }

    if monitors.is_empty() {
        log_startup(&format!(
            "window geometry applied (safe fallback): {} at scale {scale:.2}, \
             target {width:.0}x{height:.0} logical (maximized: {})",
            validated.encode(),
            validated.maximized
        ));
    } else {
        log_startup(&format!(
            "window geometry applied: {} at scale {scale:.2} on {} monitor(s), \
             target {width:.0}x{height:.0} logical (maximized: {})",
            validated.encode(),
            monitors.len(),
            validated.maximized
        ));
    }
    ui.set_app_ready(true);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_geometry_round_trips_the_saved_setting() {
        let geometry = WindowGeometry {
            x: -120,
            y: 40,
            width: 1280,
            height: 720,
            maximized: true,
        };
        assert_eq!(WindowGeometry::decode(&geometry.encode()), Some(geometry));
        assert_eq!(WindowGeometry::decode("wide,screen,window,0,0"), None);
        assert_eq!(WindowGeometry::decode("0,0,0,0,0"), None);
        assert_eq!(WindowGeometry::decode("0,0,800,600"), None);
    }

    #[test]
    fn restored_geometry_returns_to_a_connected_monitor() {
        let primary = MonitorRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let off_screen = WindowGeometry {
            x: 2600,
            y: 100,
            width: 1280,
            height: 720,
            maximized: false,
        };
        let restored = off_screen.constrained_to(&[primary]);
        assert_eq!((restored.x, restored.y), (320, 180));
        assert!(restored.reaches(primary));

        let reachable = WindowGeometry {
            x: 100,
            y: 120,
            width: 1200,
            height: 800,
            maximized: false,
        };
        assert_eq!(reachable.constrained_to(&[primary]), reachable);

        let oversized = WindowGeometry {
            x: 100,
            y: 120,
            width: 4000,
            height: 3000,
            maximized: false,
        };
        let clamped = oversized.constrained_to(&[primary]);
        assert_eq!((clamped.width, clamped.height), (1880, 1020));

        assert_eq!(off_screen.constrained_to(&[]), off_screen);
    }

    #[test]
    fn bloated_geometry_is_repaired_to_fit_monitor_work_area() {
        // A geometry bloated by previous 1.75x multiplying (e.g. 3614x2328)
        // must be clamped to fit inside the monitor's usable work area.
        let monitor = MonitorRect {
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
        };
        let bloated = WindowGeometry {
            x: 132,
            y: 132,
            width: 3614,
            height: 2328,
            maximized: false,
        };
        let repaired = bloated.constrained_to(&[monitor]);
        assert!(repaired.width <= monitor.width - 40);
        assert!(repaired.height <= monitor.height - 60);
        assert!(repaired.reaches(monitor));
    }

    #[test]
    fn delayed_monitor_availability_does_not_multiply_at_scale_one() {
        // Regression test for audit issue #1:
        // When monitor info is temporarily unavailable on early start,
        // geometry restore must be deferred instead of assuming scale 1.00.
        // If scale 1.00 was mistakenly applied, physical 2065x1330 at 175%
        // would become logical 2065x1330, and on render grow to 3614x2328.
        let saved_physical = WindowGeometry {
            x: 100,
            y: 100,
            width: 2065,
            height: 1330,
            maximized: false,
        };

        // When live scale is 1.75:
        let scale = 1.75;
        let (logical_w, logical_h) = restore_logical_size(saved_physical, scale);
        assert_eq!(logical_w as u32, 1180);
        assert_eq!(logical_h as u32, 760);

        // Physical realized by compositor:
        let realized_w = (logical_w as f64 * scale).round() as u32;
        let realized_h = (logical_h as f64 * scale).round() as u32;
        assert_eq!(realized_w, 2065);
        assert_eq!(realized_h, 1330);

        // If scale was mistakenly 1.00 (the bug):
        let (bug_w, _bug_h) = restore_logical_size(saved_physical, 1.00);
        assert_eq!(bug_w as u32, 2065);
        let bug_realized_w = (bug_w as f64 * scale).round() as u32;
        assert_eq!(bug_realized_w, 3614); // Exactly reproducing the audited bug
    }

    #[test]
    fn restored_geometry_keeps_a_negative_origin_offscreen_monitor() {
        // A left-of-primary extended desktop uses negative coordinates; that
        // must not be mistaken for a lost window and recentered.
        let left_monitor = MonitorRect {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let on_left_screen = WindowGeometry {
            x: -1200,
            y: 120,
            width: 1000,
            height: 700,
            maximized: false,
        };
        assert_eq!(
            on_left_screen.constrained_to(&[left_monitor]),
            on_left_screen
        );
    }

    #[test]
    fn decode_rejects_geometry_larger_than_any_real_window() {
        // The historic physical/logical doubling wrote absurd sizes such as
        // 19371x1764; refuse them so restore falls back instead of growing.
        assert_eq!(WindowGeometry::decode("100,100,19371,1764,0"), None);
        assert_eq!(
            WindowGeometry::decode("100,100,16384,1764,0"),
            Some(WindowGeometry {
                x: 100,
                y: 100,
                width: 16384,
                height: 1764,
                maximized: false
            })
        );
    }

    #[test]
    fn geometry_restarts_do_not_grow_the_window_at_any_dpi_scale() {
        // Regression guard: Slint multiplies the logical target by the scale
        // factor to obtain the physical size, so the saved physical value must
        // survive restore -> show -> persist. Fractional scales cannot always
        // round-trip exactly (1180px at 150% is 786.67 logical), so the test
        // asserts the size stays bounded and converges instead of compounding.
        for scale in [1.0_f64, 1.25, 1.5, 1.75, 2.0, 3.0] {
            let mut saved = WindowGeometry {
                x: 100,
                y: 100,
                width: 1180,
                height: 790,
                maximized: false,
            };
            let mut previous = None;
            for _ in 0..10 {
                let (logical_w, logical_h) = restore_logical_size(saved, scale);
                // Slint/winit realize the physical size from the logical one.
                let width = (logical_w as f64 * scale).round() as u32;
                let height = (logical_h as f64 * scale).round() as u32;
                if let Some((prev_w, prev_h)) = previous {
                    assert!(
                        width.abs_diff(prev_w) <= 1 && height.abs_diff(prev_h) <= 1,
                        "size moved by more than a rounding step at scale {scale}: \
                         {prev_w}x{prev_h} -> {width}x{height}"
                    );
                }
                previous = Some((width, height));
                saved.width = width;
                saved.height = height;
            }
            assert!(
                saved.width.abs_diff(1180) <= 2 && saved.height.abs_diff(790) <= 2,
                "size grew over ten restarts at scale {scale}: {}",
                saved.encode()
            );
        }
    }

    #[test]
    fn maximized_windows_keep_the_previous_normal_rectangle() {
        let normal = WindowGeometry {
            x: 100,
            y: 100,
            width: 1180,
            height: 790,
            maximized: false,
        };
        let maximized_rect = WindowGeometry {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            maximized: true,
        };
        let stored = geometry_to_store(maximized_rect, Some(normal), 1.0);
        // Only the flag changes; the size stays the ordinary rectangle so a
        // later un-maximize returns to the real window size, not the monitor.
        assert_eq!(
            stored,
            WindowGeometry {
                maximized: true,
                ..normal
            }
        );
        // A restored maximized window converts its normal size, not the
        // maximized report, so the un-maximized size is correct.
        let (logical_w, _) = restore_logical_size(stored, 1.5);
        assert_eq!(logical_w as u32, (1180.0_f64 / 1.5).round() as u32);
    }

    #[test]
    fn restore_logical_size_clamps_corrupt_scale() {
        let geometry = WindowGeometry {
            x: 0,
            y: 0,
            width: 1500,
            height: 1000,
            maximized: false,
        };
        // A non-finite or zero scale must not divide into nonsense.
        for scale in [0.0, -1.0, f64::NAN] {
            let (w, h) = restore_logical_size(geometry, scale);
            assert!(w >= 320.0 && w <= MAX_GEOMETRY_EXTENT as f32);
            assert!(h >= 240.0 && h <= MAX_GEOMETRY_EXTENT as f32);
        }
    }

    #[test]
    fn closing_maximized_keeps_the_restore_rectangle() {
        let ordinary = WindowGeometry {
            x: 320,
            y: 180,
            width: 1280,
            height: 720,
            maximized: false,
        };
        let maximized_report = WindowGeometry {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            maximized: true,
        };
        let stored = geometry_to_store(maximized_report, Some(ordinary), 1.0);
        assert_eq!(
            stored,
            WindowGeometry {
                maximized: true,
                ..ordinary
            }
        );
        assert_eq!(geometry_to_store(ordinary, Some(stored), 1.0), ordinary);
        let default_stored = geometry_to_store(maximized_report, None, 1.0);
        assert!(default_stored.maximized);
        assert_eq!(default_stored.width, 1180);
        assert_eq!(default_stored.height, 760);
    }

    #[test]
    fn restore_deferred_when_monitors_unavailable_then_succeeds_when_available() {
        let saved = WindowGeometry {
            x: 120,
            y: 80,
            width: 2065,
            height: 1330,
            maximized: true,
        };
        // 1. Initial attempt with no monitors queryable must defer (return None)
        let first_try = calculate_restored_geometry(saved, &[], 1.75, false);
        assert_eq!(
            first_try, None,
            "restore must defer when monitors are queryable: false"
        );

        // 2. Subsequent attempt when monitor becomes available must succeed
        let monitor = MonitorRect {
            x: 0,
            y: 0,
            width: 3840,
            height: 2160,
        };
        let second_try = calculate_restored_geometry(saved, &[monitor], 1.75, false);
        assert!(
            second_try.is_some(),
            "restore must succeed when monitor info arrives"
        );
        let (rect, logical_w, logical_h) = second_try.unwrap();
        assert!(rect.maximized);
        assert_eq!(rect.x, 120);
        assert_eq!(rect.y, 80);
        assert_eq!(rect.width, 2065);
        assert_eq!(rect.height, 1330);
        assert_eq!(logical_w.round() as u32, 1180);
        assert_eq!(logical_h.round() as u32, 760);
    }

    #[test]
    fn restore_permanent_missing_monitors_applies_safe_fallback_without_hang() {
        let saved = WindowGeometry {
            x: -500,
            y: -500,
            width: 9999,
            height: 9999,
            maximized: true,
        };
        // When retries expire, allow_fallback is set to true.
        // It must return a safe clamped fallback rectangle preserving maximization.
        let fallback_result = calculate_restored_geometry(saved, &[], 1.25, true);
        assert!(
            fallback_result.is_some(),
            "fallback must return a valid geometry"
        );
        let (rect, logical_w, logical_h) = fallback_result.unwrap();
        assert!(rect.maximized, "saved maximization flag must be preserved");
        assert_eq!(rect.width, 1180);
        assert_eq!(rect.height, 760);
        assert_eq!(logical_w.round() as u32, (1180.0 / 1.25_f64).round() as u32);
        assert_eq!(logical_h.round() as u32, (760.0 / 1.25_f64).round() as u32);
    }

    #[test]
    fn scale_175_converts_physical_rect_accurately_without_double_scaling() {
        // Physical rect corresponding to 1180x760 logical at scale 1.75:
        // 1180 * 1.75 = 2065 physical px
        // 760 * 1.75 = 1330 physical px
        let physical = WindowGeometry {
            x: 200,
            y: 100,
            width: 2065,
            height: 1330,
            maximized: false,
        };
        let (logical_w, logical_h) = restore_logical_size(physical, 1.75);
        assert_eq!(logical_w.round() as u32, 1180);
        assert_eq!(logical_h.round() as u32, 760);

        // Verify single conversion: physical is divided by 1.75 once, not multiplied or divided twice
        let back_to_physical_w = (logical_w as f64 * 1.75).round() as u32;
        let back_to_physical_h = (logical_h as f64 * 1.75).round() as u32;
        assert_eq!(back_to_physical_w, 2065);
        assert_eq!(back_to_physical_h, 1330);
    }

    #[test]
    fn maximized_flag_preserved_across_restore_and_fallback() {
        let normal_unmaximized = WindowGeometry {
            x: 100,
            y: 100,
            width: 1400,
            height: 900,
            maximized: false,
        };
        let normal_maximized = WindowGeometry {
            maximized: true,
            ..normal_unmaximized
        };

        let monitor = MonitorRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };

        // Case A: normal restore with live monitor
        let (applied_max, _, _) =
            calculate_restored_geometry(normal_maximized, &[monitor], 1.0, false).unwrap();
        assert!(
            applied_max.maximized,
            "maximized flag must be preserved with monitor"
        );
        assert_eq!(applied_max.width, 1400);

        let (applied_unmax, _, _) =
            calculate_restored_geometry(normal_unmaximized, &[monitor], 1.0, false).unwrap();
        assert!(
            !applied_unmax.maximized,
            "unmaximized flag must be preserved with monitor"
        );

        // Case B: fallback restore with missing monitor
        let (fallback_max, _, _) =
            calculate_restored_geometry(normal_maximized, &[], 1.0, true).unwrap();
        assert!(
            fallback_max.maximized,
            "maximized flag must be preserved in fallback"
        );

        let (fallback_unmax, _, _) =
            calculate_restored_geometry(normal_unmaximized, &[], 1.0, true).unwrap();
        assert!(
            !fallback_unmax.maximized,
            "unmaximized flag must be preserved in fallback"
        );
    }

    #[test]
    fn fullscreen_geometry_never_corrupts_saved_window_rect() {
        let normal_geometry = WindowGeometry {
            x: 100,
            y: 100,
            width: 1180,
            height: 760,
            maximized: false,
        };

        // When in fullscreen, window covers monitor (e.g. 2560x1440 at 0,0).
        // geometry_to_store should never replace the normal rectangle with fullscreen dimensions.
        let maximized_during_fs = WindowGeometry {
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
            maximized: true,
        };
        let stored = geometry_to_store(maximized_during_fs, Some(normal_geometry), 1.0);
        assert_eq!(stored.width, normal_geometry.width);
        assert_eq!(stored.height, normal_geometry.height);
        assert_eq!(stored.x, normal_geometry.x);
        assert_eq!(stored.y, normal_geometry.y);
        assert!(stored.maximized);
    }

    #[test]
    fn no_size_inflation_over_twenty_cycles_across_various_scales() {
        for scale in [1.0_f64, 1.25, 1.5, 1.75, 2.0] {
            let mut current = WindowGeometry {
                x: 80,
                y: 80,
                width: 1180,
                height: 760,
                maximized: false,
            };
            for _ in 0..20 {
                let (lw, lh) = restore_logical_size(current, scale);
                let phys_w = (lw as f64 * scale).round() as u32;
                let phys_h = (lh as f64 * scale).round() as u32;
                current.width = phys_w;
                current.height = phys_h;
            }
            assert!(
                current.width.abs_diff(1180) <= 2,
                "width drifted at scale {scale}: {}",
                current.width
            );
            assert!(
                current.height.abs_diff(760) <= 2,
                "height drifted at scale {scale}: {}",
                current.height
            );
        }
    }
}
