import CoreAudio
import CoreMedia
import Foundation

/// A synchronized, canonical 48 kHz stereo 16-bit signed integer LPCM chunk produced by `LiveAudioTrackMixer`.
public struct MixedLiveAudioFrame: Sendable {
    public let pts: CMTime
    public let mixPCM: Data
    public let systemPCM: Data?
    public let micPCM: Data?
    public let frameCount: UInt32

    public init(
        pts: CMTime,
        mixPCM: Data,
        systemPCM: Data?,
        micPCM: Data?,
        frameCount: UInt32
    ) {
        self.pts = pts
        self.mixPCM = mixPCM
        self.systemPCM = systemPCM
        self.micPCM = micPCM
        self.frameCount = frameCount
    }
}

/// Bounded-memory real-time 48 kHz stereo Int16 audio mixer for continuous recording.
/// Holds a rolling jitter window (default 100 ms = 4,800 frames) so out-of-phase system and
/// microphone streams align cleanly before emission, snaps minor <= 8-frame HAL drift, applies
/// live microphone gain/mute to Track 0 ("Mix"), and optionally emits isolated NLE stems.
public final class LiveAudioTrackMixer: @unchecked Sendable {
    public static let canonicalSampleRate: Double = AudioPCMTrackMixer.canonicalSampleRate
    public static let canonicalChannels: UInt32 = AudioPCMTrackMixer.canonicalChannels
    public static let chunkFrameLength: Int = 960 // 20 ms at 48 kHz
    private static let driftToleranceFrames: Int64 = 8 // <= 0.167 ms at 48 kHz

    public let includeSeparateStems: Bool
    public let jitterWindowFrames: Int

    private let lock = NSLock()
    private var systemStream = StreamBlockBuffer()
    private var micStream = StreamBlockBuffer()
    private var emittedFrameCursor: Int64 = 0
    private var watermarkFrame: Int64 = 0

    private var maxLookaheadFrames: Int64 {
        Int64(max(jitterWindowFrames * 10, 48_000 * 5))
    }

    public init(includeSeparateStems: Bool, jitterWindowFrames: Int = 4_800) {
        self.includeSeparateStems = includeSeparateStems
        self.jitterWindowFrames = max(0, jitterWindowFrames)
    }

    public func appendSystemAudio(_ chunk: BufferedAudioChunk, rebasedPTS: CMTime) {
        guard rebasedPTS.isNumeric, !chunk.pcmData.isEmpty, chunk.frameCount > 0 else { return }
        guard let stereoSamples = Self.canonicalizeToStereoInt1648k(chunk), !stereoSamples.isEmpty else { return }

        lock.withLock {
            appendLocked(samples: stereoSamples, rebasedPTS: rebasedPTS, into: &systemStream)
        }
    }

    public func appendMicAudio(_ chunk: BufferedAudioChunk, rebasedPTS: CMTime) {
        guard rebasedPTS.isNumeric, !chunk.pcmData.isEmpty, chunk.frameCount > 0 else { return }
        guard let stereoSamples = Self.canonicalizeToStereoInt1648k(chunk), !stereoSamples.isEmpty else { return }

        lock.withLock {
            appendLocked(samples: stereoSamples, rebasedPTS: rebasedPTS, into: &micStream)
        }
    }

    public func advanceWatermark(toRebasedPTS pts: CMTime) {
        guard pts.isNumeric else { return }
        let seconds = pts.seconds
        guard seconds.isFinite, seconds >= 0 else { return }

        let targetFrame = Int64((seconds * Self.canonicalSampleRate).rounded())
        lock.withLock {
            let clampedTarget = min(targetFrame, emittedFrameCursor + maxLookaheadFrames)
            if clampedTarget > watermarkFrame {
                watermarkFrame = clampedTarget
            }
        }
    }

