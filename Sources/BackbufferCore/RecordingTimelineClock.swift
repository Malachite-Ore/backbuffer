import CoreMedia
import Foundation

/// Pure value-type state machine managing monotonic PTS rebasing across arbitrary
/// Pause/Resume cycles and `SCStream` reconnects during continuous recording.
public struct RecordingTimelineClock: Sendable {
    public private(set) var originPTS: CMTime?
    public private(set) var cumulativePausedDuration: CMTime
    private var pauseStartedAt: CMTime?
    private var lastResumeHostTime: CMTime?

    public var isPaused: Bool {
        pauseStartedAt != nil
    }

    public init() {
        self.originPTS = nil
        self.cumulativePausedDuration = .zero
        self.pauseStartedAt = nil
        self.lastResumeHostTime = nil
    }

    /// Anchors the timeline origin on the first video keyframe.
    /// Returns `true` if `originPTS` was newly established; `false` if already set, paused, or non-numeric.
    @discardableResult
    public mutating func establishOriginIfNeeded(_ pts: CMTime) -> Bool {
        guard originPTS == nil, !isPaused, pts.isNumeric else {
            return false
        }
        originPTS = pts
        return true
    }

    /// Freezes the recording timeline at `hostTime`. Repeated calls while already paused are no-ops.
    public mutating func pause(at hostTime: CMTime) {
        guard pauseStartedAt == nil, hostTime.isNumeric else { return }
        pauseStartedAt = hostTime
    }

    /// Resumes the recording timeline at `hostTime`, accumulating the paused interval into
    /// `cumulativePausedDuration` (only once an origin has been established).
    public mutating func resume(at hostTime: CMTime) {
        guard let pauseStart = pauseStartedAt else { return }
        pauseStartedAt = nil

        guard originPTS != nil, hostTime.isNumeric, pauseStart.isNumeric else {
            return
        }

        let delta = CMTimeSubtract(hostTime, pauseStart)
        if delta.isNumeric && CMTimeCompare(delta, .zero) > 0 {
            cumulativePausedDuration = CMTimeAdd(cumulativePausedDuration, delta)
        }
        lastResumeHostTime = hostTime
    }

    /// Maps an incoming host-clock PTS into the continuous zero-based recording timeline.
    /// Returns `nil` while paused, before `originPTS` is set, for timestamps before `originPTS`,
    /// or for stale timestamps captured prior to the latest resume boundary.
    public func rebasedPTS(for hostPTS: CMTime) -> CMTime? {
        guard !isPaused, let origin = originPTS, hostPTS.isNumeric else {
            return nil
        }

        if let minHost = lastResumeHostTime, CMTimeCompare(hostPTS, minHost) < 0 {
            return nil
        }

        let offset = CMTimeAdd(origin, cumulativePausedDuration)
        let shifted = CMTimeSubtract(hostPTS, offset)
        guard shifted.isNumeric, CMTimeCompare(shifted, .zero) >= 0 else {
            return nil
        }
        return shifted
    }

    /// Returns active (non-paused) elapsed recording seconds at `hostTime`.
    /// Remains cleanly frozen at the pause timestamp while paused.
    public func activeElapsedSeconds(at hostTime: CMTime) -> Double {
        guard let origin = originPTS, hostTime.isNumeric else {
            return 0.0
        }

        let effectiveEnd = pauseStartedAt ?? hostTime
        let offset = CMTimeAdd(origin, cumulativePausedDuration)
        let elapsed = CMTimeSubtract(effectiveEnd, offset)
        guard elapsed.isNumeric else { return 0.0 }
        let seconds = elapsed.seconds
        return seconds.isFinite ? max(0.0, seconds) : 0.0
    }
}
