use crate::ring_buffer::PcmAudioChunk;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioSampleFormat {
    U8,
    I16,
    I24,
    I32,
    F32,
    F64,
}

fn read_sample_norm(data: &[u8], byte_offset: usize, fmt: AudioSampleFormat) -> f32 {
    match fmt {
        AudioSampleFormat::U8 => {
            let v = data[byte_offset] as f32;
            (v - 128.0) / 128.0
        }
        AudioSampleFormat::I16 => {
            let v = i16::from_le_bytes([data[byte_offset], data[byte_offset + 1]]);
            (v as f32) / 32768.0
        }
        AudioSampleFormat::I24 => {
            let b0 = data[byte_offset] as i32;
            let b1 = data[byte_offset + 1] as i32;
            let b2 = (data[byte_offset + 2] as i8) as i32;
            let v = (b2 << 16) | (b1 << 8) | b0;
            (v as f32) / 8_388_608.0
        }
        AudioSampleFormat::I32 => {
            let v = i32::from_le_bytes([
                data[byte_offset],
                data[byte_offset + 1],
                data[byte_offset + 2],
                data[byte_offset + 3],
            ]);
            (v as f32) / 2_147_483_648.0
        }
        AudioSampleFormat::F32 => f32::from_le_bytes([
            data[byte_offset],
            data[byte_offset + 1],
            data[byte_offset + 2],
            data[byte_offset + 3],
        ]),
        AudioSampleFormat::F64 => f64::from_le_bytes([
            data[byte_offset],
            data[byte_offset + 1],
            data[byte_offset + 2],
            data[byte_offset + 3],
            data[byte_offset + 4],
            data[byte_offset + 5],
            data[byte_offset + 6],
            data[byte_offset + 7],
        ]) as f32,
    }
}

fn norm_to_i16(v: f32) -> i16 {
    let clamped = v.clamp(-1.0, 1.0);
    (clamped * 32767.0).round() as i16
}

pub fn convert_to_stereo_i16(
    data: &[u8],
    fmt: AudioSampleFormat,
    channels: usize,
    planar: bool,
) -> Vec<i16> {
    if channels == 0 || data.is_empty() {
        return Vec::new();
    }
    let sample_bytes = match fmt {
        AudioSampleFormat::U8 => 1,
        AudioSampleFormat::I16 => 2,
        AudioSampleFormat::I24 => 3,
        AudioSampleFormat::I32 | AudioSampleFormat::F32 => 4,
        AudioSampleFormat::F64 => 8,
    };
    let frame_bytes = sample_bytes * channels;
    let frames = data.len() / frame_bytes;
    let mut out = Vec::with_capacity(frames * 2);

    for f in 0..frames {
        let get_ch = |ch: usize| -> f32 {
            let offset = if planar {
                (ch * frames + f) * sample_bytes
            } else {
                (f * channels + ch) * sample_bytes
            };
            read_sample_norm(data, offset, fmt)
        };

        let (l, r) = if channels == 1 {
            let m = get_ch(0);
            (m, m)
        } else {
            (get_ch(0), get_ch(1))
        };
        out.push(norm_to_i16(l));
        out.push(norm_to_i16(r));
    }
    out
}

pub fn resample_stereo_linear(src: &[i16], src_rate: u32, dst_rate: u32) -> Vec<i16> {
    if src_rate == dst_rate || src.len() < 2 || src_rate == 0 || dst_rate == 0 {
        return src.to_vec();
    }
    let src_frames = src.len() / 2;
    let dst_frames = ((src_frames as f64) * (dst_rate as f64) / (src_rate as f64)).round() as usize;
    let mut out = Vec::with_capacity(dst_frames * 2);
    let ratio = (src_rate as f64) / (dst_rate as f64);

    for i in 0..dst_frames {
        let pos = (i as f64) * ratio;
        let idx = (pos.floor() as usize).min(src_frames.saturating_sub(1));
        let next = (idx + 1).min(src_frames.saturating_sub(1));
        let frac = pos - (idx as f64);

        let l0 = src[idx * 2] as f64;
        let l1 = src[next * 2] as f64;
        let r0 = src[idx * 2 + 1] as f64;
        let r1 = src[next * 2 + 1] as f64;

        out.push((l0 + (l1 - l0) * frac).round() as i16);
        out.push((r0 + (r1 - r0) * frac).round() as i16);
    }
    out
}

