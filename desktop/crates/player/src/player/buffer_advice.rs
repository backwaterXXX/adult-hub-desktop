//! Consumption of the server's `adaptive_buffering` advice.
//!
//! `GET /api/v1/playback/capabilities` answers with a buffer recommendation
//! (`telegram_stream.get_adaptive_advice`) that no shipped client read until now.
//! The advice describes how much the *server* is willing to hold and send for this
//! session; it knows nothing about the client's link, so it is applied as a ceiling
//! on the forward byte budget plus a resume threshold, and never as a profile
//! replacement. `buffer_sim` measures that distinction offline.

use super::buffer::BufferProfile;
use serde_json::Value;

/// Bounds for the resume threshold taken from `rebuffer_ms`.
const MIN_PAUSE_WAIT_SECS: f64 = 0.5;
const MAX_PAUSE_WAIT_SECS: f64 = 5.0;

fn positive_f64(object: &serde_json::Map<String, Value>, key: &str) -> Option<f64> {
    object
        .get(key)
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0)
}

/// Parses an mpv byte string ("160M", "8M", "12000000").
pub(crate) fn parse_mpv_bytes(value: &str) -> Option<u64> {
    let trimmed = value.trim();
    let (digits, multiplier) = match trimmed.chars().next_back()? {
        'k' | 'K' => (&trimmed[..trimmed.len() - 1], 1_000_u64),
        'm' | 'M' => (&trimmed[..trimmed.len() - 1], 1_000_000_u64),
        'g' | 'G' => (&trimmed[..trimmed.len() - 1], 1_000_000_000_u64),
        'b' | 'B' => (&trimmed[..trimmed.len() - 1], 1_u64),
        _ => (trimmed, 1_u64),
    };
    digits
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value > 0.0)
        .map(|value| (value * multiplier as f64) as u64)
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct BufferAdvice {
    pub reason: Option<String>,
    pub target_buffer_seconds: Option<f64>,
    pub min_buffer_ms: Option<f64>,
    pub max_buffer_ms: Option<f64>,
    pub rebuffer_ms: Option<f64>,
}

/// The five mpv properties that define the playback buffer for one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveBuffer {
    pub demuxer_max_bytes: String,
    pub demuxer_max_back_bytes: String,
    pub demuxer_readahead_secs: String,
    pub cache_secs: String,
    pub cache_pause_wait: String,
}

impl EffectiveBuffer {
    pub fn from_profile(profile: BufferProfile) -> Self {
        Self {
            demuxer_max_bytes: profile.demuxer_max_bytes().to_string(),
            demuxer_max_back_bytes: profile.demuxer_max_back_bytes().to_string(),
            demuxer_readahead_secs: profile.demuxer_readahead_secs().to_string(),
            cache_secs: profile.cache_secs().to_string(),
            cache_pause_wait: profile.cache_pause_wait().to_string(),
        }
    }

    /// The values a reload of the stream that is already open has to write back.
    ///
    /// A reload changes neither the film nor its bitrate, so the ceiling priced for it
    /// stays correct; only something that *does* change those - the viewer's profile
    /// choice, advice arriving, advice being retired - replaces them. Until a client
    /// remembers them, every `loadfile` silently returned the player to the profile's
    /// own budget, so the advice governed no stream at all.
    pub fn for_stream_reload(installed: Option<&Self>, profile: BufferProfile) -> Self {
        installed
            .cloned()
            .unwrap_or_else(|| Self::from_profile(profile))
    }
}

fn format_secs(value: f64) -> String {
    let rounded = (value * 10.0).round() / 10.0;
    if rounded.fract() == 0.0 {
        (rounded as i64).to_string()
    } else {
        rounded.to_string()
    }
}

/// A seconds-valued mpv property, or `fallback` when it is not a usable number.
fn seconds(value: &str, fallback: f64) -> f64 {
    value
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(fallback)
}

/// The wider of the profile's `cache-secs` and its readahead, compared as numbers.
///
/// Both are second counts, and a string comparison would order "90" above "100",
/// handing mpv a cache smaller than the data it already read ahead.
fn wider_cache_secs(cache_secs: &str, readahead: f64) -> String {
    format_secs(seconds(cache_secs, readahead).max(readahead))
}

