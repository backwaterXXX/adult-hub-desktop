//! Demo and branding helpers that exist for manual checks, not for playback.

use slint::ComponentHandle;
use slint::winit_030::WinitWindowAccessor;

use crate::MainWindow;

pub(super) fn run_demo_shuffle(ui: &MainWindow) {
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        use std::fs;
        use std::thread::sleep;
        use std::time::Duration;

        // Step 1: Let the initial video (sample 1) play with active video and audio
        sleep(Duration::from_millis(2200));
        let _ = fs::write("/tmp/ah_demo_shuffle_step_1", "playing sample 1");

        // Step 2: Trigger Shuffle via the official Slint callback (same as clicking Shuffle)
        let _ = weak.upgrade_in_event_loop(|ui| {
            ui.invoke_play_random();
        });

        // Step 3: Resolving state with animated spinner and cut-off audio
        sleep(Duration::from_millis(700));
        let _ = fs::write("/tmp/ah_demo_shuffle_step_2", "resolving");

        // Step 4: Next video (sample 2 with 880Hz audio) loads and starts playing automatically
        sleep(Duration::from_millis(2600));
        let _ = fs::write("/tmp/ah_demo_shuffle_step_3", "playing sample 2");

        // Step 5: Completed
        let _ = fs::write("/tmp/ah_demo_shuffle_done", "done");
        sleep(Duration::from_millis(400));
        let _ = slint::invoke_from_event_loop(|| {
            let _ = slint::quit_event_loop();
        });
    });
}

pub(super) fn set_window_icon(ui: &MainWindow) {
    let Ok(image) =
        image::load_from_memory(include_bytes!("../../../assets/adult-hub-desktop.ico"))
    else {
        return;
    };
    let image = image
        .resize_exact(64, 64, image::imageops::FilterType::Lanczos3)
        .into_rgba8();
    let (width, height) = image.dimensions();
    let Ok(icon) =
        slint::winit_030::winit::window::Icon::from_rgba(image.into_raw(), width, height)
    else {
        return;
    };
    ui.window()
        .with_winit_window(|window| window.set_window_icon(Some(icon)));
}
