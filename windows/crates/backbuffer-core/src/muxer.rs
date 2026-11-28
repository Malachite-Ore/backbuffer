use crate::audio_mixer::canonicalize_audio_timeline;
use crate::model::{CoreError, VideoCodec};
use crate::ring_buffer::ClipSnapshot;
use chrono::Local;
use std::path::{Path, PathBuf};
use windows::core::HSTRING;
use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, IMFSample, IMFSinkWriter, MFCreateAttributes, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFCreateSinkWriterFromURL, MFStartup, MFShutdown,
    MFMediaType_Audio, MFMediaType_Video, MFAudioFormat_AAC, MFAudioFormat_PCM,
    MFVideoFormat_H264, MFVideoFormat_HEVC, MF_MT_AAC_PAYLOAD_TYPE, MF_MT_ALL_SAMPLES_INDEPENDENT,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_SUBTYPE,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MFSampleExtension_CleanPoint, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

pub struct MuxConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: VideoCodec,
    pub video_bitrate_bps: u32,
    pub audio_bitrate_bps: u32,
}

pub fn default_clip_filename() -> String {
    let now = Local::now();
    format!("Backbuffer_{}.mp4", now.format("%Y-%m-%d_%H-%M-%S"))
}

pub fn mux_snapshot_to_mp4(
    snapshot: &ClipSnapshot,
    output_path: &Path,
    config: &MuxConfig,
) -> Result<PathBuf, CoreError> {
    if snapshot.video.is_empty() {
        return Err(CoreError::MuxFailed("no video packets to mux".into()));
    }
    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp_path = output_path.with_extension("tmp.mp4");
    if tmp_path.exists() {
        let _ = std::fs::remove_file(&tmp_path);
    }

    unsafe {
        let hr_co = CoInitializeEx(None, COINIT_MULTITHREADED);
        let did_co_init = hr_co.is_ok();
        MFStartup(MF_VERSION, 0)?;

        let res = mux_inner(snapshot, &tmp_path, config);

        let _ = MFShutdown();
        if did_co_init {
            CoUninitialize();
        }
        res?;
    }

    if output_path.exists() {
        let _ = std::fs::remove_file(output_path);
    }
    std::fs::rename(&tmp_path, output_path)?;
    Ok(output_path.to_path_buf())
}

unsafe fn mux_inner(
    snapshot: &ClipSnapshot,
    tmp_path: &Path,
    config: &MuxConfig,
) -> Result<(), CoreError> {
    let mut attrs = None;
    MFCreateAttributes(&mut attrs, 1)?;
    let attrs = attrs.unwrap();
    attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;

    let url = HSTRING::from(tmp_path.as_os_str());
    let writer: IMFSinkWriter = MFCreateSinkWriterFromURL(&url, None, Some(&attrs))?;

    // Video output type (H.264 / HEVC passthrough)
    let video_out: IMFMediaType = MFCreateMediaType()?;
    video_out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    let subtype = match config.codec {
        VideoCodec::H264 => MFVideoFormat_H264,
        VideoCodec::Hevc => MFVideoFormat_HEVC,
    };
    video_out.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
    video_out.SetUINT32(&MF_MT_AVG_BITRATE, config.video_bitrate_bps)?;
    video_out.SetUINT32(&MF_MT_INTERLACE_MODE, 2)?; // MFVideoInterlace_Progressive = 2
    let frame_size = ((config.width as u64) << 32) | (config.height as u64);
    video_out.SetUINT64(&MF_MT_FRAME_SIZE, frame_size)?;
    let frame_rate = ((config.fps as u64) << 32) | 1u64;
    video_out.SetUINT64(&MF_MT_FRAME_RATE, frame_rate)?;

    if let Some(seq) = snapshot.video.iter().find_map(|p| p.sequence_header.as_ref()) {
        video_out.SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, seq)?;
    }

    let video_stream_idx = writer.AddStream(&video_out)?;
    writer.SetInputMediaType(video_stream_idx, &video_out, None)?;

    // Audio output type (AAC) + input type (48kHz stereo 16-bit PCM)
    let has_audio = !snapshot.audio.is_empty();
    let audio_stream_idx = if has_audio {
        let audio_out: IMFMediaType = MFCreateMediaType()?;
        audio_out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        audio_out.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
        audio_out.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        audio_out.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48_000)?;
        audio_out.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        audio_out.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, config.audio_bitrate_bps / 8)?;
        audio_out.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;

        let idx = writer.AddStream(&audio_out)?;

        let audio_in: IMFMediaType = MFCreateMediaType()?;
        audio_in.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        audio_in.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        audio_in.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        audio_in.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48_000)?;
        audio_in.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        audio_in.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
        audio_in.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        audio_in.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 48_000 * 4)?;
        writer.SetInputMediaType(idx, &audio_in, None)?;
        Some(idx)
    } else {
        None
    };

    writer.BeginWriting()?;

    let base_pts = snapshot.video[0].pts_hns;
    let last_video = snapshot.video.last().unwrap();
    let end_pts = last_video.pts_hns + last_video.duration_hns.max(1);

    let canonical_audio = if let Some(_) = audio_stream_idx {
        canonicalize_audio_timeline(&snapshot.audio, base_pts, end_pts)
    } else {
        Vec::new()
    };

    let mut v_idx = 0usize;
    let mut a_idx_cur = 0usize;

    while v_idx < snapshot.video.len() || a_idx_cur < canonical_audio.len() {
        let write_video = match (
            snapshot.video.get(v_idx),
            canonical_audio.get(a_idx_cur),
        ) {
            (Some(v), Some(a)) => v.pts_hns <= a.pts_hns,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => break,
        };

        if write_video {
            let pkt = &snapshot.video[v_idx];
            v_idx += 1;
            if pkt.data.is_empty() {
                continue;
            }
            let sample = create_sample_from_bytes(&pkt.data)?;
            sample.SetSampleTime((pkt.pts_hns - base_pts).max(0))?;
            sample.SetSampleDuration(pkt.duration_hns.max(1))?;
            if pkt.is_keyframe {
                sample.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
            }
            writer.WriteSample(video_stream_idx, &sample)?;
        } else if let Some(a_stream) = audio_stream_idx {
            let chunk = &canonical_audio[a_idx_cur];
            a_idx_cur += 1;
            if chunk.samples.is_empty() {
                continue;
            }
            let bytes = std::slice::from_raw_parts(
                chunk.samples.as_ptr() as *const u8,
                chunk.samples.len() * std::mem::size_of::<i16>(),
            );
            let sample = create_sample_from_bytes(bytes)?;
            sample.SetSampleTime((chunk.pts_hns - base_pts).max(0))?;
            sample.SetSampleDuration(chunk.duration_hns.max(1))?;
            writer.WriteSample(a_stream, &sample)?;
        }
    }

    writer.Finalize()?;
    Ok(())
}

unsafe fn create_sample_from_bytes(bytes: &[u8]) -> Result<IMFSample, CoreError> {
    let sample = MFCreateSample()?;
    let buffer = MFCreateMemoryBuffer(bytes.len() as u32)?;
    let mut ptr: *mut u8 = std::ptr::null_mut();
    buffer.Lock(&mut ptr, None, None)?;
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
    buffer.Unlock()?;
    buffer.SetCurrentLength(bytes.len() as u32)?;
    sample.AddBuffer(&buffer)?;
    Ok(sample)
}
