import AVFoundation
import CoreAudio
import CoreMedia
import Foundation

public struct RecordingStats: Equatable, Sendable {
    public let elapsedSeconds: Double
    public let fileBytes: Int64
    public let isPaused: Bool
    public let hasWrittenKeyframe: Bool

    public init(
        elapsedSeconds: Double,
        fileBytes: Int64,
        isPaused: Bool,
        hasWrittenKeyframe: Bool
    ) {
        self.elapsedSeconds = elapsedSeconds
        self.fileBytes = fileBytes
        self.isPaused = isPaused
        self.hasWrittenKeyframe = hasWrittenKeyframe
    }
}

public enum RecordingFinishResult: Equatable, Sendable {
    case saved(url: URL, durationSeconds: Double, fileBytes: Int64)
    case cancelledEmpty
}

/// Real-time crash-safe fragmented MP4 (`movieFragmentInterval = 5s`) recording sink.
/// Conforms to `CaptureSink` so `CaptureCoordinator` shares one `SCStream` + `VideoEncoder` +
/// `MicrophoneCaptureEngine` pipeline across Instant Replay and Continuous Recording.
public final class StreamingRecordingWriter: CaptureSink, @unchecked Sendable {
    public let outputURL: URL
    public let audioBitrateBps: Int
    public let recordMicrophone: Bool
    public let includeSeparateStems: Bool

    private enum LifecycleState {
        case waitingForKeyframe
        case writing
        case finishing
        case finished(RecordingFinishResult)
        case cancelled
        case failed(BackbufferError)
    }

    private let queue = DispatchQueue(
        label: "io.malachiteore.backbuffer.recording.writer",
        qos: .userInitiated
    )
    private let micGainProvider: @Sendable () -> Double
    private let micMutedProvider: @Sendable () -> Bool
    private let onFatalWriteError: (@Sendable (BackbufferError) -> Void)?

    private var effectiveSeparateStems: Bool {
        recordMicrophone && includeSeparateStems
    }

    private var lifecycleState: LifecycleState = .waitingForKeyframe
    private var clock = RecordingTimelineClock()
    private let mixer: LiveAudioTrackMixer

    private var writer: AVAssetWriter?
    private var videoInput: AVAssetWriterInput?
    private var mixAudioInput: AVAssetWriterInput?
    private var gameAudioInput: AVAssetWriterInput?
    private var micAudioInput: AVAssetWriterInput?
    private var audioFormatDescription: CMAudioFormatDescription?

    private var lastVideoRebasedPTS: CMTime = .invalid
    private var lastVideoEndRebasedPTS: CMTime = .invalid
    private var lastAudioRebasedPTS: CMTime = .invalid
    private var appendedBytesEstimate: Int64 = 0

    public init(
        outputURL: URL,
        audioBitrateBps: Int,
        recordMicrophone: Bool,
        includeSeparateStems: Bool,
        micGainProvider: @escaping @Sendable () -> Double,
        micMutedProvider: @escaping @Sendable () -> Bool,
        onFatalWriteError: (@Sendable (BackbufferError) -> Void)? = nil
    ) {
        self.outputURL = outputURL
        self.audioBitrateBps = max(64_000, audioBitrateBps)
        self.recordMicrophone = recordMicrophone
        self.includeSeparateStems = includeSeparateStems
        self.micGainProvider = micGainProvider
        self.micMutedProvider = micMutedProvider
        self.onFatalWriteError = onFatalWriteError
        self.mixer = LiveAudioTrackMixer(
            includeSeparateStems: recordMicrophone && includeSeparateStems
        )
    }

    // MARK: - CaptureSink

    public func appendVideo(_ packet: BufferedVideoPacket) {
        guard packet.pts.isNumeric else { return }
        queue.async { [self] in
            appendVideoOnQueue(packet)
        }
    }

    public func appendSystemAudio(_ chunk: BufferedAudioChunk) {
        guard chunk.pts.isNumeric, !chunk.pcmData.isEmpty, chunk.frameCount > 0 else { return }
        queue.async { [self] in
            appendAudioOnQueue(chunk, isMic: false)
        }
    }

    public func appendMicAudio(_ chunk: BufferedAudioChunk) {
        guard recordMicrophone, chunk.pts.isNumeric, !chunk.pcmData.isEmpty, chunk.frameCount > 0 else { return }
        queue.async { [self] in
            appendAudioOnQueue(chunk, isMic: true)
        }
    }

    // MARK: - Recording Lifecycle Controls

