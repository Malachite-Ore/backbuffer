import AVFoundation
import CoreAudio
import CoreMedia
import Foundation
import XCTest
@testable import BackbufferCore

private final class RecordTestPacketCollector: @unchecked Sendable {
    private let lock = NSLock()
    private var storage: [BufferedVideoPacket] = []

    func append(_ packet: BufferedVideoPacket) {
        lock.withLock {
            storage.append(packet)
        }
    }

    var packets: [BufferedVideoPacket] {
        lock.withLock { storage }
    }
}

final class RecordModeCoreTests: XCTestCase {
    private var tempRoot: URL!

    override func setUpWithError() throws {
        try super.setUpWithError()
        tempRoot = FileManager.default.temporaryDirectory
            .appendingPathComponent("backbuffer-record-tests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: tempRoot, withIntermediateDirectories: true)
    }

    override func tearDownWithError() throws {
        if let tempRoot, FileManager.default.fileExists(atPath: tempRoot.path) {
            try? FileManager.default.removeItem(at: tempRoot)
        }
        try super.tearDownWithError()
    }

    // MARK: - Task 1: Models, Settings Compatibility, HotKeys & Sound Cues

    func testLegacyV12SettingsJSONDecodesWithRecordModeDefaultsAndRoundTrips() throws {
        let legacyV12JSON = """
        {
          "fps": 60,
          "resolutionCap": "p1080",
          "quality": "balanced",
          "codec": "hevc",
          "bufferDuration": 30,
          "shareCap": 20,
          "outputRootPath": "/tmp/BackbufferV12",
          "saveHotKey": {
            "keyCode": 1,
            "carbonModifiers": 4608,
            "displayString": "⌃⇧S"
          },
          "playSoundOnSave": true,
          "saveSoundChoice": "medalDoubleChime",
          "recordMicrophone": true,
          "microphoneGain": 1.25,
          "isMicrophoneMuted": false,
          "separateAudioTracksInMaster": true,
          "privacyMode": "strictAllowlist",
          "allowedAppBundleIDs": ["com.example.game"],
          "blockedAppBundleIDs": [],
          "rememberedApps": []
        }
        """.data(using: .utf8)!

        let decoded = try JSONDecoder().decode(CaptureSettings.self, from: legacyV12JSON)
        XCTAssertEqual(decoded.captureMode, .replay)
        XCTAssertEqual(decoded.toggleRecordHotKey, .defaultToggleRecord)
        XCTAssertEqual(decoded.recordHotKeyBehavior, .strictModeSeparation)
        XCTAssertEqual(
            decoded.recordingsDirectoryURL.standardizedFileURL,
            URL(fileURLWithPath: "/tmp/BackbufferV12/Recordings", isDirectory: true).standardizedFileURL
        )

        var customized = decoded
        customized.captureMode = .record
        customized.toggleRecordHotKey = .f10Preset
        customized.recordHotKeyBehavior = .autoSwitchToRecord

        let encodedCustom = try JSONEncoder().encode(customized)
        let roundTrippedCustom = try JSONDecoder().decode(CaptureSettings.self, from: encodedCustom)
        XCTAssertEqual(roundTrippedCustom, customized)

        // Explicitly clearing toggleRecordHotKey to nil must persist across encode/decode rather than reverting.
        var clearedKey = customized
        clearedKey.toggleRecordHotKey = nil
        let encodedCleared = try JSONEncoder().encode(clearedKey)
        let roundTrippedCleared = try JSONDecoder().decode(CaptureSettings.self, from: encodedCleared)
        XCTAssertNil(roundTrippedCleared.toggleRecordHotKey)
        XCTAssertEqual(roundTrippedCleared, clearedKey)

        // Verify new BackbufferError descriptions are populated.
        XCTAssertNotNil(
            BackbufferError.insufficientDiskSpace(
                availableBytes: 120_000_000,
                requiredBytes: ClipLibraryStore.minimumRecordingFreeSpaceBytes
            ).errorDescription
        )
        XCTAssertNotNil(BackbufferError.recordingFailed("disk full").errorDescription)
        XCTAssertNotNil(BackbufferError.recordingAlreadyActive.errorDescription)
    }

    func testRecordHotKeyBehaviorOrderDescriptionsAndHotKeyPresets() {
        XCTAssertEqual(
            RecordHotKeyBehavior.allCases,
            [.strictModeSeparation, .autoSwitchToRecord],
            "Strict Mode Separation MUST be first in CaseIterable (index 0, top UI option, default)."
        )
        XCTAssertEqual(CaptureSettings.default.recordHotKeyBehavior, .strictModeSeparation)

        for behavior in RecordHotKeyBehavior.allCases {
            XCTAssertFalse(behavior.title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            XCTAssertGreaterThan(
                behavior.detailedDescription.count,
                60,
                "Expected elaborate user-facing description for \(behavior)"
            )
        }

        XCTAssertEqual(CaptureMode.replay.displayName, "Replay")
        XCTAssertEqual(CaptureMode.record.displayName, "Record")

        let toggleRecord = HotKeyShortcut.defaultToggleRecord
        XCTAssertEqual(toggleRecord.keyCode, 15)
        XCTAssertEqual(
            toggleRecord.carbonModifiers,
            HotKeyShortcut.carbonOptionKey | HotKeyShortcut.carbonShiftKey
        )
        XCTAssertEqual(toggleRecord.displayString, "⌥⇧R")
        XCTAssertNotEqual(toggleRecord, HotKeyShortcut.defaultSaveClip)
        XCTAssertNil(
            HotKeyShortcut.validationMessage(
                keyCode: toggleRecord.keyCode,
                carbonModifiers: toggleRecord.carbonModifiers
            )
        )

        let f10 = HotKeyShortcut.f10Preset
        XCTAssertEqual(f10.keyCode, 109)
        XCTAssertEqual(f10.carbonModifiers, 0)
        XCTAssertEqual(f10.displayString, "F10")
        XCTAssertNil(HotKeyShortcut.validationMessage(keyCode: f10.keyCode, carbonModifiers: f10.carbonModifiers))
    }

    func testRecordStartAndStopSoundCuesAreValidDistinctWAVs() throws {
        let startWav = SaveSoundCueLibrary.wavData(for: .recordStart)
        let stopWav = SaveSoundCueLibrary.wavData(for: .recordStop)
        let saveWav = SaveSoundCueLibrary.wavData(for: .medalDoubleChime)

        XCTAssertNotEqual(startWav, stopWav)
        XCTAssertNotEqual(startWav, saveWav)
        XCTAssertNotEqual(stopWav, saveWav)

        for wav in [startWav, stopWav] {
            XCTAssertEqual(String(data: wav.subdata(in: 0..<4), encoding: .ascii), "RIFF")
            XCTAssertEqual(String(data: wav.subdata(in: 8..<12), encoding: .ascii), "WAVE")
            let player = try AVAudioPlayer(data: wav)
            XCTAssertEqual(player.numberOfChannels, 2)
            XCTAssertGreaterThan(player.duration, 0.10)
        }
    }

    func testReplayRingBufferConformsToCaptureSink() throws {
        let ringBuffer = ReplayRingBuffer(maxBufferSeconds: 4.0)
        let sink: any CaptureSink = ringBuffer

        for idx in 0..<30 {
            let packet = try TestMediaFactory.makeDummyVideoPacket(
                ptsSeconds: 10.0 + Double(idx) / 30.0,
                durationSeconds: 1.0 / 30.0,
                isKeyframe: idx == 0
            )
            sink.appendVideo(packet)
        }
        sink.appendSystemAudio(TestMediaFactory.makeSineAudioChunk(ptsSeconds: 10.1, durationSeconds: 0.02))
        sink.appendMicAudio(TestMediaFactory.makeSineAudioChunk(ptsSeconds: 10.1, durationSeconds: 0.02, frequencyHz: 880))

        let snap = ringBuffer.snapshotWithMic()
        XCTAssertEqual(snap.video.count, 30)
        XCTAssertEqual(snap.systemAudio.count, 1)
        XCTAssertEqual(snap.micAudio.count, 1)
    }

    func testVideoEncoderRequestImmediateKeyframeForcesIDR() throws {
        let collector = RecordTestPacketCollector()
        let encoder = try VideoEncoder(
            width: 320,
            height: 180,
            codec: .h264,
            bitrateBps: 1_200_000,
            fps: 30,
            maxKeyframeIntervalSeconds: 60.0,
            onPacket: { collector.append($0) }
        )

        for frameIndex in 0..<15 {
            let pb = try TestMediaFactory.makeNV12PixelBuffer(width: 320, height: 180, frameIndex: frameIndex)
            let pts = CMTime(seconds: 50.0 + Double(frameIndex) / 30.0, preferredTimescale: 600)
            try encoder.encode(pb, presentationTimeStamp: pts)
        }

        encoder.requestImmediateKeyframe()

        for frameIndex in 15..<25 {
            let pb = try TestMediaFactory.makeNV12PixelBuffer(width: 320, height: 180, frameIndex: frameIndex)
            let pts = CMTime(seconds: 50.0 + Double(frameIndex) / 30.0, preferredTimescale: 600)
            try encoder.encode(pb, presentationTimeStamp: pts)
        }

        try encoder.flush()
        encoder.invalidate()

        let packets = collector.packets
        XCTAssertEqual(packets.count, 25)
        XCTAssertTrue(packets[0].isKeyframe)
        XCTAssertTrue(
            packets[15].isKeyframe,
            "Frame immediately following requestImmediateKeyframe() must be forced as an IDR keyframe."
        )
    }

    func testRecordingTimelineClockMultiPausePTSRebasingAndFrozenElapsed() {
        var clock = RecordingTimelineClock()
        XCTAssertNil(clock.originPTS)
        XCTAssertFalse(clock.isPaused)
        XCTAssertEqual(clock.cumulativePausedDuration, .zero)
        XCTAssertNil(clock.rebasedPTS(for: cmTime(100.0)))
        XCTAssertEqual(clock.activeElapsedSeconds(at: cmTime(100.0)), 0.0, accuracy: 0.0001)

        // Pause/resume prior to origin anchoring must not accumulate phantom paused duration.
        clock.pause(at: cmTime(95.0))
        XCTAssertTrue(clock.isPaused)
        XCTAssertFalse(clock.establishOriginIfNeeded(cmTime(96.0)))
        clock.resume(at: cmTime(99.0))
        XCTAssertFalse(clock.isPaused)
        XCTAssertEqual(clock.cumulativePausedDuration.seconds, 0.0, accuracy: 0.0001)

        // Establish origin at host t = 100.0s.
        XCTAssertTrue(clock.establishOriginIfNeeded(cmTime(100.0)))
        XCTAssertFalse(clock.establishOriginIfNeeded(cmTime(101.0)))
        XCTAssertNil(clock.rebasedPTS(for: cmTime(99.5)))
        XCTAssertEqual(clock.rebasedPTS(for: cmTime(100.0))?.seconds ?? -1, 0.0, accuracy: 0.0001)
        XCTAssertEqual(clock.rebasedPTS(for: cmTime(102.0))?.seconds ?? -1, 2.0, accuracy: 0.0001)
        XCTAssertEqual(clock.activeElapsedSeconds(at: cmTime(102.0)), 2.0, accuracy: 0.0001)

        // Pause #1: 102.0s -> 104.0s (2.0s paused).
        clock.pause(at: cmTime(102.0))
        clock.pause(at: cmTime(103.0)) // duplicate pause is a no-op
        XCTAssertTrue(clock.isPaused)
        XCTAssertNil(clock.rebasedPTS(for: cmTime(103.0)))
        XCTAssertEqual(clock.activeElapsedSeconds(at: cmTime(103.5)), 2.0, accuracy: 0.0001)

        clock.resume(at: cmTime(104.0))
        XCTAssertFalse(clock.isPaused)
        XCTAssertEqual(clock.cumulativePausedDuration.seconds, 2.0, accuracy: 0.0001)
        XCTAssertNil(clock.rebasedPTS(for: cmTime(103.5)), "Stale timestamps captured during pause must be rejected.")
        XCTAssertEqual(clock.rebasedPTS(for: cmTime(104.0))?.seconds ?? -1, 2.0, accuracy: 0.0001)
        XCTAssertEqual(clock.rebasedPTS(for: cmTime(106.0))?.seconds ?? -1, 4.0, accuracy: 0.0001)
        XCTAssertEqual(clock.activeElapsedSeconds(at: cmTime(106.0)), 4.0, accuracy: 0.0001)

        // Pause #2: 106.0s -> 111.0s (5.0s paused; cumulative = 7.0s).
        clock.pause(at: cmTime(106.0))
        XCTAssertEqual(clock.activeElapsedSeconds(at: cmTime(110.5)), 4.0, accuracy: 0.0001)

        clock.resume(at: cmTime(111.0))
        XCTAssertEqual(clock.cumulativePausedDuration.seconds, 7.0, accuracy: 0.0001)
        XCTAssertEqual(clock.rebasedPTS(for: cmTime(111.0))?.seconds ?? -1, 4.0, accuracy: 0.0001)
        XCTAssertEqual(clock.rebasedPTS(for: cmTime(112.5))?.seconds ?? -1, 5.5, accuracy: 0.0001)
        XCTAssertEqual(clock.activeElapsedSeconds(at: cmTime(112.5)), 5.5, accuracy: 0.0001)
    }

    // MARK: - Task 2: LiveAudioTrackMixer

    func testLiveAudioTrackMixerSyncGainMuteStemsAndPauseAlignment() throws {
        let mixer = LiveAudioTrackMixer(includeSeparateStems: true, jitterWindowFrames: 4_800)

        // Feed 0.24s of system audio (4,000 L / -4,000 R) starting at t = 0.0s,
        // and mic audio (6,000 L / 6,000 R) arriving 30 ms out of phase (starting at t = 0.030s).
        for idx in 0..<12 {
            let sysPTS = CMTime(value: CMTimeValue(idx * 960), timescale: 48_000)
            let sysChunk = makeConstantStereoChunk(pts: sysPTS, frameCount: 960, left: 4_000, right: -4_000)
            mixer.appendSystemAudio(sysChunk, rebasedPTS: sysPTS)
        }

        // Before mic arrives, jitter window keeps last 100 ms buffered; first 140 ms could drain,
        // so feed mic BEFORE draining to verify out-of-phase 30 ms arrival mixes cleanly!
        for idx in 0..<10 {
            let micPTS = CMTime(value: CMTimeValue(1_440 + idx * 960), timescale: 48_000) // +30 ms = 1,440 frames
            let micChunk = makeConstantStereoChunk(pts: micPTS, frameCount: 960, left: 6_000, right: 6_000)
            mixer.appendMicAudio(micChunk, rebasedPTS: micPTS)
        }

        // Watermark = 12 * 960 = 11,520 frames (0.24s). Safe bound = 11,520 - 4,800 = 6,720 frames -> 7 chunks of 960.
        let unmutedFrames = mixer.drainReadyFrames(micGain: 0.5, isMicMuted: false)
        XCTAssertEqual(unmutedFrames.count, 7)

        // Chunk 0 covers 0..<960 (0..20 ms, before mic starts at 30 ms).
        let chunk0Mix = extractInt16Samples(unmutedFrames[0].mixPCM)
        let chunk0Game = extractInt16Samples(try XCTUnwrap(unmutedFrames[0].systemPCM))
        let chunk0Mic = extractInt16Samples(try XCTUnwrap(unmutedFrames[0].micPCM))
        XCTAssertEqual(chunk0Mix[0], 4_000)
        XCTAssertEqual(chunk0Mix[1], -4_000)
        XCTAssertEqual(chunk0Game[0], 4_000)
        XCTAssertEqual(chunk0Mic[0], 0)

        // Chunk 2 covers 1920..<2880 (40..60 ms, both system and mic active; gain 0.5 -> +3,000 in Mix, +6,000 raw in Mic stem).
        let chunk2Mix = extractInt16Samples(unmutedFrames[2].mixPCM)
        let chunk2Game = extractInt16Samples(try XCTUnwrap(unmutedFrames[2].systemPCM))
        let chunk2Mic = extractInt16Samples(try XCTUnwrap(unmutedFrames[2].micPCM))
        XCTAssertEqual(chunk2Mix[0], 7_000)   // 4000 + 6000 * 0.5
        XCTAssertEqual(chunk2Mix[1], -1_000)  // -4000 + 6000 * 0.5
        XCTAssertEqual(chunk2Game[0], 4_000)
        XCTAssertEqual(chunk2Game[1], -4_000)
        XCTAssertEqual(chunk2Mic[0], 6_000)   // pre-gain clean NLE stem
        XCTAssertEqual(chunk2Mic[1], 6_000)

        // Live mute mid-stream: flush pause boundary with isMicMuted = true.
        let pausedFlush = mixer.flushUpToPauseBoundary(micGain: 1.5, isMicMuted: true)
        XCTAssertFalse(pausedFlush.isEmpty)
        let mutedFirst = try XCTUnwrap(pausedFlush.first)
        let mutedMix = extractInt16Samples(mutedFirst.mixPCM)
        let mutedMicStem = extractInt16Samples(try XCTUnwrap(mutedFirst.micPCM))
        XCTAssertEqual(mutedMix[0], 4_000)
        XCTAssertEqual(mutedMix[1], -4_000)
        XCTAssertEqual(mutedMicStem[0], 0, "Muted microphone stem must be zeroed.")

        // Resume at boundary (frame 11,520) with +3 frame HAL drift; verify seamless snap without gap.
        let resumedPTSWithDrift = CMTime(value: CMTimeValue(11_520 + 3), timescale: 48_000)
        let resumedSys = makeConstantStereoChunk(pts: resumedPTSWithDrift, frameCount: 960, left: 2_500, right: -2_500)
        mixer.appendSystemAudio(resumedSys, rebasedPTS: resumedPTSWithDrift)

        let postResumeTail = mixer.drainAllRemaining(upToRebasedPTS: nil, micGain: 1.0, isMicMuted: false)
        XCTAssertEqual(postResumeTail.count, 1)
        XCTAssertEqual(postResumeTail[0].pts.value, 11_520)
        let postMix = extractInt16Samples(postResumeTail[0].mixPCM)
        XCTAssertEqual(postMix[0], 2_500, "Minor +3 frame HAL drift at resume must snap cleanly without a zero hole.")
        XCTAssertEqual(postMix[1], -2_500)
    }

    // MARK: - Task 2: StreamingRecordingWriter

    func testStreamingRecordingWriterStopsBeforeFirstKeyframeReturnsCancelledEmpty() async throws {
        let outputURL = tempRoot.appendingPathComponent("Recordings/empty_double_tap.mp4")
        let writer = StreamingRecordingWriter(
            outputURL: outputURL,
            audioBitrateBps: 160_000,
            recordMicrophone: false,
            includeSeparateStems: false,
            micGainProvider: { 1.0 },
            micMutedProvider: { false }
        )

        // Send only non-keyframe packets and audio before stopping immediately.
        writer.appendVideo(try TestMediaFactory.makeDummyVideoPacket(ptsSeconds: 10.0, isKeyframe: false))
        writer.appendSystemAudio(TestMediaFactory.makeSineAudioChunk(ptsSeconds: 10.0, durationSeconds: 0.02))

        let stats = writer.currentStats(at: cmTime(10.05))
        XCTAssertFalse(stats.hasWrittenKeyframe)
        XCTAssertEqual(stats.elapsedSeconds, 0.0, accuracy: 0.001)

        let result = try await writer.finish()
        XCTAssertEqual(result, .cancelledEmpty)
        XCTAssertFalse(
            FileManager.default.fileExists(atPath: outputURL.path),
            "Cancelled empty recording must not leave a 0-byte or corrupt MP4 on disk."
        )
    }

    func testStreamingRecordingWriterFragmentedMP4MultiPauseResumeAndTrackCounts() async throws {
        // Part A: Single Mix audio track across TWO pause/resume cycles (3 active seconds, 5 paused seconds).
        let pausedURL = tempRoot.appendingPathComponent("Recordings/paused_session.mp4")
        let writerA = StreamingRecordingWriter(
            outputURL: pausedURL,
            audioBitrateBps: 128_000,
            recordMicrophone: false,
            includeSeparateStems: false,
            micGainProvider: { 1.0 },
            micMutedProvider: { false }
        )

        let encoderA = try VideoEncoder(
            width: 320,
            height: 180,
            codec: .h264,
            bitrateBps: 1_200_000,
            fps: 30,
            maxKeyframeIntervalSeconds: 1.0,
            onPacket: { writerA.appendVideo($0) }
        )

        // Segment 1: host 100.0 ..< 101.0 (1.0s active)
        try encodeSegment(
            encoder: encoderA,
            writer: writerA,
            startSeconds: 100.0,
            frameCount: 30,
            fps: 30,
            includeMic: false
        )

        // Pause #1: host 101.0 ..< 103.0 (2.0s paused)
        writerA.pause(at: cmTime(101.0))
        let pausedStats = writerA.currentStats(at: cmTime(102.5))
        XCTAssertTrue(pausedStats.isPaused)
        XCTAssertTrue(pausedStats.hasWrittenKeyframe)
        XCTAssertEqual(pausedStats.elapsedSeconds, 1.0, accuracy: 0.1)
        XCTAssertGreaterThan(pausedStats.fileBytes, 0)

        // Resume #1 at host 103.0 -> Segment 2: host 103.0 ..< 104.0 (1.0s active)
        writerA.resume(at: cmTime(103.0))
        encoderA.requestImmediateKeyframe()
        try encodeSegment(
            encoder: encoderA,
            writer: writerA,
            startSeconds: 103.0,
            frameCount: 30,
            fps: 30,
            includeMic: false
        )

        // Pause #2: host 104.0 ..< 107.0 (3.0s paused)
        writerA.pause(at: cmTime(104.0))
        writerA.resume(at: cmTime(107.0))
        encoderA.requestImmediateKeyframe()

        // Segment 3: host 107.0 ..< 108.0 (1.0s active)
        try encodeSegment(
            encoder: encoderA,
            writer: writerA,
            startSeconds: 107.0,
            frameCount: 30,
            fps: 30,
            includeMic: false
        )
        encoderA.invalidate()

        let finishA = try await writerA.finish()
        guard case .saved(let savedURLA, let durationA, let fileBytesA) = finishA else {
            XCTFail("Expected .saved result, got \(finishA)")
            return
        }
        XCTAssertEqual(savedURLA.standardizedFileURL, pausedURL.standardizedFileURL)
        XCTAssertGreaterThan(fileBytesA, 0)
        XCTAssertTrue((2.6...3.4).contains(durationA), "Expected ~3.0s active duration, got \(durationA)")

        let assetA = AVURLAsset(url: savedURLA)
        let assetDurationA = try await assetA.load(.duration).seconds
        XCTAssertTrue(
            (2.6...3.4).contains(assetDurationA),
            "MP4 duration must exclude the 5.0s of paused intervals; got \(assetDurationA)s"
        )
        let videoTracksA = try await assetA.loadTracks(withMediaType: .video)
        let audioTracksA = try await assetA.loadTracks(withMediaType: .audio)
        XCTAssertEqual(videoTracksA.count, 1)
        XCTAssertEqual(audioTracksA.count, 1)
        let audioAEnabled = try await audioTracksA[0].load(.isEnabled)
        XCTAssertTrue(audioAEnabled)

        // Part B: 3-track NLE stems (Mix enabled + Game Audio disabled + Microphone disabled).
        let stemsURL = tempRoot.appendingPathComponent("Recordings/three_stems.mp4")
        let writerB = StreamingRecordingWriter(
            outputURL: stemsURL,
            audioBitrateBps: 128_000,
            recordMicrophone: true,
            includeSeparateStems: true,
            micGainProvider: { 1.0 },
            micMutedProvider: { false }
        )

        let encoderB = try VideoEncoder(
            width: 320,
            height: 180,
            codec: .h264,
            bitrateBps: 1_200_000,
            fps: 30,
            maxKeyframeIntervalSeconds: 1.0,
            onPacket: { writerB.appendVideo($0) }
        )
        try encodeSegment(
            encoder: encoderB,
            writer: writerB,
            startSeconds: 200.0,
            frameCount: 45,
            fps: 30,
            includeMic: true
        )
        encoderB.invalidate()

        let finishB = try await writerB.finish()
        guard case .saved(let savedURLB, _, let fileBytesB) = finishB else {
            XCTFail("Expected .saved result for 3-stem recording, got \(finishB)")
            return
        }
        XCTAssertGreaterThan(fileBytesB, 0)

        let assetB = AVURLAsset(url: savedURLB)
        let videoTracksB = try await assetB.loadTracks(withMediaType: .video)
        let audioTracksB = try await assetB.loadTracks(withMediaType: .audio)
        XCTAssertEqual(videoTracksB.count, 1)
        XCTAssertEqual(audioTracksB.count, 3)

        var enabledFlagsB: [Bool] = []
        for track in audioTracksB {
            enabledFlagsB.append(try await track.load(.isEnabled))
        }
        XCTAssertEqual(enabledFlagsB, [true, false, false])
    }

    // MARK: - Task 2: ClipLibraryStore Recordings, Exclusion & Trim Routing

    func testClipLibraryStoreRecordingsScanningExclusionTrimRoutingAndDiskSpace() async throws {
        let store = try ClipLibraryStore(rootDirectory: tempRoot)

        var isRecordingsDir: ObjCBool = false
        XCTAssertTrue(FileManager.default.fileExists(atPath: store.recordingsDirectory.path, isDirectory: &isRecordingsDir))
        XCTAssertTrue(isRecordingsDir.boolValue)

        // Verify disk space helper and 500 MB threshold.
        XCTAssertEqual(ClipLibraryStore.minimumRecordingFreeSpaceBytes, 500_000_000)
        let availableBytes = ClipLibraryStore.availableDiskSpaceBytes(at: store.recordingsDirectory)
        XCTAssertNotNil(availableBytes)
        XCTAssertGreaterThan(availableBytes ?? 0, 0)

        // Verify nextRecordingURL collision disambiguation.
        var components = DateComponents()
        components.year = 2026
        components.month = 12
        components.day = 6
        components.hour = 14
        components.minute = 30
        components.second = 0
        let fixedDate = try XCTUnwrap(Calendar.current.date(from: components))

        let rec1 = store.nextRecordingURL(for: fixedDate)
        let rec2 = store.nextRecordingURL(for: fixedDate)
        XCTAssertEqual(rec1.lastPathComponent, "Recording_2026-12-06_14-30-00.mp4")
        XCTAssertEqual(rec2.lastPathComponent, "Recording_2026-12-06_14-30-00-2.mp4")
        XCTAssertEqual(rec1.deletingLastPathComponent().standardizedFileURL, store.recordingsDirectory.standardizedFileURL)

        // Write 1 clip in Masters/, 1 finished recording + 1 active recording in Recordings/.
        let clipURL = store.mastersDirectory.appendingPathComponent("Backbuffer_2026-12-06_14-00-00.mp4")
        let finishedRecURL = store.recordingsDirectory.appendingPathComponent("Recording_2026-12-06_14-10-00.mp4")
        let activeRecURL = store.recordingsDirectory.appendingPathComponent("Recording_2026-12-06_14-20-00.mp4")

        try await TestMediaFactory.makeSyntheticMP4(
            to: clipURL,
            durationSeconds: 1.5,
            fps: 30,
            width: 320,
            height: 180,
            videoBitrateBps: 800_000,
            codec: .h264,
            includeAudio: false
        )
        try await TestMediaFactory.makeSyntheticMP4(
            to: finishedRecURL,
            durationSeconds: 2.0,
            fps: 30,
            width: 320,
            height: 180,
            videoBitrateBps: 800_000,
            codec: .h264,
            includeAudio: false
        )
        try await TestMediaFactory.makeSyntheticMP4(
            to: activeRecURL,
            durationSeconds: 1.0,
            fps: 30,
            width: 320,
            height: 180,
            videoBitrateBps: 800_000,
            codec: .h264,
            includeAudio: false
        )

        let loaded = try await store.loadClips(activeCap: .mb20, excludingURLs: [activeRecURL])
        XCTAssertEqual(loaded.count, 2, "In-progress recording in excludingURLs must be skipped.")

        let clipRecord = try XCTUnwrap(loaded.first { $0.kind == .clip })
        let recRecord = try XCTUnwrap(loaded.first { $0.kind == .recording })

        XCTAssertEqual(clipRecord.masterURL.lastPathComponent, clipURL.lastPathComponent)
        XCTAssertEqual(clipRecord.shareStatus, .fitsDirectly)

        XCTAssertEqual(recRecord.masterURL.lastPathComponent, finishedRecURL.lastPathComponent)
        XCTAssertEqual(
            recRecord.shareStatus,
            .disabled,
            "Recordings without an explicit Shared/ copy must default to .disabled shareStatus."
        )

        // Verify nextTrimURL routes .clip -> Masters/ and .recording -> Recordings/.
        let trimRange = TrimRange(startSeconds: 0.2, endSeconds: 1.2)
        let trimmedClipURL = store.nextTrimURL(for: clipRecord, range: trimRange)
        let trimmedRecURL = store.nextTrimURL(for: recRecord, range: trimRange)

        XCTAssertEqual(
            trimmedClipURL.deletingLastPathComponent().standardizedFileURL,
            store.mastersDirectory.standardizedFileURL
        )
        XCTAssertEqual(
            trimmedRecURL.deletingLastPathComponent().standardizedFileURL,
            store.recordingsDirectory.standardizedFileURL
        )

        // Deleting a recording removes it cleanly from Recordings/.
        try store.deleteClip(recRecord)
        XCTAssertFalse(FileManager.default.fileExists(atPath: finishedRecURL.path))
    }

    // MARK: - Helpers

    private func cmTime(_ seconds: Double) -> CMTime {
        CMTime(seconds: seconds, preferredTimescale: 600)
    }

    private func makeConstantStereoChunk(
        pts: CMTime,
        frameCount: Int,
        left: Int16,
        right: Int16
    ) -> BufferedAudioChunk {
        var samples = [Int16](repeating: 0, count: frameCount * 2)
        for frame in 0..<frameCount {
            samples[frame * 2] = left
            samples[frame * 2 + 1] = right
        }
        let data = samples.withUnsafeBufferPointer { Data(buffer: $0) }
        let duration = CMTime(value: CMTimeValue(frameCount), timescale: 48_000)
        return BufferedAudioChunk(
            pts: pts,
            duration: duration,
            pcmData: data,
            asbd: AudioPCMTrackMixer.canonicalASBD(),
            frameCount: UInt32(frameCount)
        )
    }

    private func extractInt16Samples(_ data: Data) -> [Int16] {
        var result: [Int16] = []
        data.withUnsafeBytes { raw in
            let count = raw.count / MemoryLayout<Int16>.stride
            result.reserveCapacity(count)
            for idx in 0..<count {
                result.append(Int16(littleEndian: raw.loadUnaligned(fromByteOffset: idx * 2, as: Int16.self)))
            }
        }
        return result
    }

    private func encodeSegment(
        encoder: VideoEncoder,
        writer: StreamingRecordingWriter,
        startSeconds: Double,
        frameCount: Int,
        fps: Int,
        includeMic: Bool
    ) throws {
        let segmentDuration = Double(frameCount) / Double(fps)
        let audioChunksCount = Int((segmentDuration / 0.02).rounded())

        for frameIdx in 0..<frameCount {
            let pb = try TestMediaFactory.makeNV12PixelBuffer(width: 320, height: 180, frameIndex: frameIdx)
            let pts = CMTime(seconds: startSeconds + Double(frameIdx) / Double(fps), preferredTimescale: 600)
            try encoder.encode(pb, presentationTimeStamp: pts)
        }
        // Flush VideoToolbox before appending audio so the leading keyframe initializes the writer first.
        try encoder.flush()

        for audioIdx in 0..<audioChunksCount {
            let ptsSec = startSeconds + Double(audioIdx) * 0.02
            writer.appendSystemAudio(
                TestMediaFactory.makeSineAudioChunk(ptsSeconds: ptsSec, durationSeconds: 0.02, frequencyHz: 440.0)
            )
            if includeMic {
                writer.appendMicAudio(
                    TestMediaFactory.makeSineAudioChunk(ptsSeconds: ptsSec, durationSeconds: 0.02, frequencyHz: 880.0)
                )
            }
        }
    }
}
