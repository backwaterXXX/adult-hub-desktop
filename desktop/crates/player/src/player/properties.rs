//! Property and command accessors plus the playback statistics snapshot.

use super::mpv_api::error_string;
use super::*;
use crate::sys;
use std::ffi::{CStr, CString};
use std::time::Instant;

impl Player {
    pub fn set_buffer_profile(&self, profile: BufferProfile) -> Result<()> {
        self.set_buffer_params(profile, &EffectiveBuffer::from_profile(profile))
    }

    /// Applies concrete buffer values, used when the server's advice narrows the
    /// profile defaults. The profile itself stays the reported one.
    pub fn set_buffer_params(
        &self,
        profile: BufferProfile,
        params: &EffectiveBuffer,
    ) -> Result<()> {
        self.set_property_string("cache", "yes")?;
        self.set_property_string("cache-pause", "yes")?;
        self.set_property_string("cache-pause-wait", &params.cache_pause_wait)?;
        self.set_property_string("demuxer-max-bytes", &params.demuxer_max_bytes)?;
        self.set_property_string("demuxer-max-back-bytes", &params.demuxer_max_back_bytes)?;
        self.set_property_string("demuxer-readahead-secs", &params.demuxer_readahead_secs)?;
        self.set_property_string("cache-secs", &params.cache_secs)?;
        *self
            .active_profile
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = profile;
        *self
            .installed_buffer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(params.clone());
        Ok(())
    }