    public func pause(at hostTime: CMTime) {
        guard hostTime.isNumeric else { return }
        queue.async { [self] in
            guard !clock.isPaused else { return }
            if case .writing = lifecycleState {
                let flushed = mixer.flushUpToPauseBoundary(
                    micGain: micGainProvider(),
                    isMicMuted: micMutedProvider()
                )
                appendMixedAudioFramesOnQueue(flushed, allowBriefWait: true)
            }
            clock.pause(at: hostTime)
        }
    }

    public func resume(at hostTime: CMTime) {
        guard hostTime.isNumeric else { return }
        queue.async { [self] in
            clock.resume(at: hostTime)
        }
    }

    public func currentStats(at hostTime: CMTime) -> RecordingStats {
        queue.sync {
            let hasKeyframe = clock.originPTS != nil
            let elapsed = clock.activeElapsedSeconds(at: hostTime)
            let diskBytes = Self.fileSizeBytes(at: outputURL)
            // Before the first 5-second fragment flushes to disk, fall back to cumulative
            // appended packet bytes so the menu bar readout never stalls at 0 MB.
            let reportedBytes: Int64 = diskBytes > 4_096 ? diskBytes : max(diskBytes, appendedBytesEstimate)
            return RecordingStats(
                elapsedSeconds: elapsed,
                fileBytes: reportedBytes,
                isPaused: clock.isPaused,
                hasWrittenKeyframe: hasKeyframe
            )
        }
    }

    public func finish() async throws -> RecordingFinishResult {
        try await withCheckedThrowingContinuation { continuation in
            queue.async { [self] in
                finishOnQueue(continuation: continuation)
            }
        }
    }

    public func cancel() {
        queue.sync {
            switch lifecycleState {
            case .waitingForKeyframe:
                lifecycleState = .cancelled
                removeOutputFileIfPresent()
            case .writing:
                lifecycleState = .cancelled
                if let activeWriter = writer, activeWriter.status == .writing {
                    activeWriter.cancelWriting()
                }
                clearWriterReferencesOnQueue()
                removeOutputFileIfPresent()
            case .finishing, .finished, .cancelled, .failed:
                break
            }
        }
    }

    // MARK: - Queue-Confined Implementation

    private func appendVideoOnQueue(_ packet: BufferedVideoPacket) {
        switch lifecycleState {
        case .waitingForKeyframe:
            guard !clock.isPaused, packet.isKeyframe else { return }
            do {
                try initializeWriterOnQueue(withFirstKeyframe: packet)
            } catch let error as BackbufferError {
                handleFatalFailureOnQueue(error)
                return
            } catch {
                handleFatalFailureOnQueue(.recordingFailed(error.localizedDescription))
                return
            }
            guard clock.establishOriginIfNeeded(packet.pts) else {
                return
            }
            lifecycleState = .writing

        case .writing:
            guard !clock.isPaused else { return }

        case .finishing, .finished, .cancelled, .failed:
            return
        }

        guard let activeWriter = writer,
              let vInput = videoInput,
              let originPTS = clock.originPTS else {
            return
        }

        if activeWriter.status == .failed {
            let reason = activeWriter.error?.localizedDescription ?? "AVAssetWriter failed while writing video."
            handleFatalFailureOnQueue(.recordingFailed(reason))
            return
        }
        guard activeWriter.status == .writing else { return }

        guard let rebasedPTS = clock.rebasedPTS(for: packet.pts) else { return }
        if lastVideoRebasedPTS.isNumeric && CMTimeCompare(rebasedPTS, lastVideoRebasedPTS) <= 0 {
            return
        }

        guard vInput.isReadyForMoreMediaData else {
            return
        }

        let rebasedSample: CMSampleBuffer
        do {
            rebasedSample = try SampleBufferMuxHelpers.rebaseVideoSampleBuffer(
                packet,
                relativeTo: originPTS,
                subtracting: clock.cumulativePausedDuration
            )
        } catch let error as BackbufferError {
            handleFatalFailureOnQueue(error)
            return
        } catch {
            handleFatalFailureOnQueue(.recordingFailed(error.localizedDescription))
            return
        }

        if vInput.append(rebasedSample) {
            lastVideoRebasedPTS = rebasedPTS
            if packet.duration.isNumeric && CMTimeCompare(packet.duration, .zero) > 0 {
                lastVideoEndRebasedPTS = CMTimeAdd(rebasedPTS, packet.duration)
            } else {
                lastVideoEndRebasedPTS = rebasedPTS
            }
            appendedBytesEstimate += Int64(max(0, packet.byteCount))

            // Advance mixer watermark with video so silent audio tracks remain continuous.
            mixer.advanceWatermark(toRebasedPTS: rebasedPTS)
            drainReadyAudioOnQueue()
        } else {
            let detail = activeWriter.error?.localizedDescription ?? "AVAssetWriter rejected video sample buffer."
            handleFatalFailureOnQueue(.recordingFailed(detail))
        }
    }

