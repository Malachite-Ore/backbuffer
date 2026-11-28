use backbuffer_capture::CaptureError;
use backbuffer_capture::capture_dxgi::{AcquiredFrame, CaptureSelectionStrategy, CaptureSource};
use backbuffer_capture::coordinator::CaptureCoordinator;
use backbuffer_capture::d3d11_device::NvidiaGpuDevice;
use backbuffer_capture::encoder_nvenc::VideoEncoder;
use backbuffer_core::model::{CaptureFps, CaptureSettings, CaptureTargetKind, EngineState, VideoCodec};
use backbuffer_core::ring_buffer::EncodedVideoPacket;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Device,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

struct MockSource {
    tex: ID3D11Texture2D,
    closed: Arc<AtomicBool>,
    access_lost_once: Arc<AtomicBool>,
    timeout_mode: bool,
    calls: usize,
}

impl CaptureSource for MockSource {
    fn acquire_frame(&mut self, _timeout_ms: u32) -> Result<AcquiredFrame<'_>, CaptureError> {
        self.calls += 1;
        if self.access_lost_once.swap(false, Ordering::AcqRel) {
            return Err(CaptureError::AccessLost);
        }
        if self.timeout_mode && self.calls > 1 {
            return Ok(AcquiredFrame::Timeout);
        }
        Ok(AcquiredFrame::Frame {
            texture: self.tex.clone(),
            is_hdr_scrgb: false,
            sdr_white_nits: 80.0,
            qpc_hns: self.calls as i64 * 166_666,
            _marker: std::marker::PhantomData,
        })
    }

    fn release_frame(&mut self) -> Result<(), CaptureError> {
        Ok(())
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn strategy(&self) -> CaptureSelectionStrategy {
        CaptureSelectionStrategy::WgcExplicitWindow
    }

    fn source_size(&self) -> (u32, u32) {
        (1280, 720)
    }
}

struct MockEncoder {
    encoded_count: Arc<AtomicUsize>,
}

impl VideoEncoder for MockEncoder {
    fn encode_texture(
        &mut self,
        _texture: &ID3D11Texture2D,
        pts_hns: i64,
        force_idr: bool,
    ) -> Result<Vec<EncodedVideoPacket>, CaptureError> {
        self.encoded_count.fetch_add(1, Ordering::Relaxed);
        // Minimal Annex-B IDR/slice bytes
        let data = if force_idr {
            vec![0, 0, 0, 1, 0x65, 0x88, 0x84]
        } else {
            vec![0, 0, 0, 1, 0x41, 0x9A, 0x22]
        };
        Ok(vec![EncodedVideoPacket {
            pts_hns,
            duration_hns: 333_333,
            is_keyframe: force_idr,
            data,
            sequence_header: if force_idr {
                Some(vec![0, 0, 0, 1, 0x67, 0x42, 0, 0x1E, 0, 0, 0, 1, 0x68, 0xCE, 0x3C, 0x80])
            } else {
                None
            },
        }])
    }

    fn sequence_header(&self) -> Vec<u8> {
        vec![0, 0, 0, 1, 0x67, 0x42, 0, 0x1E, 0, 0, 0, 1, 0x68, 0xCE, 0x3C, 0x80]
    }

    fn codec(&self) -> VideoCodec {
        VideoCodec::H264
    }

    fn flush(&mut self) -> Result<Vec<EncodedVideoPacket>, CaptureError> {
        Ok(Vec::new())
    }
}

fn make_dummy_tex(device: &ID3D11Device) -> ID3D11Texture2D {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: 1280,
        Height: 720,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut tex = None;
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut tex))
            .expect("CreateTexture2D");
    }
    tex.unwrap()
}