impl BufferAdvice {
    /// Reads the `adaptive_buffering` object. An absent, malformed or wholly
    /// unusable object yields `None`, so the caller keeps its local settings.
    pub fn from_json(value: Option<&Value>) -> Option<Self> {
        let object = value?.as_object()?;
        let advice = Self {
            reason: object
                .get("reason")
                .and_then(Value::as_str)
                .map(|value| value.trim().to_lowercase())
                .filter(|value| !value.is_empty()),
            target_buffer_seconds: positive_f64(object, "target_buffer_seconds"),
            min_buffer_ms: positive_f64(object, "min_buffer_ms"),
            max_buffer_ms: positive_f64(object, "max_buffer_ms"),
            rebuffer_ms: positive_f64(object, "rebuffer_ms"),
        };
        (advice.max_buffer_ms.is_some() || advice.rebuffer_ms.is_some()).then_some(advice)
    }

    pub fn is_memory_pressure(&self) -> bool {
        self.reason.as_deref() == Some("memory_pressure")
    }

    /// mpv settings for `profile`, narrowed by the advice.
    ///
    /// Two things move: the forward byte budget (`max_buffer_ms` converted at the
    /// stream bitrate, floored so the client is never left holding less than its own
    /// resume threshold) and `cache-pause-wait`, which `rebuffer_ms` may only
    /// shorten. Readahead seconds and the retention window stay with the profile,
    /// because they govern stall survival and rewind coverage, which the advice
    /// cannot judge.
    pub fn effective(&self, profile: BufferProfile, bitrate_bps: Option<f64>) -> EffectiveBuffer {
        let base = EffectiveBuffer::from_profile(profile);
        let readahead = seconds(&base.demuxer_readahead_secs, MIN_PAUSE_WAIT_SECS);
        let pause_wait = seconds(&base.cache_pause_wait, MIN_PAUSE_WAIT_SECS)
            .min(self.rebuffer_ms.map(|ms| ms / 1000.0).unwrap_or(f64::MAX))
            .clamp(MIN_PAUSE_WAIT_SECS, MAX_PAUSE_WAIT_SECS);

        let max_bytes = parse_mpv_bytes(&base.demuxer_max_bytes).unwrap_or(0);
        let capped = match (self.max_buffer_ms, bitrate_bps) {
            (Some(window_ms), Some(bitrate)) if window_ms > 0.0 && bitrate > 0.0 => {
                let ceiling = bitrate / 8.0 * (window_ms / 1000.0);
                let floor = bitrate / 8.0 * pause_wait;
                max_bytes.min(ceiling as u64).max(floor as u64).max(1)
            }
            _ => max_bytes,
        };

        EffectiveBuffer {
            // Re-serialising an untouched profile would turn "160M" into
            // "160000000" - a different number to mpv and a silent 4.63 % shrink -
            // and would make every caller's "nothing changed" comparison false.
            demuxer_max_bytes: if capped == max_bytes {
                base.demuxer_max_bytes.clone()
            } else {
                capped.to_string()
            },
            demuxer_max_back_bytes: base.demuxer_max_back_bytes.clone(),
            demuxer_readahead_secs: base.demuxer_readahead_secs.clone(),
            cache_secs: wider_cache_secs(&base.cache_secs, readahead),
            cache_pause_wait: format_secs(pause_wait),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn memory_pressure() -> BufferAdvice {
        BufferAdvice::from_json(Some(&json!({
            "recommended_profile": "low_memory",
            "target_buffer_seconds": 8.0,
            "min_buffer_ms": 5_000,
            "max_buffer_ms": 15_000,
            "rebuffer_ms": 2_500,
            "parallel_downloads": 1,
            "reason": "memory_pressure"
        })))
        .expect("advice parses")
    }

    #[test]
    fn parses_the_server_shape() {
        let advice = memory_pressure();
        assert_eq!(advice.target_buffer_seconds, Some(8.0));
        assert_eq!(advice.max_buffer_ms, Some(15_000.0));
        assert!(advice.is_memory_pressure());
    }

    #[test]
    fn rejects_useless_objects() {
        assert_eq!(BufferAdvice::from_json(None), None);
        assert_eq!(BufferAdvice::from_json(Some(&json!(true))), None);
        assert_eq!(BufferAdvice::from_json(Some(&json!({}))), None);
        // A profile name without any usable number cannot steer anything.
        assert_eq!(
            BufferAdvice::from_json(Some(&json!({"recommended_profile": "large"}))),
            None
        );
        assert_eq!(
            BufferAdvice::from_json(Some(&json!({"max_buffer_ms": -3, "rebuffer_ms": 0}))),
            None
        );
    }

    #[test]
    fn memory_pressure_narrows_the_byte_budget_only() {
        let advice = memory_pressure();
        let effective = advice.effective(BufferProfile::Standard, Some(6_000_000.0));
        // 15000 ms of a 6 Mbps stream is 11_250_000 B, below the 160 MB default.
        assert_eq!(effective.demuxer_max_bytes, "11250000");
        // Seconds and retention survive, so stalls and rewinds are unaffected.
        assert_eq!(effective.demuxer_readahead_secs, "45");
        assert_eq!(effective.cache_secs, "45");
        assert_eq!(effective.demuxer_max_back_bytes, "48M");
        // rebuffer_ms 2500 is longer than the 1.5 s default, so it is ignored.
        assert_eq!(effective.cache_pause_wait, "1.5");
    }

    #[test]
    fn a_shorter_resume_threshold_is_taken() {
        let advice = BufferAdvice::from_json(Some(&json!({
            "max_buffer_ms": 60_000,
            "rebuffer_ms": 800,
            "reason": "default"
        })))
        .expect("advice");
        let effective = advice.effective(BufferProfile::Large, Some(6_000_000.0));
        assert_eq!(effective.cache_pause_wait, "0.8");
        // 60 s at 6 Mbps is 45 MB, below the Large profile's 384 MB.
        assert_eq!(effective.demuxer_max_bytes, "45000000");
        assert_eq!(effective.demuxer_max_back_bytes, "96M");
    }

    #[test]
    fn a_tiny_window_cannot_starve_below_the_resume_threshold() {
        let advice = BufferAdvice::from_json(Some(
            &json!({"max_buffer_ms": 100.0, "rebuffer_ms": 2000.0}),
        ))
        .expect("advice");
        let effective = advice.effective(BufferProfile::Standard, Some(6_000_000.0));
        // 100 ms of 6 Mbps is 75 kB; the floor is 1.5 s of stream = 1_125_000 B.
        assert_eq!(effective.demuxer_max_bytes, "1125000");
    }

    #[test]
    fn without_a_bitrate_nothing_is_capped() {
        let advice = memory_pressure();
        let effective = advice.effective(BufferProfile::Large, None);
        // No byte count can be derived without a bitrate, so the profile string is
        // handed to mpv verbatim rather than re-serialised as a smaller number.
        assert_eq!(effective.demuxer_max_bytes, "384M");
        // Untouched fields keep the profile string verbatim.
        assert_eq!(effective.demuxer_max_back_bytes, "96M");
        assert_eq!(effective.demuxer_readahead_secs, "90");
    }

    #[test]
    fn an_inert_advice_is_exactly_the_profile() {
        // `buffer_ceiling` skips the live rewrite by comparing against the profile,
        // so a wide window must produce the profile's own values for every profile -
        // including the byte field, whose decimal form would never compare equal.
        let advice = BufferAdvice::from_json(Some(&json!({
            "max_buffer_ms": 3_600_000.0,
            "rebuffer_ms": 60_000.0,
            "reason": "default"
        })))
        .expect("advice");
        for profile in BufferProfile::ALL {
            for bitrate in [None, Some(6_000_000.0)] {
                assert_eq!(
                    advice.effective(profile, bitrate),
                    EffectiveBuffer::from_profile(profile),
                    "{} must be untouched by a surplus window",
                    profile.id()
                );
            }
        }
    }

    #[test]
    fn a_surplus_window_leaves_the_byte_budget_alone() {
        // 400 s of a 6 Mbps stream is 300 MB, far above Standard's 160 M, so the
        // profile wins and stays written as "160M" (167_772_164 B to mpv), not as a
        // re-serialised 160_000_000.
        let advice =
            BufferAdvice::from_json(Some(&json!({"max_buffer_ms": 400_000.0}))).expect("advice");
        let effective = advice.effective(BufferProfile::Standard, Some(6_000_000.0));
        assert_eq!(effective.demuxer_max_bytes, "160M");
    }

    #[test]
    fn cache_secs_cannot_be_outranked_by_a_fractional_readahead() {
        // `wider_cache_secs` compares numbers, but it then rounds to one decimal, so
        // a readahead with a fraction can still land above the window it promises to
        // hold. Recorded here because the shipped profiles never emit fractions.
        assert_eq!(wider_cache_secs("45", 44.9), "45");
        assert_eq!(wider_cache_secs("45", 45.0), "45");
        assert_eq!(wider_cache_secs("45", 45.1), "45.1");
        assert_eq!(wider_cache_secs("45", 450.4), "450.4");
    }

    #[test]
    fn a_profile_string_that_is_not_a_number_still_yields_a_window() {
        // `cache-secs` arrives from the profile table, so it is parseable today; the
        // fallback keeps the retention window above the readahead if that ever changes.
        assert_eq!(wider_cache_secs("not-a-number", 45.0), "45");
        assert_eq!(wider_cache_secs("NaN", 45.0), "45");
        assert_eq!(wider_cache_secs("inf", 45.0), "45");
        assert_eq!(wider_cache_secs("-1", 45.0), "45");
        assert_eq!(wider_cache_secs("0", 45.0), "45");
    }

    #[test]
    fn the_cache_window_widens_by_value_not_by_string() {
        // Every shipped profile keeps cache-secs equal to the readahead, so the
        // ordering only shows once the two diverge — and a string comparison would
        // then pick the smaller window.
        assert_eq!(wider_cache_secs("100", 90.0), "100");
        assert_eq!(wider_cache_secs("90", 100.0), "100");
        assert_eq!(wider_cache_secs("8", 15.0), "15");
        assert_eq!(wider_cache_secs("", 45.0), "45");
        for profile in BufferProfile::ALL {
            let base = EffectiveBuffer::from_profile(profile);
            assert_eq!(
                wider_cache_secs(&base.cache_secs, seconds(&base.demuxer_readahead_secs, 1.0)),
                base.cache_secs,
                "{} must keep its own cache window",
                profile.id()
            );
        }
    }

    #[test]
    fn a_reload_keeps_the_installed_ceiling_and_a_fresh_player_keeps_the_profile() {
        let advice = memory_pressure();
        let installed = advice.effective(BufferProfile::Standard, Some(6_000_000.0));
        assert_eq!(
            EffectiveBuffer::for_stream_reload(Some(&installed), BufferProfile::Standard),
            installed,
            "the same stream at the same bitrate must keep the ceiling priced for it"
        );
        for profile in BufferProfile::ALL {
            assert_eq!(
                EffectiveBuffer::for_stream_reload(None, profile),
                EffectiveBuffer::from_profile(profile),
                "{} with nothing installed yet runs on its own numbers",
                profile.id()
            );
        }
        // Retiring advice writes the profile, so the reload that follows restores the
        // profile too - remembering the ceiling is not a way of keeping it alive.
        let restored = EffectiveBuffer::from_profile(BufferProfile::Standard);
        assert_eq!(
            EffectiveBuffer::for_stream_reload(Some(&restored), BufferProfile::Standard),
            restored
        );
    }

    #[test]
    fn parses_mpv_byte_suffixes() {
        assert_eq!(parse_mpv_bytes("160M"), Some(160_000_000));
        assert_eq!(parse_mpv_bytes("8M"), Some(8_000_000));
        assert_eq!(parse_mpv_bytes("512k"), Some(512_000));
        assert_eq!(parse_mpv_bytes("12000000"), Some(12_000_000));
        assert_eq!(parse_mpv_bytes(""), None);
        assert_eq!(parse_mpv_bytes("M"), None);
    }
}