    private func appendAudioOnQueue(_ chunk: BufferedAudioChunk, isMic: Bool) {
        guard case .writing = lifecycleState, !clock.isPaused else { return }
        guard let rebasedPTS = clock.rebasedPTS(for: chunk.pts) else { return }

        if isMic {
            mixer.appendMicAudio(chunk, rebasedPTS: rebasedPTS)
        } else {
            mixer.appendSystemAudio(chunk, rebasedPTS: rebasedPTS)
        }
        drainReadyAudioOnQueue()
    }

    private func drainReadyAudioOnQueue() {
        guard case .writing = lifecycleState else { return }
        let frames = mixer.drainReadyFrames(
            micGain: micGainProvider(),
            isMicMuted: micMutedProvider()
        )
        if !frames.isEmpty {
            appendMixedAudioFramesOnQueue(frames, allowBriefWait: false)
        }
    }

    private func appendMixedAudioFramesOnQueue(
        _ frames: [MixedLiveAudioFrame],
        allowBriefWait: Bool
    ) {
        guard !frames.isEmpty else { return }
        switch lifecycleState {
        case .writing, .finishing:
            break
        default:
            return
        }

        guard let activeWriter = writer,
              let mixInput = mixAudioInput,
              let audioFmt = audioFormatDescription else {
            return
        }

        let audioTrackCount = effectiveSeparateStems ? 3 : 1

        for frame in frames {
            if activeWriter.status == .failed {
                let reason = activeWriter.error?.localizedDescription ?? "AVAssetWriter failed while writing audio."
                handleFatalFailureOnQueue(.recordingFailed(reason))
                return
            }
            guard activeWriter.status == .writing else { return }

            if lastAudioRebasedPTS.isNumeric && CMTimeCompare(frame.pts, lastAudioRebasedPTS) <= 0 {
                continue
            }

            let mixAppended = appendAudioPCMOnQueue(
                pcmData: frame.mixPCM,
                frameCount: frame.frameCount,
                pts: frame.pts,
                input: mixInput,
                writer: activeWriter,
                formatDescription: audioFmt,
                allowBriefWait: allowBriefWait
            )
            if case .failed = lifecycleState { return }

            var gameAppended = false
            if let gameInput = gameAudioInput, let sysPCM = frame.systemPCM {
                gameAppended = appendAudioPCMOnQueue(
                    pcmData: sysPCM,
                    frameCount: frame.frameCount,
                    pts: frame.pts,
                    input: gameInput,
                    writer: activeWriter,
                    formatDescription: audioFmt,
                    allowBriefWait: allowBriefWait
                )
                if case .failed = lifecycleState { return }
            }

            var micAppended = false
            if let micInput = micAudioInput, let micPCM = frame.micPCM {
                micAppended = appendAudioPCMOnQueue(
                    pcmData: micPCM,
                    frameCount: frame.frameCount,
                    pts: frame.pts,
                    input: micInput,
                    writer: activeWriter,
                    formatDescription: audioFmt,
                    allowBriefWait: allowBriefWait
                )
                if case .failed = lifecycleState { return }
            }

            if mixAppended || gameAppended || micAppended {
                lastAudioRebasedPTS = frame.pts
                let frameSeconds = Double(frame.frameCount) / LiveAudioTrackMixer.canonicalSampleRate
                let estimatedEncodedBytes = Int64(
                    (frameSeconds * Double(audioBitrateBps) / 8.0) * Double(audioTrackCount)
                )
                appendedBytesEstimate += max(0, estimatedEncodedBytes)
            }
        }
    }

    @discardableResult
    private func appendAudioPCMOnQueue(
        pcmData: Data,
        frameCount: UInt32,
        pts: CMTime,
        input: AVAssetWriterInput,
        writer: AVAssetWriter,
        formatDescription: CMAudioFormatDescription,
        allowBriefWait: Bool
    ) -> Bool {
        guard !pcmData.isEmpty, frameCount > 0 else { return false }

        if !input.isReadyForMoreMediaData {
            guard allowBriefWait else { return false }
            let deadline = Date().addingTimeInterval(0.05)
            while !input.isReadyForMoreMediaData && writer.status == .writing && Date() < deadline {
                Thread.sleep(forTimeInterval: 0.002)
            }
            guard input.isReadyForMoreMediaData, writer.status == .writing else {
                return false
            }
        }

        let sampleBuffer: CMSampleBuffer
        do {
            sampleBuffer = try SampleBufferMuxHelpers.makePCMSampleBuffer(
                pcmData: pcmData,
                frameCount: frameCount,
                pts: pts,
                formatDescription: formatDescription
            )
        } catch let error as BackbufferError {
            handleFatalFailureOnQueue(error)
            return false
        } catch {
            handleFatalFailureOnQueue(.recordingFailed(error.localizedDescription))
            return false
        }

        if input.append(sampleBuffer) {
            return true
        }

        if writer.status == .failed {
            let reason = writer.error?.localizedDescription ?? "AVAssetWriter rejected audio sample buffer."
            handleFatalFailureOnQueue(.recordingFailed(reason))
        }
        return false
    }

