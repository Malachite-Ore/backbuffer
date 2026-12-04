import Foundation

public enum StreamStopDisposition: Equatable, Sendable {
    case permissionDenied
    case userStoppedKeepBuffer
    case autoReconnect
}

/// Pure, platform-agnostic recovery policy for macOS ScreenCaptureKit stream interruptions
/// and CoreAudio output route changes.
public enum StreamRecoveryPolicy {
    public static let scStreamErrorDomain = "com.apple.ScreenCaptureKit.SCStreamErrorDomain"
    public static let scStreamErrorUserStoppedCode = -3817
    public static let retryDelaysSeconds: [Double] = [0.35, 0.75, 1.5, 3.0, 5.0]
    public static let maxAutoReconnectAttempts: Int = retryDelaysSeconds.count

    public static func classifyStop(
        domain: String,
        code: Int,
        localizedDescription: String
    ) -> StreamStopDisposition {
        if ScreenCaptureDiagnostics.isScreenCapturePermissionError(
            domain: domain,
            code: code,
            localizedDescription: localizedDescription
        ) {
            return .permissionDenied
        }

        if domain == scStreamErrorDomain && code == scStreamErrorUserStoppedCode {
            return .userStoppedKeepBuffer
        }

        return .autoReconnect
    }

    public static func retryDelay(forAttempt attempt: Int) -> Double? {
        guard attempt >= 1, attempt <= retryDelaysSeconds.count else {
            return nil
        }
        return retryDelaysSeconds[attempt - 1]
    }

    /// Returns true only when the default output device ID or nominal sample rate genuinely changed.
    /// Buffer frame size jitter alone is ignored so CoreAudio fluctuations mid-game never churn SCStream.
    public static func requiresAudioRouteRefresh(
        previousDeviceID: UInt32,
        previousSampleRate: Double,
        currentDeviceID: UInt32,
        currentSampleRate: Double
    ) -> Bool {
        guard currentDeviceID != 0 else { return false }
        if previousDeviceID != currentDeviceID {
            return true
        }
        return abs(previousSampleRate - currentSampleRate) > 0.5
    }
}
