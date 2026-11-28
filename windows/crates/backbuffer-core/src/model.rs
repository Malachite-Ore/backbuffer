use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("unsupported GPU: {0}")]
    UnsupportedGpu(String),
    #[error("muxing failed: {0}")]
    MuxFailed(String),
    #[error("invalid bitstream: {0}")]
    InvalidBitstream(String),
    #[error("windows error: {0}")]
    Windows(#[from] windows::core::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CaptureFps {
    Fps24,
    Fps30,
    #[default]
    Fps60,
}

impl CaptureFps {
    pub fn as_u32(self) -> u32 {
        match self {
            Self::Fps24 => 24,
            Self::Fps30 => 30,
            Self::Fps60 => 60,
        }
    }

    pub fn bitrate_multiplier(self) -> f64 {
        match self {
            Self::Fps24 => 0.72,
            Self::Fps30 => 0.82,
            Self::Fps60 => 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ResolutionCap {
    P720,
    P1080,
    #[default]
    Native,
}

impl ResolutionCap {
    pub fn max_height(self) -> Option<u32> {
        match self {
            Self::P720 => Some(720),
            Self::P1080 => Some(1080),
            Self::Native => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum QualityPreset {
    Compact,
    #[default]
    Balanced,
    High,
    PostMaster,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum VideoCodec {
    #[default]
    H264,
    Hevc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum BufferDuration {
    S15,
    #[default]
    S30,
    S60,
    S120,
}

impl BufferDuration {
    pub fn as_secs(self) -> u64 {
        match self {
            Self::S15 => 15,
            Self::S30 => 30,
            Self::S60 => 60,
            Self::S120 => 120,
        }
    }
}

/// Ephemeral capture target; never serialized.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CaptureTargetKind {
    #[default]
    FullDisplay,
    Window {
        hwnd_raw: isize,
        title: String,
    },
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum EngineState {
    Buffering {
        seconds: f64,
        ram_bytes: u64,
    },
    Paused,
    #[default]
    Idle,
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptureSettings {
    pub fps: CaptureFps,
    pub cap: ResolutionCap,
    pub quality: QualityPreset,
    pub codec: VideoCodec,
    pub duration: BufferDuration,
    pub hotkey: String,
    pub start_with_windows: bool,
}

impl Default for CaptureSettings {
    fn default() -> Self {
        Self {
            fps: CaptureFps::Fps60,
            cap: ResolutionCap::Native,
            quality: QualityPreset::Balanced,
            codec: VideoCodec::H264,
            duration: BufferDuration::S30,
            hotkey: "Ctrl+Shift+S".to_string(),
            start_with_windows: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureSizeEstimate {
    pub ram_bytes: u64,
    pub disk_bytes_per_clip: u64,
}

pub fn bitrate_pair(
    quality: QualityPreset,
    cap: ResolutionCap,
    fps: CaptureFps,
    target_size: Option<(u32, u32)>,
) -> (u32, u32) {
    let audio_bps: u32 = match quality {
        QualityPreset::Compact => 128_000,
        QualityPreset::Balanced | QualityPreset::High => 160_000,
        QualityPreset::PostMaster => 192_000,
    };

    let base_video_bps: f64 = match (quality, cap) {
        (QualityPreset::Compact, ResolutionCap::P720) => 2_000_000.0,
        (QualityPreset::Compact, ResolutionCap::P1080) => 3_000_000.0,
        (QualityPreset::Compact, ResolutionCap::Native) => 4_500_000.0,

        (QualityPreset::Balanced, ResolutionCap::P720) => 3_000_000.0,
        (QualityPreset::Balanced, ResolutionCap::P1080) => 4_500_000.0,
        (QualityPreset::Balanced, ResolutionCap::Native) => 7_000_000.0,

        (QualityPreset::High, ResolutionCap::P720) => 6_500_000.0,
        (QualityPreset::High, ResolutionCap::P1080) => 10_000_000.0,
        (QualityPreset::High, ResolutionCap::Native) => 15_000_000.0,

        (QualityPreset::PostMaster, ResolutionCap::P720) => 12_000_000.0,
        (QualityPreset::PostMaster, ResolutionCap::P1080) => 20_000_000.0,
        (QualityPreset::PostMaster, ResolutionCap::Native) => 30_000_000.0,
    };

    let native_hi_res_multiplier = match (cap, quality, target_size) {
        (ResolutionCap::Native, q, Some((w, h)))
            if q != QualityPreset::Compact && (w as u64) * (h as u64) > 2560 * 1440 =>
        {
            1.5
        }
        _ => 1.0,
    };

    let video_bps = (base_video_bps * fps.bitrate_multiplier() * native_hi_res_multiplier).round() as u32;
    (video_bps, audio_bps)
}

pub fn compute_target_dimensions(src_w: u32, src_h: u32, cap: ResolutionCap) -> (u32, u32) {
    if src_w == 0 || src_h == 0 {
        return (2, 2);
    }
    let (scaled_w, scaled_h) = match cap.max_height() {
        Some(max_h) if src_h > max_h => {
            let w = ((src_w as f64) * (max_h as f64) / (src_h as f64)).round() as u32;
            (w, max_h)
        }
        _ => (src_w, src_h),
    };
    let even_w = (scaled_w & !1).max(2);
    let even_h = (scaled_h & !1).max(2);
    (even_w, even_h)
}

pub fn estimate_buffer_size(settings: &CaptureSettings, target_size: Option<(u32, u32)>) -> CaptureSizeEstimate {
    let (v_bps, a_bps) = bitrate_pair(settings.quality, settings.cap, settings.fps, target_size);
    let total_bytes_per_sec = ((v_bps as u64) + (a_bps as u64)) / 8;
    let bytes = total_bytes_per_sec * settings.duration.as_secs();
    CaptureSizeEstimate {
        ram_bytes: bytes,
        disk_bytes_per_clip: bytes,
    }
}