#[test]
fn coordinator_cfr_keepalive_and_window_close_to_idle_and_access_lost_recovery() {
    let gpu = NvidiaGpuDevice::create_warp_for_tests().expect("WARP");
    let tex = make_dummy_tex(&gpu.device);
    let closed = Arc::new(AtomicBool::new(false));
    let access_lost = Arc::new(AtomicBool::new(false));
    let encoded_count = Arc::new(AtomicUsize::new(0));

    let closed_c = Arc::clone(&closed);
    let access_c = Arc::clone(&access_lost);
    let tex_c = tex.clone();
    let factory = Box::new(move |_t: &CaptureTargetKind| {
        Ok(Box::new(MockSource {
            tex: tex_c.clone(),
            closed: Arc::clone(&closed_c),
            access_lost_once: Arc::clone(&access_c),
            timeout_mode: true,
            calls: 0,
        }) as Box<dyn CaptureSource>)
    });

    let mut settings = CaptureSettings::default();
    settings.fps = CaptureFps::Fps30;

    let coord = CaptureCoordinator::start_with_components(
        settings,
        gpu,
        Box::new(MockEncoder {
            encoded_count: Arc::clone(&encoded_count),
        }),
        factory,
    )
    .expect("start_with_components");

    // 1. CFR keepalive submits frames even when source returns Timeout after frame 1
    std::thread::sleep(Duration::from_millis(250));
    let count_after_keepalive = encoded_count.load(Ordering::Relaxed);
    assert!(
        count_after_keepalive >= 3,
        "expected CFR keepalive >= 3 frames, got {count_after_keepalive}"
    );

    // 2. DXGI_ERROR_ACCESS_LOST triggers source re-creation without losing buffer
    access_lost.store(true, Ordering::Release);
    std::thread::sleep(Duration::from_millis(120));
    assert!(coord.stats().ram_bytes > 0);

    // 3. Closing Single Window transitions cleanly to EngineState::Idle
    closed.store(true, Ordering::Release);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(coord.stats().state, EngineState::Idle);
    assert!(coord.stats().ram_bytes > 0, "ring buffer must stay intact");
}

#[test]
#[ignore = "requires NVIDIA GPU and live desktop"]
fn coordinator_live_save_roundtrip() {
    use windows::Win32::Media::MediaFoundation::{
        IMFSourceReader, MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
        MF_VERSION, MFCreateSourceReaderFromURL, MFShutdown, MFStartup,
    };
    use windows::core::HSTRING;

    let coord = CaptureCoordinator::start(CaptureSettings::default()).expect("start");
    std::thread::sleep(Duration::from_secs(5));
    let stats = coord.stats();
    assert!(stats.ram_bytes > 0, "expected ram_bytes > 0, got 0");
    assert!(
        stats.buffered_seconds >= 3.0,
        "expected buffered_seconds >= 3.0, got {}",
        stats.buffered_seconds
    );

    let out_dir = std::env::temp_dir().join("backbuffer_coord_live");
    std::fs::create_dir_all(&out_dir).unwrap();
    let mp4 = coord.save_clip(&out_dir).expect("save_clip");
    assert!(mp4.exists());

    unsafe {
        MFStartup(MF_VERSION, 0).expect("MFStartup");
        let (v_frames, a_samples) = {
            let url = HSTRING::from(mp4.to_string_lossy().as_ref());
            let reader: IMFSourceReader =
                MFCreateSourceReaderFromURL(&url, None).expect("MFCreateSourceReaderFromURL");
            let mut v = 0usize;
            loop {
                let mut flags = 0u32;
                let mut sample = None;
                if reader
                    .ReadSample(
                        MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                        0,
                        None,
                        Some(&mut flags),
                        None,
                        Some(&mut sample),
                    )
                    .is_err()
                {
                    break;
                }
                if sample.is_some() {
                    v += 1;
                }
                if (flags & 0x2) != 0 || sample.is_none() {
                    break;
                }
            }
            let mut a = 0usize;
            loop {
                let mut flags = 0u32;
                let mut sample = None;
                if reader
                    .ReadSample(
                        MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32,
                        0,
                        None,
                        Some(&mut flags),
                        None,
                        Some(&mut sample),
                    )
                    .is_err()
                {
                    break;
                }
                if sample.is_some() {
                    a += 1;
                    break;
                }
                if (flags & 0x2) != 0 || sample.is_none() {
                    break;
                }
            }
            (v, a)
        };
        let _ = MFShutdown();
        assert!(v_frames >= 100, "expected >= 100 video frames, got {v_frames}");
        assert!(a_samples >= 1, "expected >= 1 audio sample, got {a_samples}");
    }
    let _ = std::fs::remove_file(&mp4);
}