    pub fn buffer_profile(&self) -> BufferProfile {
        *self
            .active_profile
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn effective_buffer_params(&self) -> (String, String, String, String, String) {
        let active = self.buffer_profile();
        (
            self.get_string("demuxer-max-bytes")
                .unwrap_or_else(|| active.demuxer_max_bytes().into()),
            self.get_string("demuxer-max-back-bytes")
                .unwrap_or_else(|| active.demuxer_max_back_bytes().into()),
            self.get_string("demuxer-readahead-secs")
                .unwrap_or_else(|| active.demuxer_readahead_secs().into()),
            self.get_string("cache-secs")
                .unwrap_or_else(|| active.cache_secs().into()),
            self.get_string("cache-pause-wait")
                .unwrap_or_else(|| active.cache_pause_wait().into()),
        )
    }

    pub fn set_hwdec(&self, hwdec: &str) -> Result<()> {
        self.set_property_string("hwdec", hwdec)
    }

    pub fn current_hwdec(&self) -> Option<String> {
        self.get_string("hwdec-current")
            .filter(|s| s != "no")
            .or_else(|| self.get_string("hwdec").filter(|s| s != "no"))
    }

    /// Reports whether the bundled libmpv build contains common video decoders.
    /// This is codec availability, not a probe of the machine's GPU capabilities.
    pub fn common_video_decoder_support(&self) -> Option<[bool; 4]> {
        const CODECS: [&[u8]; 4] = [b"h264", b"hevc", b"vp9", b"av1"];
        let property = CString::new("decoder-list").ok()?;
        let mut node: sys::mpv_node = unsafe { std::mem::zeroed() };
        let status = unsafe {
            (self.api.mpv_get_property)(
                self.handle,
                property.as_ptr(),
                sys::MPV_FORMAT_NODE,
                (&mut node as *mut sys::mpv_node).cast(),
            )
        };
        if status < 0 {
            return None;
        }

        let support = unsafe {
            if node.format != sys::MPV_FORMAT_NODE_ARRAY || node.u.list.is_null() {
                None
            } else {
                let list = &*node.u.list;
                if list.num < 0 || (list.num > 0 && list.values.is_null()) {
                    None
                } else {
                    let mut support = [false; 4];
                    for index in 0..(list.num as usize).min(4096) {
                        let entry = &*list.values.add(index);
                        if entry.format != sys::MPV_FORMAT_NODE_MAP || entry.u.list.is_null() {
                            continue;
                        }

                        let map = &*entry.u.list;
                        if map.num < 0
                            || (map.num > 0 && (map.values.is_null() || map.keys.is_null()))
                        {
                            continue;
                        }

                        let mut codec_name: Option<&[u8]> = None;
                        for field_index in 0..(map.num as usize).min(64) {
                            let key = *map.keys.add(field_index);
                            let value = &*map.values.add(field_index);
                            if key.is_null()
                                || CStr::from_ptr(key).to_bytes() != b"codec"
                                || value.format != sys::MPV_FORMAT_STRING
                                || value.u.string.is_null()
                            {
                                continue;
                            }
                            codec_name = Some(CStr::from_ptr(value.u.string).to_bytes());
                            break;
                        }

                        if let Some(codec_name) = codec_name {
                            for (codec_index, codec) in CODECS.iter().enumerate() {
                                support[codec_index] |= codec_name.eq_ignore_ascii_case(codec);
                            }
                        }
                    }
                    Some(support)
                }
            }
        };

        unsafe { (self.api.mpv_free_node_contents)(&mut node) };
        support
    }

    pub fn stats(&self) -> PlaybackStats {
        let width = self
            .get_u32("width")
            .filter(|w| *w > 0)
            .or_else(|| self.get_u32("dwidth").filter(|w| *w > 0))
            .or_else(|| self.get_u32("video-params/w").filter(|w| *w > 0));
        let height = self
            .get_u32("height")
            .filter(|h| *h > 0)
            .or_else(|| self.get_u32("dheight").filter(|h| *h > 0))
            .or_else(|| self.get_u32("video-params/h").filter(|h| *h > 0));
        let cache_duration_secs = self.get_f64("demuxer-cache-duration");
        let paused_for_cache = self.get_string("paused-for-cache").as_deref() == Some("yes");

        let video_codec = self
            .get_string("video-codec")
            .or_else(|| self.get_string("video-format"));
        let audio_codec = self
            .get_string("audio-codec-name")
            .or_else(|| self.get_string("audio-codec"))
            .or_else(|| self.get_string("audio-format"));

        let cache_forward_bytes = self.get_u64("demuxer-cache-state/fw-bytes");
        let cache_total_bytes = self.get_u64("demuxer-cache-state/total-bytes");
        let raw_input_rate_bps = self
            .get_f64("cache-speed")
            .filter(|&r| r > 0.0)
            .or_else(|| {
                self.get_f64("demuxer-cache-state/raw-input-rate")
                    .filter(|&r| r > 0.0)
            })
            .or_else(|| {
                if let Some(total) = cache_total_bytes {
                    let now = Instant::now();
                    let mut sampler = self
                        .transfer_sampler
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some((last_time, last_bytes, prev_speed)) = *sampler {
                        let elapsed = now.saturating_duration_since(last_time).as_secs_f64();
                        if elapsed >= 0.8 {
                            let speed = if total >= last_bytes {
                                let delta = (total - last_bytes) as f64;
                                let rate = delta / elapsed;
                                if rate > 0.0 { Some(rate) } else { None }
                            } else {
                                None
                            };
                            *sampler = Some((now, total, speed));
                            speed
                        } else {
                            prev_speed
                        }
                    } else {
                        *sampler = Some((now, total, None));
                        None
                    }
                } else {
                    None
                }
            });
        let audio_bitrate = self.get_f64("audio-bitrate");
        let active_prof = self.buffer_profile();

        let stall = self
            .stall_summary
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        let seek_resume = self
            .seek_resume_summary
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let seek_resume_avg_ms = if seek_resume.count > 0 {
            Some(seek_resume.total_ms / seek_resume.count as f64)
        } else {
            None
        };

        PlaybackStats {
            video_codec: video_codec.clone(),
            audio_codec,
            width,
            height,
            decoder: self.get_string("current-decoder").or(video_codec),
            hwdec: self.current_hwdec(),
            dropped_frames: self
                .get_string("decoder-frame-drop-count")
                .and_then(|value| value.parse().ok()),
            container_fps: self.get_f64("container-fps"),
            video_bitrate: self.get_f64("video-bitrate"),
            audio_bitrate,
            file_format: self.get_string("file-format"),
            color_primaries: self.get_string("video-params/primaries"),
            gamma: self.get_string("video-params/gamma"),
            pixelformat: self.get_string("video-params/pixelformat"),
            vo: self.get_string("current-vo"),
            cache_duration_secs,
            cache_forward_bytes,
            cache_total_bytes,
            raw_input_rate_bps,
            paused_for_cache,
            buffer_profile_name: Some(active_prof.name().to_string()),
            buffer_profile_details: Some(format!(
                "{} / {}s, wait: {}s",
                active_prof.demuxer_max_bytes(),
                active_prof.demuxer_readahead_secs(),
                active_prof.cache_pause_wait()
            )),
            stall_count: stall.stall_count,
            total_stalled_duration_secs: stall.total_stalled_duration_secs,
            last_stall_diagnosis: stall.last_stall_diagnosis,
            seek_resume_ms: seek_resume.last_ms,
            seek_resume_avg_ms,
            seek_resume_count: seek_resume.count,
            file_size: self.get_u64("file-size"),
            quality_variant: self
                .current_quality
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        }
    }

    pub fn quality_variant(&self) -> Option<String> {
        self.current_quality
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn set_quality_variant(&self, variant: Option<String>) {
        *self
            .current_quality
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = variant;
    }

    pub fn get_string(&self, name: &str) -> Option<String> {
        let name = CString::new(name).ok()?;
        let raw = unsafe { (self.api.mpv_get_property_string)(self.handle, name.as_ptr()) };
        if raw.is_null() {
            return None;
        }
        let value = unsafe { CStr::from_ptr(raw) }
            .to_string_lossy()
            .into_owned();
        unsafe { (self.api.mpv_free)(raw.cast()) };
        if value.is_empty() { None } else { Some(value) }
    }

    pub fn get_f64(&self, name: &str) -> Option<f64> {
        self.get_string(name)?.parse().ok()
    }

    pub fn get_u32(&self, name: &str) -> Option<u32> {
        self.get_string(name)?.parse().ok()
    }

    pub fn get_u64(&self, name: &str) -> Option<u64> {
        self.get_string(name)?.parse().ok()
    }

    pub fn set_property_string(&self, name: &str, value: &str) -> Result<()> {
        let name = CString::new(name)
            .map_err(|_| PlayerError::InvalidArgument("property name contains NUL".into()))?;
        let value = CString::new(value)
            .map_err(|_| PlayerError::InvalidArgument("property value contains NUL".into()))?;
        let status = unsafe {
            (self.api.mpv_set_property_string)(self.handle, name.as_ptr(), value.as_ptr())
        };
        if status < 0 {
            return Err(PlayerError::Mpv(unsafe { error_string(&self.api, status) }));
        }
        Ok(())
    }

    pub fn command(&self, args: &[&str]) -> Result<()> {
        let owned = args
            .iter()
            .map(|arg| CString::new(*arg))
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|_| PlayerError::InvalidArgument("command argument contains NUL".into()))?;
        let mut pointers = owned.iter().map(|arg| arg.as_ptr()).collect::<Vec<_>>();
        pointers.push(std::ptr::null());
        let status = unsafe { (self.api.mpv_command)(self.handle, pointers.as_ptr()) };
        if status < 0 {
            return Err(PlayerError::Mpv(unsafe { error_string(&self.api, status) }));
        }
        Ok(())
    }
}