    public func drainReadyFrames(micGain: Double, isMicMuted: Bool) -> [MixedLiveAudioFrame] {
        lock.withLock {
            let safeUpperBound = watermarkFrame - Int64(jitterWindowFrames)
            guard safeUpperBound - emittedFrameCursor >= Int64(Self.chunkFrameLength) else {
                return []
            }
            return emitChunksLocked(
                upToFrame: safeUpperBound,
                allowPartialTrailingChunk: false,
                micGain: micGain,
                isMicMuted: isMicMuted
            )
        }
    }

    public func drainAllRemaining(
        upToRebasedPTS pts: CMTime?,
        micGain: Double,
        isMicMuted: Bool
    ) -> [MixedLiveAudioFrame] {
        lock.withLock {
            if let pts, pts.isNumeric {
                let seconds = pts.seconds
                if seconds.isFinite, seconds > 0 {
                    let targetFrame = Int64((seconds * Self.canonicalSampleRate).rounded(.up))
                    let clampedTarget = min(targetFrame, emittedFrameCursor + maxLookaheadFrames)
                    if clampedTarget > watermarkFrame {
                        watermarkFrame = clampedTarget
                    }
                }
            }
            return emitChunksLocked(
                upToFrame: watermarkFrame,
                allowPartialTrailingChunk: true,
                micGain: micGain,
                isMicMuted: isMicMuted
            )
        }
    }

    public func flushUpToPauseBoundary(micGain: Double, isMicMuted: Bool) -> [MixedLiveAudioFrame] {
        lock.withLock {
            let frames = emitChunksLocked(
                upToFrame: watermarkFrame,
                allowPartialTrailingChunk: true,
                micGain: micGain,
                isMicMuted: isMicMuted
            )
            systemStream.alignAfterPauseBoundary(to: emittedFrameCursor)
            micStream.alignAfterPauseBoundary(to: emittedFrameCursor)
            return frames
        }
    }

    // MARK: - Internal Mixing (Caller holds lock)

    private func appendLocked(
        samples: [Int16],
        rebasedPTS: CMTime,
        into stream: inout StreamBlockBuffer
    ) {
        let frameCount = samples.count / 2
        guard frameCount > 0 else { return }

        let offsetSeconds = rebasedPTS.seconds
        guard offsetSeconds.isFinite else { return }

        let rawStartFrame = Int64((offsetSeconds * Self.canonicalSampleRate).rounded())
        let startFrame: Int64
        if let expected = stream.nextContiguousFrame,
           abs(rawStartFrame - expected) <= Self.driftToleranceFrames {
            startFrame = expected
        } else {
            startFrame = rawStartFrame
        }

        let endFrame = startFrame + Int64(frameCount)
        stream.nextContiguousFrame = endFrame

        let maxAllowedEnd = emittedFrameCursor + maxLookaheadFrames
        if endFrame > watermarkFrame {
            watermarkFrame = min(endFrame, maxAllowedEnd)
        }

        stream.write(
            samples: samples,
            startFrame: startFrame,
            minFrame: emittedFrameCursor,
            maxFrame: maxAllowedEnd
        )
    }

