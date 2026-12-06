import CoreAudio
import CoreMedia
import Foundation

/// Shared CoreMedia video sample rebasing and LPCM `CMSampleBuffer` construction helpers
/// reused by both `ClipMuxer` (Instant Replay) and `StreamingRecordingWriter` (Continuous Recording).
public enum SampleBufferMuxHelpers {
    public static func rebaseVideoSampleBuffer(
        _ packet: BufferedVideoPacket,
        relativeTo originPTS: CMTime,
        subtracting pausedDuration: CMTime = .zero
    ) throws -> CMSampleBuffer {
        let offsetPTS: CMTime
        if pausedDuration.isNumeric && CMTimeCompare(pausedDuration, .zero) != 0 {
            offsetPTS = CMTimeAdd(originPTS, pausedDuration)
        } else {
            offsetPTS = originPTS
        }

        let source = packet.sampleBuffer
        var timingCount: CMItemCount = 0
        let countStatus = CMSampleBufferGetSampleTimingInfoArray(
            source,
            entryCount: 0,
            arrayToFill: nil,
            entriesNeededOut: &timingCount
        )
        guard countStatus == noErr else {
            throw BackbufferError.muxerFailed("CMSampleBufferGetSampleTimingInfoArray count failed (OSStatus \(countStatus)).")
        }

        var timings: [CMSampleTimingInfo]
        if timingCount > 0 {
            timings = Array(
                repeating: CMSampleTimingInfo(duration: .invalid, presentationTimeStamp: .invalid, decodeTimeStamp: .invalid),
                count: Int(timingCount)
            )
            let fillStatus = timings.withUnsafeMutableBufferPointer { ptr -> OSStatus in
                guard let base = ptr.baseAddress else { return kCMSampleBufferError_AllocationFailed }
                return CMSampleBufferGetSampleTimingInfoArray(
                    source,
                    entryCount: timingCount,
                    arrayToFill: base,
                    entriesNeededOut: &timingCount
                )
            }
            guard fillStatus == noErr else {
                throw BackbufferError.muxerFailed("CMSampleBufferGetSampleTimingInfoArray fill failed (OSStatus \(fillStatus)).")
            }

            for index in timings.indices {
                let sourcePTS = timings[index].presentationTimeStamp.isNumeric
                    ? timings[index].presentationTimeStamp
                    : packet.pts
                let shiftedPTS = CMTimeSubtract(sourcePTS, offsetPTS)
                timings[index].presentationTimeStamp = CMTimeCompare(shiftedPTS, .zero) >= 0 ? shiftedPTS : .zero
                timings[index].decodeTimeStamp = .invalid
                if (!timings[index].duration.isNumeric || CMTimeCompare(timings[index].duration, .zero) <= 0),
                   packet.duration.isNumeric,
                   CMTimeCompare(packet.duration, .zero) > 0 {
                    timings[index].duration = packet.duration
                }
            }
        } else {
            let shiftedPTS = CMTimeSubtract(packet.pts, offsetPTS)
            let clampedPTS = CMTimeCompare(shiftedPTS, .zero) >= 0 ? shiftedPTS : .zero
            timings = [
                CMSampleTimingInfo(
                    duration: packet.duration,
                    presentationTimeStamp: clampedPTS,
                    decodeTimeStamp: .invalid
                )
            ]
        }

        var copiedOut: CMSampleBuffer?
        let copyStatus = timings.withUnsafeBufferPointer { ptr -> OSStatus in
            CMSampleBufferCreateCopyWithNewTiming(
                allocator: kCFAllocatorDefault,
                sampleBuffer: source,
                sampleTimingEntryCount: timings.count,
                sampleTimingArray: ptr.baseAddress,
                sampleBufferOut: &copiedOut
            )
        }
        guard copyStatus == noErr, let copied = copiedOut else {
            throw BackbufferError.muxerFailed("CMSampleBufferCreateCopyWithNewTiming failed (OSStatus \(copyStatus)).")
        }
        return copied
    }

    public static func makeAudioFormatDescription(
        from asbd: AudioStreamBasicDescription
    ) throws -> CMAudioFormatDescription {
        var mutableASBD = asbd
        var formatDescOut: CMAudioFormatDescription?
        let status = CMAudioFormatDescriptionCreate(
            allocator: kCFAllocatorDefault,
            asbd: &mutableASBD,
            layoutSize: 0,
            layout: nil,
            magicCookieSize: 0,
            magicCookie: nil,
            extensions: nil,
            formatDescriptionOut: &formatDescOut
        )
        guard status == noErr, let formatDesc = formatDescOut else {
            throw BackbufferError.muxerFailed("CMAudioFormatDescriptionCreate failed (OSStatus \(status)).")
        }
        return formatDesc
    }

    public static func makePCMSampleBuffer(
        pcmData: Data,
        frameCount: UInt32,
        pts: CMTime,
        formatDescription: CMAudioFormatDescription
    ) throws -> CMSampleBuffer {
        let byteCount = pcmData.count
        guard byteCount > 0, frameCount > 0 else {
            throw BackbufferError.muxerFailed("Cannot create PCM sample buffer from empty audio payload.")
        }

        var blockBufferOut: CMBlockBuffer?
        let allocStatus = CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault,
            memoryBlock: nil,
            blockLength: byteCount,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil,
            offsetToData: 0,
            dataLength: byteCount,
            flags: kCMBlockBufferAssureMemoryNowFlag,
            blockBufferOut: &blockBufferOut
        )
        guard allocStatus == kCMBlockBufferNoErr, let blockBuffer = blockBufferOut else {
            throw BackbufferError.muxerFailed("CMBlockBufferCreateWithMemoryBlock failed (OSStatus \(allocStatus)).")
        }

        let copyStatus = pcmData.withUnsafeBytes { rawBuffer -> OSStatus in
            guard let baseAddress = rawBuffer.baseAddress else {
                return kCMBlockBufferBadLengthParameterErr
            }
            return CMBlockBufferReplaceDataBytes(
                with: baseAddress,
                blockBuffer: blockBuffer,
                offsetIntoDestination: 0,
                dataLength: byteCount
            )
        }
        guard copyStatus == kCMBlockBufferNoErr else {
            throw BackbufferError.muxerFailed("CMBlockBufferReplaceDataBytes failed (OSStatus \(copyStatus)).")
        }

        var sampleBufferOut: CMSampleBuffer?
        let sampleStatus = CMAudioSampleBufferCreateReadyWithPacketDescriptions(
            allocator: kCFAllocatorDefault,
            dataBuffer: blockBuffer,
            formatDescription: formatDescription,
            sampleCount: CMItemCount(frameCount),
            presentationTimeStamp: pts,
            packetDescriptions: nil,
            sampleBufferOut: &sampleBufferOut
        )
        guard sampleStatus == noErr, let sampleBuffer = sampleBufferOut else {
            throw BackbufferError.muxerFailed("CMAudioSampleBufferCreateReadyWithPacketDescriptions failed (OSStatus \(sampleStatus)).")
        }
        return sampleBuffer
    }
}
