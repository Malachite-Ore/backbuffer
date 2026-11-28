use backbuffer_core::model::{
    bitrate_pair, compute_target_dimensions, BufferDuration, CaptureFps, CaptureSettings,
    CaptureTargetKind, EngineState, QualityPreset, ResolutionCap, VideoCodec,
};
use backbuffer_core::settings::{format_autostart_command, SettingsStore};
use std::path::Path;

#[test]
fn bitrate_parity_matches_macos_matrix() {
    assert_eq!(
        bitrate_pair(QualityPreset::Balanced, ResolutionCap::P1080, CaptureFps::Fps60, None),
        (4_500_000, 160_000)
    );
    assert_eq!(
        bitrate_pair(QualityPreset::Balanced, ResolutionCap::P1080, CaptureFps::Fps30, None),
        (3_690_000, 160_000)
    );
    assert_eq!(
        bitrate_pair(QualityPreset::Balanced, ResolutionCap::P1080, CaptureFps::Fps24, None),
        (3_240_000, 160_000)
    );
    assert_eq!(
        bitrate_pair(
            QualityPreset::High,
            ResolutionCap::Native,
            CaptureFps::Fps60,
            Some((3840, 2160))
        ),
        (22_500_000, 160_000)
    );
    assert_eq!(
        bitrate_pair(
            QualityPreset::Compact,
            ResolutionCap::Native,
            CaptureFps::Fps60,
            Some((3840, 2160))
        ),
        (4_500_000, 128_000)
    );
    assert_eq!(
        bitrate_pair(QualityPreset::Compact, ResolutionCap::P720, CaptureFps::Fps60, None),
        (2_000_000, 128_000)
    );
    assert_eq!(
        bitrate_pair(QualityPreset::Balanced, ResolutionCap::Native, CaptureFps::Fps60, None),
        (7_000_000, 160_000)
    );
    assert_eq!(
        bitrate_pair(QualityPreset::High, ResolutionCap::P720, CaptureFps::Fps60, None),
        (6_500_000, 160_000)
    );
    assert_eq!(
        bitrate_pair(QualityPreset::High, ResolutionCap::P1080, CaptureFps::Fps60, None),
        (10_000_000, 160_000)
    );
    assert_eq!(
        bitrate_pair(QualityPreset::PostMaster, ResolutionCap::P720, CaptureFps::Fps60, None),
        (12_000_000, 192_000)
    );
    assert_eq!(
        bitrate_pair(QualityPreset::PostMaster, ResolutionCap::P1080, CaptureFps::Fps60, None),
        (20_000_000, 192_000)
    );
    assert_eq!(
        bitrate_pair(QualityPreset::PostMaster, ResolutionCap::Native, CaptureFps::Fps60, None),
        (30_000_000, 192_000)
    );
}

#[test]
fn target_dimensions_round_to_even_and_scale() {
    assert_eq!(
        compute_target_dimensions(2559, 1439, ResolutionCap::Native),
        (2558, 1438)
    );
    assert_eq!(
        compute_target_dimensions(2560, 1440, ResolutionCap::P720),
        (1280, 720)
    );
    assert_eq!(
        compute_target_dimensions(1920, 1080, ResolutionCap::P1080),
        (1920, 1080)
    );
}

#[test]
fn settings_roundtrip_and_corrupt_fallback() {
    let dir = std::env::temp_dir().join(format!(
        "backbuffer_test_settings_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.json");

    let custom = CaptureSettings {
        fps: CaptureFps::Fps30,
        cap: ResolutionCap::P1080,
        quality: QualityPreset::High,
        codec: VideoCodec::Hevc,
        duration: BufferDuration::S60,
        hotkey: "F9".to_string(),
        start_with_windows: true,
    };

    SettingsStore::save_to(&path, &custom).unwrap();
    let loaded = SettingsStore::load_from(&path);
    assert_eq!(loaded, custom);

    let json_text = std::fs::read_to_string(&path).unwrap();
    assert!(!json_text.contains("FullDisplay"));
    assert!(!json_text.contains("Window"));

    std::fs::write(&path, b"{ not valid json !!!").unwrap();
    let fallback = SettingsStore::load_from(&path);
    assert_eq!(fallback, CaptureSettings::default());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn autostart_command_formats_with_minimized_flag() {
    assert_eq!(
        format_autostart_command(Path::new(r"C:\Tools\Backbuffer.exe")),
        "\"C:\\Tools\\Backbuffer.exe\" --minimized"
    );
}

#[test]
fn ephemeral_target_and_engine_state_defaults() {
    assert_eq!(CaptureTargetKind::default(), CaptureTargetKind::FullDisplay);
    assert_eq!(EngineState::default(), EngineState::Idle);
}