    private func emitChunksLocked(
        upToFrame targetFrame: Int64,
        allowPartialTrailingChunk: Bool,
        micGain: Double,
        isMicMuted: Bool
    ) -> [MixedLiveAudioFrame] {
        guard targetFrame > emittedFrameCursor else { return [] }

        let clampedGain = micGain.isFinite ? min(2.0, max(0.0, micGain)) : 1.0
        let effectiveGain = isMicMuted ? 0.0 : clampedGain
        let timescale = CMTimeScale(Self.canonicalSampleRate)

        var output: [MixedLiveAudioFrame] = []
        let remainingTotal = Int(targetFrame - emittedFrameCursor)
        output.reserveCapacity((remainingTotal + Self.chunkFrameLength - 1) / Self.chunkFrameLength)

        while emittedFrameCursor < targetFrame {
            let available = Int(targetFrame - emittedFrameCursor)
            let framesToEmit: Int
            if available >= Self.chunkFrameLength {
                framesToEmit = Self.chunkFrameLength
            } else if allowPartialTrailingChunk && available > 0 {
                framesToEmit = available
            } else {
                break
            }

            let sysSamples = systemStream.readAndEvict(from: emittedFrameCursor, frameCount: framesToEmit)
            let micSamples = micStream.readAndEvict(from: emittedFrameCursor, frameCount: framesToEmit)
            let sampleCount = framesToEmit * 2

            var mixSamples = [Int16](repeating: 0, count: sampleCount)
            for idx in 0..<sampleCount {
                let mixed = Double(sysSamples[idx]) + Double(micSamples[idx]) * effectiveGain
                mixSamples[idx] = AudioSampleExtractor.clampToInt16(mixed)
            }

            let mixData = Self.encodeInt16LittleEndianData(mixSamples)
            let sysData: Data?
            let micData: Data?
            if includeSeparateStems {
                sysData = Self.encodeInt16LittleEndianData(sysSamples)
                if isMicMuted {
                    micData = Data(count: sampleCount * MemoryLayout<Int16>.size)
                } else {
                    micData = Self.encodeInt16LittleEndianData(micSamples)
                }
            } else {
                sysData = nil
                micData = nil
            }

            let pts = CMTime(value: CMTimeValue(emittedFrameCursor), timescale: timescale)
            output.append(
                MixedLiveAudioFrame(
                    pts: pts,
                    mixPCM: mixData,
                    systemPCM: sysData,
                    micPCM: micData,
                    frameCount: UInt32(framesToEmit)
                )
            )
            emittedFrameCursor += Int64(framesToEmit)
        }

        return output
    }

    // MARK: - Canonicalization & Encoding Helpers

    private static func canonicalizeToStereoInt1648k(_ chunk: BufferedAudioChunk) -> [Int16]? {
        if isCanonical48kStereoInt16(chunk.asbd) {
            let frames = min(Int(chunk.frameCount), chunk.pcmData.count / 4)
            guard frames > 0 else { return nil }
            return decodeLittleEndianInt16(from: chunk.pcmData, sampleCount: frames * 2)
        }

        guard let normalized = AudioPCMTrackMixer.canonicalizeChunk(chunk, targetSampleRate: canonicalSampleRate) else {
            return nil
        }
        let frames = min(Int(normalized.frameCount), normalized.pcmData.count / 4)
        guard frames > 0 else { return nil }
        return decodeLittleEndianInt16(from: normalized.pcmData, sampleCount: frames * 2)
    }

    private static func isCanonical48kStereoInt16(_ asbd: AudioStreamBasicDescription) -> Bool {
        let flags = asbd.mFormatFlags
        let isSignedInt = (flags & kAudioFormatFlagIsSignedInteger) != 0
        let isPacked = (flags & kAudioFormatFlagIsPacked) != 0
        let isFloat = (flags & kAudioFormatFlagIsFloat) != 0
        let isBigEndian = (flags & kAudioFormatFlagIsBigEndian) != 0
        let isNonInterleaved = (flags & kAudioFormatFlagIsNonInterleaved) != 0
        return asbd.mFormatID == kAudioFormatLinearPCM &&
            isSignedInt &&
            isPacked &&
            !isFloat &&
            !isBigEndian &&
            !isNonInterleaved &&
            asbd.mChannelsPerFrame == 2 &&
            asbd.mBitsPerChannel == 16 &&
            asbd.mBytesPerFrame == 4 &&
            asbd.mSampleRate.isFinite &&
            abs(asbd.mSampleRate - canonicalSampleRate) <= 1.0
    }

    private static func decodeLittleEndianInt16(from data: Data, sampleCount: Int) -> [Int16] {
        var result = [Int16](repeating: 0, count: sampleCount)
        data.withUnsafeBytes { raw in
            let maxSamples = min(sampleCount, raw.count / MemoryLayout<Int16>.stride)
            for idx in 0..<maxSamples {
                result[idx] = Int16(littleEndian: raw.loadUnaligned(fromByteOffset: idx * 2, as: Int16.self))
            }
        }
        return result
    }

