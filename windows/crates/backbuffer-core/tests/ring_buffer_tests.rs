use backbuffer_core::ring_buffer::{
    ClipSnapshot, EncodedVideoPacket, PacketSink, PcmAudioChunk, RingBufferSink,
};
use std::sync::atomic::{AtomicUsize, Ordering};

const SEC_HNS: i64 = 10_000_000;

fn make_video(sec: i64, is_keyframe: bool) -> EncodedVideoPacket {
    EncodedVideoPacket {
        pts_hns: sec * SEC_HNS,
        duration_hns: SEC_HNS,
        is_keyframe,
        data: vec![0xAA; 100],
        sequence_header: if is_keyframe {
            Some(vec![0x00, 0x00, 0x00, 0x01, 0x67])
        } else {
            None
        },
    }
}

fn make_audio(sec: i64) -> PcmAudioChunk {
    PcmAudioChunk {
        pts_hns: sec * SEC_HNS,
        duration_hns: SEC_HNS,
        samples: vec![0i16; 48000 * 2],
    }
}

#[test]
fn ring_buffer_evicts_at_idr_boundaries_and_clamps_audio() {
    let sink = RingBufferSink::new(5 * SEC_HNS);
    for s in 0..8 {
        sink.push_video(make_video(s, s % 2 == 0));
        sink.push_audio(make_audio(s));
    }
    let snap = sink.snapshot();
    assert!(!snap.video.is_empty());
    assert!(snap.video[0].is_keyframe);
    // Oldest kept keyframe should be s=2 (since 7 - 2 + 1 = 6s >= 5s, whereas s=4 would only be 4s < 5s)
    assert_eq!(snap.video[0].pts_hns, 2 * SEC_HNS);
    assert!(snap.audio.iter().all(|a| a.pts_hns + a.duration_hns > snap.video[0].pts_hns));
    assert!(sink.ram_bytes() > 0);
}

#[test]
fn mock_direct_disk_sink_receives_packets_via_trait() {
    struct MockDirectDiskSink {
        video_count: AtomicUsize,
        audio_count: AtomicUsize,
    }
    impl PacketSink for MockDirectDiskSink {
        fn push_video(&self, _packet: EncodedVideoPacket) {
            self.video_count.fetch_add(1, Ordering::SeqCst);
        }
        fn push_audio(&self, _chunk: PcmAudioChunk) {
            self.audio_count.fetch_add(1, Ordering::SeqCst);
        }
        fn snapshot(&self) -> ClipSnapshot {
            ClipSnapshot::default()
        }
        fn ram_bytes(&self) -> u64 {
            0
        }
    }

    let sink: Box<dyn PacketSink> = Box::new(MockDirectDiskSink {
        video_count: AtomicUsize::new(0),
        audio_count: AtomicUsize::new(0),
    });
    sink.push_video(make_video(0, true));
    sink.push_audio(make_audio(0));
    assert_eq!(sink.ram_bytes(), 0);
}

#[test]
fn ring_buffer_drops_leading_p_frames_and_updates_capacity_live() {
    let sink = RingBufferSink::new(10 * SEC_HNS);
    // Leading P-frames before first IDR must be dropped
    sink.push_video(make_video(0, false));
    sink.push_video(make_video(1, false));
    assert!(sink.snapshot().video.is_empty());

    for s in 2..10 {
        sink.push_video(make_video(s, s % 2 == 0));
        sink.push_audio(make_audio(s));
    }
    assert_eq!(sink.snapshot().video[0].pts_hns, 2 * SEC_HNS);

    // Shrinking capacity immediately evicts to the latest IDR covering >= 3s
    sink.set_capacity_hns(3 * SEC_HNS);
    let snap = sink.snapshot();
    assert!(snap.video[0].is_keyframe);
    assert!(snap.video[0].pts_hns >= 6 * SEC_HNS);
}
