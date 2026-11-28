use backbuffer_core::model::VideoCodec;
use backbuffer_core::muxer::{default_clip_filename, mux_snapshot_to_mp4, MuxConfig};
use backbuffer_core::ring_buffer::{ClipSnapshot, EncodedVideoPacket, PcmAudioChunk};
use windows::core::HSTRING;
use windows::Win32::Media::MediaFoundation::{
    MFCreateSourceReaderFromURL, MFShutdown, MFStartup, MF_SOURCE_READER_FIRST_AUDIO_STREAM,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

#[test]
fn muxer_writes_mp4_and_source_reader_opens_it() {
    let dir = std::env::temp_dir().join(format!("backbuffer_mux_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out_path = dir.join(default_clip_filename());

    // Minimal valid-ish H.264 Annex-B SPS/PPS + 4-byte length-prefixed IDR slice
    let seq_header = vec![
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xC0, 0x1E, 0xD9, 0x00, 0xA0, 0x47, 0xFE, 0x88,
        0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x38, 0x80,
    ];
    let idr_annex_b = vec![0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21, 0xA0];

    let snap = ClipSnapshot {
        video: vec![EncodedVideoPacket {
            pts_hns: 0,
            duration_hns: 166_666,
            is_keyframe: true,
            data: idr_annex_b,
            sequence_header: Some(seq_header),
        }],
        audio: vec![PcmAudioChunk {
            pts_hns: 0,
            duration_hns: 213_333,
            samples: vec![0i16; 1024 * 2],
        }],
    };

    let cfg = MuxConfig {
        width: 1280,
        height: 720,
        fps: 60,
        codec: VideoCodec::H264,
        video_bitrate_bps: 4_500_000,
        audio_bitrate_bps: 160_000,
    };

    let written = mux_snapshot_to_mp4(&snap, &out_path, &cfg).expect("muxer should succeed");
    assert!(written.exists());
    assert!(std::fs::metadata(&written).unwrap().len() > 0);

    unsafe {
        let hr_co = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, 0).unwrap();
        {
            let url = HSTRING::from(written.as_os_str());
            let reader =
                MFCreateSourceReaderFromURL(&url, None).expect("IMFSourceReader should open MP4");
            let mt = reader.GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32);
            assert!(mt.is_ok(), "video stream media type should be readable");
        }
        let _ = MFShutdown();
        if hr_co.is_ok() {
            CoUninitialize();
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn muxer_empty_audio_still_writes_continuous_audio_stream() {
    let dir = std::env::temp_dir().join(format!("backbuffer_mux_empty_audio_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out_path = dir.join(default_clip_filename());

    let seq_header = vec![
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xC0, 0x1E, 0xD9, 0x00, 0xA0, 0x47, 0xFE, 0x88,
        0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x38, 0x80,
    ];
    let idr_annex_b = vec![0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21, 0xA0];

    let snap = ClipSnapshot {
        video: vec![
            EncodedVideoPacket {
                pts_hns: 0,
                duration_hns: 5_000_000,
                is_keyframe: true,
                data: idr_annex_b.clone(),
                sequence_header: Some(seq_header),
            },
            EncodedVideoPacket {
                pts_hns: 5_000_000,
                duration_hns: 5_000_000,
                is_keyframe: false,
                data: idr_annex_b,
                sequence_header: None,
            },
        ],
        audio: Vec::new(),
    };

    let cfg = MuxConfig {
        width: 1280,
        height: 720,
        fps: 60,
        codec: VideoCodec::H264,
        video_bitrate_bps: 4_500_000,
        audio_bitrate_bps: 160_000,
    };

    let written = mux_snapshot_to_mp4(&snap, &out_path, &cfg).expect("muxer should succeed");
    unsafe {
        let hr_co = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, 0).unwrap();
        {
            let url = HSTRING::from(written.as_os_str());
            let reader =
                MFCreateSourceReaderFromURL(&url, None).expect("IMFSourceReader should open MP4");
            let v_mt = reader.GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0);
            if let Err(ref e) = v_mt {
                panic!("GetNativeMediaType(VIDEO) failed: 0x{:08X} ({:?})", e.code().0 as u32, e);
            }
            let a_mt = reader.GetNativeMediaType(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32, 0);
            if let Err(ref e) = a_mt {
                panic!("GetNativeMediaType(AUDIO) failed: 0x{:08X} ({:?})", e.code().0 as u32, e);
            }
        }
        let _ = MFShutdown();
        if hr_co.is_ok() {
            CoUninitialize();
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
