//! Playback statistics snapshot and its HUD rendering.

#[derive(Debug, Clone, Default)]
pub struct PlaybackStats {
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub decoder: Option<String>,
    pub hwdec: Option<String>,
    pub dropped_frames: Option<u64>,
    pub container_fps: Option<f64>,
    pub video_bitrate: Option<f64>,
    pub audio_bitrate: Option<f64>,
    pub file_format: Option<String>,
    pub color_primaries: Option<String>,
    pub gamma: Option<String>,
    pub pixelformat: Option<String>,
    pub vo: Option<String>,
    pub cache_duration_secs: Option<f64>,
    pub cache_forward_bytes: Option<u64>,
    pub cache_total_bytes: Option<u64>,
    pub raw_input_rate_bps: Option<f64>,
    pub paused_for_cache: bool,
    pub buffer_profile_name: Option<String>,
    pub buffer_profile_details: Option<String>,
    pub stall_count: u32,
    pub total_stalled_duration_secs: f64,
    pub last_stall_diagnosis: Option<String>,
    pub seek_resume_ms: Option<f64>,
    pub seek_resume_avg_ms: Option<f64>,
    pub seek_resume_count: u32,
    pub file_size: Option<u64>,
    pub quality_variant: Option<String>,
}

pub fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

impl PlaybackStats {
    pub fn to_hud_text(&self) -> String {
        let mut lines = Vec::new();
        lines.push("[ Stream & Media ]".to_string());

        let res = match (self.width, self.height) {
            (Some(w), Some(h)) if w > 0 && h > 0 => format!("{w}x{h}"),
            _ => "Unknown".to_string(),
        };
        lines.push(format!("Resolution: {res}"));

        if let Some(ref q) = self.quality_variant {
            lines.push(format!("Quality Variant: {q}"));
        }

        let vcodec = self.video_codec.as_deref().unwrap_or("Unknown");
        lines.push(format!("Video Codec: {vcodec}"));

        let acodec = self.audio_codec.as_deref().unwrap_or("Unknown");
        lines.push(format!("Audio Codec: {acodec}"));

        let decoder = self.decoder.as_deref().unwrap_or("Unknown");
        let hwdec = self.hwdec.as_deref().unwrap_or("no");
        let hw_label = if hwdec != "no" && !hwdec.is_empty() {
            format!("{decoder} (HW: {hwdec})")
        } else {
            format!("{decoder} (Software Fallback)")
        };
        lines.push(format!("Decoder: {hw_label}"));

        if let Some(bytes) = self.file_size {
            lines.push(format!("File size: {}", format_file_size(bytes)));
        } else {
            lines.push("File size: Unavailable".to_string());
        }

        if let Some(format) = &self.file_format {
            lines.push(format!("Container: {format}"));
        }

        if let Some(pixelformat) = &self.pixelformat {
            lines.push(format!("Pixel format: {pixelformat}"));
        }

        lines.push("".to_string());
        lines.push("[ Playback & Buffer ]".to_string());

        if let Some(profile_name) = &self.buffer_profile_name {
            let details = self.buffer_profile_details.as_deref().unwrap_or("");
            lines.push(format!("Buffer Profile: {profile_name} ({details})"));
        }

        if let Some(cache_secs) = self.cache_duration_secs {
            let state = if self.paused_for_cache {
                " (Buffering...)"
            } else {
                ""
            };
            let fw_str = self
                .cache_forward_bytes
                .map(|b| format!(" / {}", format_file_size(b)))
                .unwrap_or_default();
            lines.push(format!("Buffer Cache: {cache_secs:.1} s{fw_str}{state}"));
        } else {
            lines.push("Buffer Cache: N/A".to_string());
        }

        if let Some(rate_bps) = self.raw_input_rate_bps {
            if rate_bps > 0.0 {
                let mbps = (rate_bps * 8.0) / 1_000_000.0;
                let mbs = rate_bps / (1024.0 * 1024.0);
                lines.push(format!("Download Rate: {mbps:.2} Mbit/s ({mbs:.2} MB/s)"));
            } else {
                lines.push("Download Rate: Idle / Cached".to_string());
            }
        } else {
            lines.push("Download Rate: N/A".to_string());
        }

        if let Some(fps) = self.container_fps {
            lines.push(format!("Container FPS: {fps:.2}"));
        } else {
            lines.push("Container FPS: N/A".to_string());
        }

        if let Some(bitrate) = self.video_bitrate {
            if bitrate > 0.0 {
                let mbps = bitrate / 1_000_000.0;
                lines.push(format!(
                    "Video Bitrate: {mbps:.2} Mbit/s ({:.0} kbit/s)",
                    bitrate / 1000.0
                ));
            } else {
                lines.push("Video Bitrate: 0 kbit/s (Paused)".to_string());
            }
        } else {
            lines.push("Video Bitrate: N/A".to_string());
        }

        let dropped = self.dropped_frames.unwrap_or(0);
        lines.push(format!("Dropped Frames: {dropped}"));

        if self.stall_count > 0 {
            let last_diag = self
                .last_stall_diagnosis
                .as_deref()
                .unwrap_or("Buffer starved");
            lines.push(format!(
                "Stalls: {} ({:.1} s total) - {last_diag}",
                self.stall_count, self.total_stalled_duration_secs
            ));
        }

        if self.seek_resume_count > 0 {
            let last = self.seek_resume_ms.unwrap_or(0.0);
            let avg = self.seek_resume_avg_ms.unwrap_or(0.0);
            lines.push(format!(
                "Seek Resume: {last:.0} ms · avg {avg:.0} ms ({})",
                self.seek_resume_count
            ));
        }

        if let (Some(primaries), Some(gamma)) = (&self.color_primaries, &self.gamma) {
            lines.push(format!("Color: {primaries} / {gamma} (SDR mapped)"));
        }

        if let Some(vo) = &self.vo {
            lines.push(format!("Video Output: {vo}"));
        }

        if let Some(format) = &self.file_format {
            lines.push(format!("Container: {format}"));
        }
        lines.join("\n")
    }
}

#[derive(Debug, Clone, Default)]
pub struct StallSummary {
    pub stall_count: u32,
    pub total_stalled_duration_secs: f64,
    pub last_stall_diagnosis: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SeekResumeSummary {
    pub count: u32,
    pub total_ms: f64,
    pub last_ms: Option<f64>,
}
