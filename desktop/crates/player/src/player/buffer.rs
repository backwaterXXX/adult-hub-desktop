//! Buffer profiles exposed to the playback settings UI.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BufferProfile {
    FastStart,
    #[default]
    Standard,
    Large,
    LowMemory,
}

impl BufferProfile {
    pub const ALL: [BufferProfile; 4] = [
        BufferProfile::FastStart,
        BufferProfile::Standard,
        BufferProfile::Large,
        BufferProfile::LowMemory,
    ];

    pub fn id(&self) -> &'static str {
        match self {
            Self::FastStart => "fast_start",
            Self::Standard => "standard",
            Self::Large => "large",
            Self::LowMemory => "low_memory",
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::FastStart => "Fast Start",
            Self::Standard => "Standard",
            Self::Large => "Large (4K)",
            Self::LowMemory => "Low-Memory",
        }
    }

    pub fn description(&self) -> &'static str {
        match self {
            Self::FastStart => {
                "Quick startup with 48 MB buffer & 15s readahead. Best for rapid browsing on high-speed connections."
            }
            Self::Standard => {
                "Balanced 160 MB buffer & 45s readahead (1.5s resume wait). Smooth 1080p and general 4K streaming."
            }
            Self::Large => {
                "Deep 384 MB buffer & 90s readahead with 2.5s resume threshold. Resilient against bandwidth dips and 4K seek stalls."
            }
            Self::LowMemory => {
                "Minimal 24 MB RAM footprint & 8s readahead. Conserves memory on low-spec systems."
            }
        }
    }

    pub fn demuxer_max_bytes(&self) -> &'static str {
        match self {
            Self::FastStart => "48M",
            Self::Standard => "160M",
            Self::Large => "384M",
            Self::LowMemory => "24M",
        }
    }

    pub fn demuxer_max_back_bytes(&self) -> &'static str {
        match self {
            Self::FastStart => "16M",
            Self::Standard => "48M",
            Self::Large => "96M",
            Self::LowMemory => "8M",
        }
    }

    pub fn demuxer_readahead_secs(&self) -> &'static str {
        match self {
            Self::FastStart => "15",
            Self::Standard => "45",
            Self::Large => "90",
            Self::LowMemory => "8",
        }
    }

    pub fn cache_secs(&self) -> &'static str {
        match self {
            Self::FastStart => "15",
            Self::Standard => "45",
            Self::Large => "90",
            Self::LowMemory => "8",
        }
    }

    pub fn cache_pause_wait(&self) -> &'static str {
        match self {
            Self::FastStart => "1.5",
            Self::Standard => "1.5",
            Self::Large => "2.5",
            Self::LowMemory => "1.5",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id.trim().to_lowercase().as_str() {
            "fast_start" | "fast-start" | "faststart" => Some(Self::FastStart),
            "standard" => Some(Self::Standard),
            "large" | "4k" => Some(Self::Large),
            "low_memory" | "low-memory" | "lowmemory" | "low_ram" => Some(Self::LowMemory),
            _ => None,
        }
    }
}
