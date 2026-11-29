//! What the player shows once a title actually finished.

use crate::MainWindow;
use adult_hub_player::Player;

/// Park on the end screen after a confirmed end of movie when autoplay is off.
///
/// mpv unloads the file at EOF, so playback is closed down but the finished
/// title stays selected (`current_playing_item`) and the item keeps its
/// metadata: the `playback-ended-visible` screen then offers Replay, Play Next
/// and Back to library, all of which already exist as callbacks.
pub fn show_finished_playback(ui: &MainWindow, player: Option<&Player>) {
    ui.set_player_media_loaded(false);
    if let Some(player) = player {
        let _ = player.stop();
    }
    ui.set_playing(false);
    ui.set_player_controls_visible(true);
    ui.set_player_more_controls_visible(false);
    ui.set_playback_ended_visible(true);
    ui.set_autoplay_countdown_sec(0);
}
