use backbuffer_core::audio_mixer::{
    canonicalize_audio_timeline, convert_to_stereo_i16, generate_silence, resample_stereo_linear,
    snap_drift_frames, AudioSampleFormat,
};
use backbuffer_core::ring_buffer::PcmAudioChunk;

#[test]
fn converts_mono_f32_and_stereo_i16_and_u8_to_stereo_i16() {
    // Mono f32 -> stereo i16
    let mono_f32: [f32; 2] = [0.5, -0.5];
    let bytes = unsafe {
        std::slice::from_raw_parts(mono_f32.as_ptr() as *const u8, std::mem::size_of_val(&mono_f32))
    };
    let out = convert_to_stereo_i16(bytes, AudioSampleFormat::F32, 1, false);
    assert_eq!(out.len(), 4);
    assert!((out[0] - 16383).abs() <= 2);
    assert_eq!(out[0], out[1]);
    assert!((out[2] + 16383).abs() <= 2);

    // Stereo u8 (128 = silence, 255 = +max)
    let u8_in = [128u8, 255u8];
    let out_u8 = convert_to_stereo_i16(&u8_in, AudioSampleFormat::U8, 2, false);
    assert_eq!(out_u8.len(), 2);
    assert_eq!(out_u8[0], 0);
    assert!(out_u8[1] > 32000);
}

#[test]
fn linear_resampler_scales_44100_to_48000() {
    // 441 stereo frames at 44100 Hz -> ~480 stereo frames at 48000 Hz
    let src: Vec<i16> = (0..441).flat_map(|i| [i as i16, -(i as i16)]).collect();
    let dst = resample_stereo_linear(&src, 44_100, 48_000);
    let out_frames = dst.len() / 2;
    assert!((out_frames as i32 - 480).abs() <= 2);
}

#[test]
fn drift_snapper_snaps_within_8_frames_and_silence_is_zeroed() {
    assert_eq!(snap_drift_frames(1000, 1005), 1005);
    assert_eq!(snap_drift_frames(1000, 1008), 1008);
    assert_eq!(snap_drift_frames(1000, 1020), 1000);

    let silence = generate_silence(480);
    assert_eq!(silence.len(), 960);
    assert!(silence.iter().all(|&s| s == 0));
}

#[test]
fn canonicalize_audio_timeline_fills_100ms_hole_at_nonzero_base() {
    let base: i64 = 5_000_000_000;
    let ms100: i64 = 1_000_000;
    let chunks = vec![
        PcmAudioChunk {
            pts_hns: base,
            duration_hns: ms100,
            samples: vec![1000i16; 4800 * 2],
        },
        // 100 ms hole between base + 100ms and base + 200ms
        PcmAudioChunk {
            pts_hns: base + 2 * ms100,
            duration_hns: ms100,
            samples: vec![2000i16; 4800 * 2],
        },
    ];

    let out = canonicalize_audio_timeline(&chunks, base, base + 3 * ms100);
    assert_eq!(out.len(), 7);
    assert_eq!(out[0].pts_hns, base);
    for (i, silence_chunk) in out[1..6].iter().enumerate() {
        assert_eq!(silence_chunk.pts_hns, base + ms100 + (i as i64) * 200_000);
        assert_eq!(silence_chunk.samples.len(), 960 * 2);
        assert!(silence_chunk.samples.iter().all(|&s| s == 0));
    }
    assert_eq!(out[6].pts_hns, base + 2 * ms100);
}
