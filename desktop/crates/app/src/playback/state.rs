//! Resume position of the item that is about to play.

use crate::session::PlaybackSessionController;
use adult_hub_client::TvItem;

/// The position to credit an item with, out of reads that may answer for another film.
///
/// A pending seek preview is what the viewer asked for and wins: libmpv reports
/// `time-pos` at the target only once the demuxer has reopened there. Otherwise the
/// player's own reading counts only while a file is loaded - during a movie switch the
/// incoming item is already the current one while mpv still plays the outgoing film, so
/// saving that reading as the new item's progress would store the wrong film's clock.
pub(crate) fn creditable_position(
    media_loaded: bool,
    preview: Option<f64>,
    player_position: Option<f64>,
) -> Option<f64> {
    preview.or_else(|| media_loaded.then_some(player_position).flatten())
}

pub fn resolve_playback_resume_ms(
    server_progress: Option<&adult_hub_client::WatchProgressDto>,
    local_store: &adult_hub_storage::LocalStore,
    session_ctrl: &PlaybackSessionController,
    item: &TvItem,
) -> Option<u64> {
    if let Some(progress) = server_progress {
        if progress.is_played {
            None
        } else if progress.position_seconds > 0 {
            Some(progress.position_seconds * 1000)
        } else {
            None
        }
    } else {
        PlaybackSessionController::resolve_item_resume_position(local_store, session_ctrl, item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn a_pending_seek_target_is_credited_instead_of_the_players_clock() {
        // The viewer jumped to 10:00; libmpv has not reopened the demuxer there yet.
        assert_eq!(
            creditable_position(true, Some(600.0), Some(12.0)),
            Some(600.0)
        );
    }

    #[test]
    fn a_player_position_counts_only_while_a_file_is_on_screen() {
        assert_eq!(creditable_position(true, None, Some(42.5)), Some(42.5));
        assert_eq!(creditable_position(true, None, None), None);
        assert_eq!(creditable_position(false, None, Some(42.5)), None);
    }

    #[test]
    fn the_incoming_film_owes_no_position_to_the_outgoing_clock() {
        // Mid-switch: `current_playing_item` is already the next title while mpv
        // still reports the previous film at 1:42:00. Nothing may be saved for the
        // incoming item from that reading.
        assert_eq!(creditable_position(false, None, Some(6_120.0)), None);
        // A seek target is film-agnostic on purpose - it belongs to whichever film
        // was on screen when it was set - so the switch paths clear it themselves
        // (`cancel_pending`) before the next item can be credited from it.
        assert_eq!(
            creditable_position(false, Some(6_400.0), Some(6_120.0)),
            Some(6_400.0)
        );
    }

    #[test]
    fn test_resolve_playback_resume_remote_truth_and_fallback() {
        struct TempDirGuard(std::path::PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let temp_dir =
            std::env::temp_dir().join(format!("ah-resume-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&temp_dir).expect("create test temp dir");
        let _guard = TempDirGuard(temp_dir.clone());
        let db_file = temp_dir.join("test.db");

        let store = adult_hub_storage::LocalStore::open(&db_file).expect("open local store");
        let session_ctrl = PlaybackSessionController::new(Arc::new(
            adult_hub_storage::LocalStore::open(&db_file).unwrap(),
        ));

        let item = TvItem {
            id: "video-test-123".into(),
            runtime_ticks: Some(1_000_000 * 10_000), // 1000s duration
            ..Default::default()
        };

        // Save local progress at 45 seconds (45_000 ms)
        store
            .save_progress("local", &item.id, 45_000, 1_000_000)
            .expect("save local");

        // 1. API mode with remote progress: remote is the truth (e.g. 120s -> 120_000ms)
        let remote_progress = adult_hub_client::WatchProgressDto {
            video_id: item.id.clone(),
            position_seconds: 120,
            duration_seconds: 1000,
            played_percentage: 12.0,
            is_played: false,
            last_watched_at: "2026-11-22T20:00:00Z".into(),
        };
        let resume_api =
            resolve_playback_resume_ms(Some(&remote_progress), &store, &session_ctrl, &item);
        assert_eq!(resume_api, Some(120_000));

        // 2. API mode with completed remote item: remote truth (is_played: true) returns None even if local has progress
        let remote_completed = adult_hub_client::WatchProgressDto {
            video_id: item.id.clone(),
            position_seconds: 980,
            duration_seconds: 1000,
            played_percentage: 98.0,
            is_played: true,
            last_watched_at: "2026-11-22T20:00:00Z".into(),
        };
        let resume_completed =
            resolve_playback_resume_ms(Some(&remote_completed), &store, &session_ctrl, &item);
        assert_eq!(resume_completed, None);

        // 3. API mode with missing / error remote progress (None): falls back to local progress
        let resume_fallback = resolve_playback_resume_ms(None, &store, &session_ctrl, &item);
        assert_eq!(resume_fallback, Some(45_000));
    }

    #[test]
    fn test_playback_completion_and_state_derivation() {
        // Duration: 100 seconds (100_000 ms)
        let duration_ms = 100_000;

        // Position 50s (50%) -> not completed
        assert!(!PlaybackSessionController::is_playback_completed(
            50_000,
            duration_ms,
            false
        ));

        // Position 89s (89%) -> not completed
        assert!(!PlaybackSessionController::is_playback_completed(
            89_000,
            duration_ms,
            false
        ));

        // Position 90s (90%) -> completed
        assert!(PlaybackSessionController::is_playback_completed(
            90_000,
            duration_ms,
            false
        ));

        // Position 95s (95%) -> completed
        assert!(PlaybackSessionController::is_playback_completed(
            95_000,
            duration_ms,
            false
        ));

        // Position 10s with is_eof = true -> completed
        assert!(PlaybackSessionController::is_playback_completed(
            10_000,
            duration_ms,
            true
        ));
    }
}