    private static func encodeInt16LittleEndianData(_ samples: [Int16]) -> Data {
        samples.withUnsafeBufferPointer { buffer in
            Data(buffer: buffer)
        }
    }

    // MARK: - Block-Keyed Sparse Ring Buffer

    private struct StreamBlockBuffer {
        static let blockFrames: Int64 = Int64(LiveAudioTrackMixer.chunkFrameLength)
        static let blockSamples: Int = LiveAudioTrackMixer.chunkFrameLength * 2

        private var blocks: [Int64: [Int16]] = [:]
        var nextContiguousFrame: Int64?

        mutating func write(
            samples: [Int16],
            startFrame: Int64,
            minFrame: Int64,
            maxFrame: Int64
        ) {
            let frameCount = Int64(samples.count / 2)
            let endFrame = startFrame + frameCount
            let effectiveStart = max(startFrame, minFrame)
            let effectiveEnd = min(endFrame, maxFrame)
            guard effectiveEnd > effectiveStart else { return }

            var srcFrame = Int(effectiveStart - startFrame)
            var dstFrame = effectiveStart

            while dstFrame < effectiveEnd {
                let blockIdx = dstFrame / Self.blockFrames
                let offsetInBlock = Int(dstFrame % Self.blockFrames)
                let copyFrames = min(Int(effectiveEnd - dstFrame), Int(Self.blockFrames) - offsetInBlock)

                var block = blocks.removeValue(forKey: blockIdx) ?? [Int16](repeating: 0, count: Self.blockSamples)
                let srcSampleStart = srcFrame * 2
                let dstSampleStart = offsetInBlock * 2
                let copySamples = copyFrames * 2
                for i in 0..<copySamples {
                    block[dstSampleStart + i] = samples[srcSampleStart + i]
                }
                blocks[blockIdx] = block

                srcFrame += copyFrames
                dstFrame += Int64(copyFrames)
            }
        }

        mutating func readAndEvict(from startFrame: Int64, frameCount: Int) -> [Int16] {
            var output = [Int16](repeating: 0, count: frameCount * 2)
            let endFrame = startFrame + Int64(frameCount)
            var curFrame = startFrame
            var dstFrameOffset = 0

            while curFrame < endFrame {
                let blockIdx = curFrame / Self.blockFrames
                let offsetInBlock = Int(curFrame % Self.blockFrames)
                let copyFrames = min(Int(endFrame - curFrame), Int(Self.blockFrames) - offsetInBlock)

                if let block = blocks[blockIdx] {
                    let srcSampleStart = offsetInBlock * 2
                    let dstSampleStart = dstFrameOffset * 2
                    let copySamples = copyFrames * 2
                    for i in 0..<copySamples {
                        output[dstSampleStart + i] = block[srcSampleStart + i]
                    }
                }

                curFrame += Int64(copyFrames)
                dstFrameOffset += copyFrames

                if curFrame >= (blockIdx + 1) * Self.blockFrames {
                    blocks.removeValue(forKey: blockIdx)
                }
            }

            if blocks.count > 64 {
                let minLiveBlock = endFrame / Self.blockFrames
                let staleKeys = blocks.keys.filter { $0 < minLiveBlock }
                for key in staleKeys {
                    blocks.removeValue(forKey: key)
                }
            }

            return output
        }

        mutating func alignAfterPauseBoundary(to cursor: Int64) {
            if nextContiguousFrame != nil {
                nextContiguousFrame = cursor
            }
            let minLiveBlock = cursor / Self.blockFrames
            let staleKeys = blocks.keys.filter { $0 < minLiveBlock }
            for key in staleKeys {
                blocks.removeValue(forKey: key)
            }
        }
    }
}
