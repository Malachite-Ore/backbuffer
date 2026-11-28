use parking_lot::Mutex;
use std::collections::VecDeque;

#[derive(Debug, Clone)]
pub struct EncodedVideoPacket {
    pub pts_hns: i64,
    pub duration_hns: i64,
    pub is_keyframe: bool,
    pub data: Vec<u8>,
    pub sequence_header: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct PcmAudioChunk {
    pub pts_hns: i64,
    pub duration_hns: i64,
    pub samples: Vec<i16>,
}

#[derive(Debug, Clone, Default)]
pub struct ClipSnapshot {
    pub video: Vec<EncodedVideoPacket>,
    pub audio: Vec<PcmAudioChunk>,
}

pub trait PacketSink: Send + Sync {
    fn push_video(&self, packet: EncodedVideoPacket);
    fn push_audio(&self, chunk: PcmAudioChunk);
    fn snapshot(&self) -> ClipSnapshot;
    fn ram_bytes(&self) -> u64;
}

struct RingState {
    capacity_hns: i64,
    video: VecDeque<EncodedVideoPacket>,
    audio: VecDeque<PcmAudioChunk>,
    video_bytes: u64,
    audio_bytes: u64,
}

pub struct RingBufferSink {
    state: Mutex<RingState>,
}

impl RingBufferSink {
    pub fn new(capacity_hns: i64) -> Self {
        Self {
            state: Mutex::new(RingState {
                capacity_hns: capacity_hns.max(1),
                video: VecDeque::new(),
                audio: VecDeque::new(),
                video_bytes: 0,
                audio_bytes: 0,
            }),
        }
    }

    pub fn set_capacity_hns(&self, capacity_hns: i64) {
        let mut st = self.state.lock();
        st.capacity_hns = capacity_hns.max(1);
        Self::evict_locked(&mut st);
    }

    pub fn stats(&self) -> (f64, u64) {
        let st = self.state.lock();
        let secs = match (st.video.front(), st.video.back()) {
            (Some(first), Some(last)) => {
                ((last.pts_hns + last.duration_hns - first.pts_hns).max(0) as f64) / 10_000_000.0
            }
            _ => 0.0,
        };
        (secs, st.video_bytes + st.audio_bytes)
    }

    fn evict_locked(st: &mut RingState) {
        if let Some(newest) = st.video.back() {
            let newest_end = newest.pts_hns + newest.duration_hns;
            let mut evict_up_to: Option<usize> = None;

            for (idx, pkt) in st.video.iter().enumerate() {
                if idx > 0 && pkt.is_keyframe {
                    let span_from_here = newest_end - pkt.pts_hns;
                    if span_from_here >= st.capacity_hns {
                        evict_up_to = Some(idx);
                    } else {
                        break;
                    }
                }
            }

            if let Some(count) = evict_up_to {
                for _ in 0..count {
                    if let Some(removed) = st.video.pop_front() {
                        let b = removed.data.len() as u64
                            + removed.sequence_header.as_ref().map_or(0, |s| s.len() as u64);
                        st.video_bytes = st.video_bytes.saturating_sub(b);
                    }
                }
            }
        }

        if let Some(first_video) = st.video.front() {
            let cutoff = first_video.pts_hns;
            while let Some(front_audio) = st.audio.front() {
                if front_audio.pts_hns + front_audio.duration_hns <= cutoff {
                    if let Some(removed) = st.audio.pop_front() {
                        let b = (removed.samples.len() * std::mem::size_of::<i16>()) as u64;
                        st.audio_bytes = st.audio_bytes.saturating_sub(b);
                    }
                } else {
                    break;
                }
            }
        }
    }

    pub fn clear(&self) {
        let mut st = self.state.lock();
        st.video.clear();
        st.audio.clear();
        st.video_bytes = 0;
        st.audio_bytes = 0;
    }
}

impl PacketSink for RingBufferSink {
    fn push_video(&self, packet: EncodedVideoPacket) {
        let mut st = self.state.lock();
        if st.video.is_empty() && !packet.is_keyframe {
            return;
        }
        let pkt_bytes = packet.data.len() as u64
            + packet.sequence_header.as_ref().map_or(0, |s| s.len() as u64);
        st.video_bytes += pkt_bytes;
        st.video.push_back(packet);

        Self::evict_locked(&mut st);
    }

    fn push_audio(&self, chunk: PcmAudioChunk) {
        let mut st = self.state.lock();
        let b = (chunk.samples.len() * std::mem::size_of::<i16>()) as u64;
        st.audio_bytes += b;
        st.audio.push_back(chunk);
    }

    fn snapshot(&self) -> ClipSnapshot {
        let st = self.state.lock();
        let Some(first_idr_idx) = st.video.iter().position(|p| p.is_keyframe) else {
            return ClipSnapshot::default();
        };
        let video: Vec<EncodedVideoPacket> = st.video.iter().skip(first_idr_idx).cloned().collect();
        let cutoff = video[0].pts_hns;
        let audio: Vec<PcmAudioChunk> = st
            .audio
            .iter()
            .filter(|a| a.pts_hns + a.duration_hns > cutoff)
            .cloned()
            .collect();
        ClipSnapshot { video, audio }
    }

    fn ram_bytes(&self) -> u64 {
        let st = self.state.lock();
        st.video_bytes + st.audio_bytes
    }
}
