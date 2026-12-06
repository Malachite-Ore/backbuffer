import Foundation

/// Common media packet destination shared by Instant Replay (`ReplayRingBuffer`)
/// and Continuous Recording (`StreamingRecordingWriter`).
public protocol CaptureSink: AnyObject, Sendable {
    func appendVideo(_ packet: BufferedVideoPacket)
    func appendSystemAudio(_ chunk: BufferedAudioChunk)
    func appendMicAudio(_ chunk: BufferedAudioChunk)
}