    private func initializeWriterOnQueue(withFirstKeyframe packet: BufferedVideoPacket) throws {
        guard let videoFormatDesc = CMSampleBufferGetFormatDescription(packet.sampleBuffer) else {
            throw BackbufferError.recordingFailed("Missing CMVideoFormatDescription on leading keyframe.")
        }

        let fm = FileManager.default
        let parentDir = outputURL.deletingLastPathComponent()
        do {
            try fm.createDirectory(at: parentDir, withIntermediateDirectories: true)
            if fm.fileExists(atPath: outputURL.path) {
                try fm.removeItem(at: outputURL)
            }
        } catch {
            throw BackbufferError.recordingFailed("Failed to prepare recording path: \(error.localizedDescription)")
        }

        let newWriter: AVAssetWriter
        do {
            newWriter = try AVAssetWriter(outputURL: outputURL, fileType: .mp4)
        } catch {
            throw BackbufferError.recordingFailed("Failed to create AVAssetWriter: \(error.localizedDescription)")
        }

        // Crash-safe 5-second fragmented MP4 output (kept directly as fMP4 on Stop — no remux).
        newWriter.movieFragmentInterval = CMTime(seconds: 5, preferredTimescale: 1)

        let vInput = AVAssetWriterInput(
            mediaType: .video,
            outputSettings: nil,
            sourceFormatHint: videoFormatDesc
        )
        vInput.expectsMediaDataInRealTime = true
        guard newWriter.canAdd(vInput) else {
            throw BackbufferError.recordingFailed("AVAssetWriter rejected passthrough video input.")
        }
        newWriter.add(vInput)

        let audioFmt = try SampleBufferMuxHelpers.makeAudioFormatDescription(
            from: AudioPCMTrackMixer.canonicalASBD()
        )

        let mixInput = try makeAudioWriterInput(
            for: newWriter,
            formatDescription: audioFmt,
            isEnabled: true,
            label: "Mix"
        )

        let gameInput: AVAssetWriterInput?
        let micInput: AVAssetWriterInput?
        if effectiveSeparateStems {
            gameInput = try makeAudioWriterInput(
                for: newWriter,
                formatDescription: audioFmt,
                isEnabled: false,
                label: "Game Audio"
            )
            micInput = try makeAudioWriterInput(
                for: newWriter,
                formatDescription: audioFmt,
                isEnabled: false,
                label: "Microphone"
            )
        } else {
            gameInput = nil
            micInput = nil
        }

        guard newWriter.startWriting() else {
            let reason = newWriter.error?.localizedDescription ?? "AVAssetWriter.startWriting returned false."
            removeOutputFileIfPresent()
            throw BackbufferError.recordingFailed(reason)
        }
        newWriter.startSession(atSourceTime: .zero)

        self.writer = newWriter
        self.videoInput = vInput
        self.mixAudioInput = mixInput
        self.gameAudioInput = gameInput
        self.micAudioInput = micInput
        self.audioFormatDescription = audioFmt
    }

    private func makeAudioWriterInput(
        for writer: AVAssetWriter,
        formatDescription: CMAudioFormatDescription,
        isEnabled: Bool,
        label: String
    ) throws -> AVAssetWriterInput {
        let audioSettings: [String: Any] = [
            AVFormatIDKey: kAudioFormatMPEG4AAC,
            AVSampleRateKey: AudioPCMTrackMixer.canonicalSampleRate,
            AVNumberOfChannelsKey: Int(AudioPCMTrackMixer.canonicalChannels),
            AVEncoderBitRateKey: audioBitrateBps
        ]
        let input = AVAssetWriterInput(
            mediaType: .audio,
            outputSettings: audioSettings,
            sourceFormatHint: formatDescription
        )
        input.expectsMediaDataInRealTime = true
        input.marksOutputTrackAsEnabled = isEnabled
        guard writer.canAdd(input) else {
            throw BackbufferError.recordingFailed("AVAssetWriter rejected '\(label)' audio input.")
        }
        writer.add(input)
        return input
    }

