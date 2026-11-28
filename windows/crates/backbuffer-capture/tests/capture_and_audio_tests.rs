use backbuffer_capture::audio_wasapi::{WasapiAudioCapture, supports_process_loopback};
use backbuffer_capture::capture_dxgi::{
    CaptureSelectionStrategy, CaptureSource, DxgiDuplicationSource, choose_display_strategy,
};
use backbuffer_capture::capture_wgc::enumerate_capturable_windows;
use backbuffer_capture::d3d11_device::NvidiaGpuDevice;
use backbuffer_core::ring_buffer::RingBufferSink;
use std::sync::Arc;
use std::time::Duration;
use windows::Win32::Foundation::LUID;

#[test]
fn choose_display_strategy_detects_optimus_luid_mismatch() {
    let a = LUID {
        LowPart: 0x1111,
        HighPart: 0,
    };
    let b = LUID {
        LowPart: 0x2222,
        HighPart: 0,
    };
    assert_eq!(
        choose_display_strategy(a, a),
        CaptureSelectionStrategy::DxgiDuplication
    );
    assert_eq!(
        choose_display_strategy(a, b),
        CaptureSelectionStrategy::WgcOptimusFallback
    );
}

#[test]
fn supports_process_loopback_gates_on_build_20348() {
    assert!(!supports_process_loopback(19045)); // Windows 10 22H2
    assert!(supports_process_loopback(20348)); // Windows Server 2022 / Win11 threshold
    assert!(supports_process_loopback(22631)); // Windows 11
}

#[test]
fn enumerate_capturable_windows_skips_own_pid() {
    let own_pid = std::process::id();
    let windows = enumerate_capturable_windows();
    for w in &windows {
        assert!(!w.title.is_empty(), "empty title should be skipped");
        assert_ne!(w.hwnd_raw, 0);
        // Verify none belong to own_pid
        assert_ne!(w.pid, own_pid);
    }
}

#[test]
#[ignore = "requires live desktop session and audio device"]
fn live_dxgi_and_wasapi_smoke_test() {
    let gpu = NvidiaGpuDevice::create_first_nvidia().expect("NVIDIA GPU");
    if let Ok(mut dxgi) = DxgiDuplicationSource::new(&gpu, 0) {
        let _ = dxgi.acquire_frame(100);
        let _ = dxgi.release_frame();
    }

    let sink = Arc::new(RingBufferSink::new(10 * 10_000_000));
    let audio = WasapiAudioCapture::start(sink).expect("WasapiAudioCapture::start");
    std::thread::sleep(Duration::from_millis(500));
    drop(audio);
}