/// Snaps `actual_frames` to `expected_frames` if within ±8 frames.
pub fn snap_drift_frames(actual_frames: i64, expected_frames: i64) -> i64 {
    if (actual_frames - expected_frames).abs() <= 8 {
        expected_frames
    } else {
        actual_frames
    }
}

pub fn generate_silence(frames: usize) -> Vec<i16> {
    vec![0i16; frames * 2]
}

const HNS_PER_SEC: i64 = 10_000_000;
const SAMPLE_RATE: i64 = 48_000;

fn frames_to_hns(frames: i64) -> i64 {
    (frames * HNS_PER_SEC) / SAMPLE_RATE
}

fn hns_to_frames(hns: i64) -> i64 {
    (hns * SAMPLE_RATE + (HNS_PER_SEC / 2)) / HNS_PER_SEC
}

fn push_silence_sliced(
    out: &mut Vec<PcmAudioChunk>,
    start_pts_hns: i64,
    cursor_frames: &mut i64,
    total_gap_frames: i64,
) {
    const SLICE_FRAMES: i64 = 960; // 20 ms at 48 kHz
    let mut rem = total_gap_frames;
    while rem > 0 {
        let n = rem.min(SLICE_FRAMES);
        out.push(PcmAudioChunk {
            pts_hns: start_pts_hns + frames_to_hns(*cursor_frames),
            duration_hns: frames_to_hns(n),
            samples: generate_silence(n as usize),
        });
        *cursor_frames += n;
        rem -= n;
    }
}

/// Produces a continuous 48 kHz stereo `i16` timeline covering `[start_pts_hns, end_pts_hns]`,
/// filling gaps with 20 ms (960-frame) silence chunks, snapping ±8-frame drift, and trimming out-of-range samples.
pub fn canonicalize_audio_timeline(
    chunks: &[PcmAudioChunk],
    start_pts_hns: i64,
    end_pts_hns: i64,
) -> Vec<PcmAudioChunk> {
    if end_pts_hns <= start_pts_hns {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut cursor_frames: i64 = 0;
    let total_frames = hns_to_frames(end_pts_hns - start_pts_hns);

    for chunk in chunks {
        if chunk.samples.is_empty() {
            continue;
        }
        let chunk_start_frames = hns_to_frames(chunk.pts_hns - start_pts_hns);
        let chunk_frames = (chunk.samples.len() / 2) as i64;
        let snapped_start = snap_drift_frames(chunk_start_frames, cursor_frames);

        let effective_start = snapped_start.max(0);
        let skip_frames = (effective_start - snapped_start).max(0) as usize;
        if skip_frames as i64 >= chunk_frames {
            continue;
        }

        if effective_start > cursor_frames {
            let gap_frames = (effective_start - cursor_frames).min(total_frames - cursor_frames);
            if gap_frames > 0 {
                push_silence_sliced(&mut out, start_pts_hns, &mut cursor_frames, gap_frames);
            }
        }

        if cursor_frames >= total_frames {
            break;
        }

        let avail_frames = (chunk_frames - skip_frames as i64).min(total_frames - cursor_frames);
        if avail_frames > 0 {
            let start_idx = skip_frames * 2;
            let end_idx = start_idx + (avail_frames as usize) * 2;
            out.push(PcmAudioChunk {
                pts_hns: start_pts_hns + frames_to_hns(cursor_frames),
                duration_hns: frames_to_hns(avail_frames),
                samples: chunk.samples[start_idx..end_idx].to_vec(),
            });
            cursor_frames += avail_frames;
        }
    }

    if cursor_frames < total_frames {
        let rem = total_frames - cursor_frames;
        push_silence_sliced(&mut out, start_pts_hns, &mut cursor_frames, rem);
    }

    out
}