    private func finishOnQueue(continuation: CheckedContinuation<RecordingFinishResult, Error>) {
        switch lifecycleState {
        case .waitingForKeyframe:
            lifecycleState = .cancelled
            removeOutputFileIfPresent()
            continuation.resume(returning: .cancelledEmpty)
            return

        case .cancelled:
            removeOutputFileIfPresent()
            continuation.resume(returning: .cancelledEmpty)
            return

        case .finished(let cachedResult):
            continuation.resume(returning: cachedResult)
            return

        case .failed(let error):
            continuation.resume(throwing: error)
            return

        case .finishing:
            continuation.resume(throwing: BackbufferError.recordingFailed("Recording finalization already in progress."))
            return

        case .writing:
            break
        }

        lifecycleState = .finishing

        let tailTargetPTS: CMTime? = lastVideoEndRebasedPTS.isNumeric ? lastVideoEndRebasedPTS : nil
        let tailFrames = mixer.drainAllRemaining(
            upToRebasedPTS: tailTargetPTS,
            micGain: micGainProvider(),
            isMicMuted: micMutedProvider()
        )
        appendMixedAudioFramesOnQueue(tailFrames, allowBriefWait: true)

        if case .failed(let error) = lifecycleState {
            continuation.resume(throwing: error)
            return
        }

        guard let activeWriter = writer else {
            lifecycleState = .cancelled
            removeOutputFileIfPresent()
            continuation.resume(returning: .cancelledEmpty)
            return
        }

        videoInput?.markAsFinished()
        mixAudioInput?.markAsFinished()
        gameAudioInput?.markAsFinished()
        micAudioInput?.markAsFinished()

        if activeWriter.status == .failed {
            let reason = activeWriter.error?.localizedDescription ?? "AVAssetWriter failed prior to finishWriting."
            let error = BackbufferError.recordingFailed(reason)
            lifecycleState = .failed(error)
            clearWriterReferencesOnQueue()
            continuation.resume(throwing: error)
            return
        }

        let destinationURL = outputURL
        let computedDuration: Double
        if lastVideoEndRebasedPTS.isNumeric && lastVideoEndRebasedPTS.seconds.isFinite {
            computedDuration = max(0.0, lastVideoEndRebasedPTS.seconds)
        } else if lastVideoRebasedPTS.isNumeric && lastVideoRebasedPTS.seconds.isFinite {
            computedDuration = max(0.0, lastVideoRebasedPTS.seconds)
        } else {
            computedDuration = 0.0
        }

        activeWriter.finishWriting { [self] in
            queue.async { [self] in
                if activeWriter.status == .completed {
                    let finalBytes = Self.fileSizeBytes(at: destinationURL)
                    let result = RecordingFinishResult.saved(
                        url: destinationURL,
                        durationSeconds: computedDuration,
                        fileBytes: finalBytes
                    )
                    lifecycleState = .finished(result)
                    clearWriterReferencesOnQueue()
                    continuation.resume(returning: result)
                } else {
                    let reason = activeWriter.error?.localizedDescription
                        ?? "AVAssetWriter finished with status \(activeWriter.status.rawValue)."
                    let error = BackbufferError.recordingFailed(reason)
                    lifecycleState = .failed(error)
                    clearWriterReferencesOnQueue()
                    continuation.resume(throwing: error)
                }
            }
        }
    }

    private func handleFatalFailureOnQueue(_ error: BackbufferError) {
        if case .failed = lifecycleState { return }
        lifecycleState = .failed(error)
        if let activeWriter = writer, activeWriter.status == .writing {
            activeWriter.cancelWriting()
        }
        clearWriterReferencesOnQueue()

        if let handler = onFatalWriteError {
            DispatchQueue.global(qos: .userInitiated).async {
                handler(error)
            }
        }
    }

    private func clearWriterReferencesOnQueue() {
        writer = nil
        videoInput = nil
        mixAudioInput = nil
        gameAudioInput = nil
        micAudioInput = nil
        audioFormatDescription = nil
    }

    private func removeOutputFileIfPresent() {
        let fm = FileManager.default
        if fm.fileExists(atPath: outputURL.path) {
            try? fm.removeItem(at: outputURL)
        }
    }

    private static func fileSizeBytes(at url: URL) -> Int64 {
        guard let attrs = try? FileManager.default.attributesOfItem(atPath: url.path),
              let size = (attrs[.size] as? NSNumber)?.int64Value else {
            return 0
        }
        return max(0, size)
    }
}
