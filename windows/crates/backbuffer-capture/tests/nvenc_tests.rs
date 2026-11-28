use backbuffer_capture::CaptureError;
use backbuffer_capture::d3d11_device::NvidiaGpuDevice;
use backbuffer_capture::encoder_nvenc::{EncoderConfig, NvencEncoder, VideoEncoder};
use backbuffer_core::model::VideoCodec;
use backbuffer_core::muxer::{MuxConfig, mux_snapshot_to_mp4};
use backbuffer_core::ring_buffer::{PacketSink, RingBufferSink};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::{
    IMFSourceReader, MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION, MFCreateSourceReaderFromURL,
    MFShutdown, MFStartup,
};
use windows::core::HSTRING;

#[test]
fn nvenc_abi_struct_versions_and_missing_dll_error() {
    // NVENC 12.0 API version = (12 << 0) | (0 << 24)
    assert_eq!(nvenc_api_version(12, 0), 12);
    // Struct version macro: ver | (struct_ver << 16) | (0x7 << 28)
    let v = nv_enc_struct_version(12, 0, 1);
    assert_eq!(v & 0xFF, 12);
    assert_eq!((v >> 16) & 0xFF, 1);
    assert_eq!((v >> 28) & 0xF, 0x7);

    let err = NvencApi::load_from_name("nonexistent_nvenc_dll_12345.dll")
        .err()
        .expect("missing DLL should fail");
    assert!(matches!(err, CaptureError::UnsupportedGpu(_)), "got {err:?}");

    use backbuffer_capture::nvenc_ffi::*;
    assert_eq!(std::mem::size_of::<NV_ENC_CONFIG>(), 3584);
    assert_eq!(std::mem::size_of::<NV_ENC_PRESET_CONFIG>(), 5128);
    assert_eq!(std::mem::size_of::<NV_ENC_INITIALIZE_PARAMS>(), 1808);
    assert_eq!(std::mem::size_of::<NV_ENC_PIC_PARAMS>(), 3360);
    assert_eq!(std::mem::size_of::<NV_ENCODE_API_FUNCTION_LIST>(), 2552);
}

#[test]
#[ignore = "requires NVIDIA GPU"]
fn rtx_3060_nvenc_encodes_90_frames_to_mp4_and_decodes_cleanly() {
    let gpu = NvidiaGpuDevice::create_first_nvidia().expect("NVIDIA GPU");
    let config = EncoderConfig {
        width: 1280,
        height: 720,
        fps: 60,
        bitrate_bps: 4_500_000,
        codec: VideoCodec::H264,
    };
    let mut encoder = NvencEncoder::new(&gpu, config).expect("NvencEncoder::new");
    let seq_hdr = encoder.sequence_header();
    assert!(!seq_hdr.is_empty(), "sequence_header must be non-empty");

    let sink = RingBufferSink::new(30 * 10_000_000);

    let mut frame_buf = vec![0u8; 1280 * 720 * 4];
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

    let mut keyframes = 0usize;
    let frame_step_hns = 10_000_000i64 / 60;
    for i in 0..90i64 {
        for y in 0..720usize {
            for x in 0..1280usize {
                let idx = (y * 1280 + x) * 4;
                frame_buf[idx] = ((x + i as usize * 3) & 0xFF) as u8;
                frame_buf[idx + 1] = ((y + i as usize * 2) & 0xFF) as u8;
                frame_buf[idx + 2] = ((i as usize * 5) & 0xFF) as u8;
                frame_buf[idx + 3] = 255;
            }
        }
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: frame_buf.as_ptr() as *const _,
            SysMemPitch: 1280 * 4,
            SysMemSlicePitch: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        unsafe {
            gpu.device
                .CreateTexture2D(&desc, Some(&init), Some(&mut tex))
                .expect("CreateTexture2D");
        }
        let tex = tex.unwrap();
        let force_idr = i % 60 == 0;
        let packets = encoder
            .encode_texture(&tex, i * frame_step_hns, force_idr)
            .expect("encode_texture");
        for pkt in packets {
            if pkt.is_keyframe {
                keyframes += 1;
            }
            sink.push_video(pkt);
        }
    }

    for pkt in encoder.flush().expect("flush") {
        if pkt.is_keyframe {
            keyframes += 1;
        }
        sink.push_video(pkt);
    }

    assert!(keyframes >= 2, "expected >= 2 keyframes (1.0s IDR cadence), got {keyframes}");

    let snapshot = sink.snapshot();
    let out_dir = std::env::temp_dir().join("backbuffer_nvenc_test");
    std::fs::create_dir_all(&out_dir).unwrap();
    let out_mp4 = out_dir.join("nvenc_90f.mp4");
    let _ = std::fs::remove_file(&out_mp4);
    let mux_cfg = MuxConfig {
        width: 1280,
        height: 720,
        fps: 60,
        codec: VideoCodec::H264,
        video_bitrate_bps: 4_500_000,
        audio_bitrate_bps: 160_000,
    };
    mux_snapshot_to_mp4(&snapshot, &out_mp4, &mux_cfg).expect("mux_snapshot_to_mp4");
    assert!(out_mp4.exists());

    // Verify IMFSourceReader decodes >= 85 frames
    unsafe {
        MFStartup(MF_VERSION, 0).expect("MFStartup");
        let decoded = {
            let url = HSTRING::from(out_mp4.to_string_lossy().as_ref());
            let reader: IMFSourceReader =
                MFCreateSourceReaderFromURL(&url, None).expect("MFCreateSourceReaderFromURL");
            let mut decoded = 0usize;
            loop {
                let mut flags = 0u32;
                let mut sample = None;
                reader
                    .ReadSample(
                        MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                        0,
                        None,
                        Some(&mut flags),
                        None,
                        Some(&mut sample),
                    )
                    .expect("ReadSample");
                if sample.is_some() {
                    decoded += 1;
                }
                if (flags & 0x2) != 0 || decoded >= 90 {
                    // MF_SOURCE_READERF_ENDOFSTREAM = 0x2
                    break;
                }
                if sample.is_none() {
                    break;
                }
            }
            decoded
        };
        let _ = MFShutdown();
        assert!(decoded >= 85, "expected >= 85 decoded frames, got {decoded}");
    }
    let _ = std::fs::remove_file(&out_mp4);
}
