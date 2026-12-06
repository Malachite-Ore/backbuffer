use backbuffer_capture::audio_wasapi::{WasapiAudioCapture, supports_process_loopback};
use backbuffer_capture::capture_dxgi::{
    CaptureSelectionStrategy, CaptureSource, DxgiDuplicationSource, choose_display_strategy,
};
use backbuffer_capture::capture_wgc::{WgcCaptureSource, enumerate_capturable_windows};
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

#[test]
#[ignore = "requires live Windows 11 desktop session and NVIDIA GPU"]
fn live_wgc_disables_yellow_border_on_windows_11() {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MonitorFromPoint(pt: windows::Win32::Foundation::POINT, dwFlags: u32) -> isize;
    }
    let gpu = NvidiaGpuDevice::create_first_nvidia().expect("NVIDIA GPU");
    let hmon = unsafe { MonitorFromPoint(windows::Win32::Foundation::POINT { x: 0, y: 0 }, 1) };
    let wgc = WgcCaptureSource::for_primary_monitor(&gpu, hmon, false)
        .expect("WgcCaptureSource::for_primary_monitor");
    assert_eq!(
        wgc.is_border_required(),
        Some(false),
        "Windows 11 WGC capture session must disable the yellow border"
    );
}
