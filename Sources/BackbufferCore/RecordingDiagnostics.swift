import Foundation

/// Persisted summary of why a recording ended (especially useful when a recording
/// stops automatically while the user is fullscreen in-game and misses a transient toast).
public struct RecordingStopEvent: Codable, Equatable, Hashable, Sendable {
    public let timestamp: Date
    public let reasonCode: String
    public let userMessage: String
    public let savedFilename: String?
    public let wasAutomatic: Bool

    public init(
        timestamp: Date = Date(),
        reasonCode: String,
        userMessage: String,
        savedFilename: String? = nil,
        wasAutomatic: Bool
    ) {
        self.timestamp = timestamp
        self.reasonCode = reasonCode
        self.userMessage = userMessage
        self.savedFilename = savedFilename
        self.wasAutomatic = wasAutomatic
    }
}

/// Snapshot of the resolved `SCContentFilter` membership used to suppress redundant
/// `SCStream.updateContentFilter` calls when background apps launch/quit without
/// affecting the allowed/blocked set or Backbuffer's own excluded windows.
public struct PrivacyFilterSignature: Equatable, Hashable, Sendable {
    public let targetID: String
    public let privacyMode: AppPrivacyMode
    public let matchedPIDs: Set<Int32>
    public let selfWindowIDs: Set<UInt32>

    public init(
        targetID: String,
        privacyMode: AppPrivacyMode,
        matchedPIDs: Set<Int32>,
        selfWindowIDs: Set<UInt32>
    ) {
        self.targetID = targetID
        self.privacyMode = privacyMode
        self.matchedPIDs = matchedPIDs
        self.selfWindowIDs = selfWindowIDs
    }
}

/// Pure, testable stability guards for active recordings under Privacy Lock and APFS disk checks.
public enum RecordingPrivacyPolicy {
    /// Returns `true` only when the content filter actually changed compared to the last applied filter.
    public static func shouldTriggerPrivacyFilterUpdate(
        previous: PrivacyFilterSignature?,
        current: PrivacyFilterSignature
    ) -> Bool {
        guard let previous else { return true }
        return previous != current
    }
}

/// Requires consecutive `.awaiting` confirmations before terminating an active recording on
/// Privacy Lock, preventing a single transient `SCShareableContent` miss during a Space switch
/// or helper-process churn from prematurely stopping a take.
public struct RecordingPrivacyLossTracker: Equatable, Sendable {
    public let requiredConsecutiveMisses: Int
    public private(set) var consecutiveMisses: Int = 0

    public init(requiredConsecutiveMisses: Int = 2) {
        self.requiredConsecutiveMisses = max(1, requiredConsecutiveMisses)
    }

    /// Records a `.ready` observation and clears any pending miss count.
    public mutating func recordAllowedPresent() {
        consecutiveMisses = 0
    }

    /// Records an `.awaiting` observation. Returns `true` only once the confirmation threshold is reached.
    @discardableResult
    public mutating func recordAllowedMissing() -> Bool {
        consecutiveMisses += 1
        return consecutiveMisses >= requiredConsecutiveMisses
    }

    public mutating func reset() {
        consecutiveMisses = 0
    }
}

/// Requires consecutive `< minimumBytes` disk-space readings before triggering an automatic
/// low-disk stop, preventing single transient APFS/volume query glitches from killing a recording.
public struct LowDiskGuardTracker: Equatable, Sendable {
    public let minimumFreeBytes: Int64
    public let requiredConsecutiveLowReadings: Int
    public private(set) var consecutiveLowReadings: Int = 0

    public init(
        minimumFreeBytes: Int64 = ClipLibraryStore.minimumRecordingFreeSpaceBytes,
        requiredConsecutiveLowReadings: Int = 2
    ) {
        self.minimumFreeBytes = max(1, minimumFreeBytes)
        self.requiredConsecutiveLowReadings = max(1, requiredConsecutiveLowReadings)
    }

    /// Evaluates a polled free-space reading. `nil` or `<= 0` readings are ignored as query failures
    /// unless confirmed; returns `true` when low disk space is confirmed and recording should stop.
    @discardableResult
    public mutating func recordSample(availableBytes: Int64?) -> Bool {
        guard let availableBytes, availableBytes > 0 else {
            return false
        }
        if availableBytes < minimumFreeBytes {
            consecutiveLowReadings += 1
            return consecutiveLowReadings >= requiredConsecutiveLowReadings
        }
        consecutiveLowReadings = 0
        return false
    }

    public mutating func reset() {
        consecutiveLowReadings = 0
    }
}

/// Lightweight rotating local diagnostic log (`~/Library/Application Support/Backbuffer/recording-events.log`)
/// capturing every recording start, stop reason, reconnect, and privacy-filter event.
public final class RecordingEventLog: @unchecked Sendable {
    public static let shared = RecordingEventLog()

    public let logFileURL: URL
    public let maxLines: Int
    private let lock = NSLock()

    public init(logFileURL: URL? = nil, maxLines: Int = 250) {
        self.maxLines = max(20, maxLines)
        if let logFileURL {
            self.logFileURL = logFileURL
        } else {
            let appSupport = FileManager.default.urls(
                for: .applicationSupportDirectory,
                in: .userDomainMask
            ).first ?? FileManager.default.homeDirectoryForCurrentUser
                .appendingPathComponent("Library", isDirectory: true)
                .appendingPathComponent("Application Support", isDirectory: true)
            self.logFileURL = appSupport
                .appendingPathComponent("Backbuffer", isDirectory: true)
                .appendingPathComponent("recording-events.log", isDirectory: false)
        }
    }

    public func append(
        event: String,
        detail: String,
        filename: String? = nil,
        timestamp: Date = Date()
    ) {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        let stamp = formatter.string(from: timestamp)
        let cleanDetail = detail
            .replacingOccurrences(of: "\r", with: " ")
            .replacingOccurrences(of: "\n", with: " ")
        let filePart = filename.map { " | file=\($0)" } ?? ""
        let line = "\(stamp) | \(event)\(filePart) | \(cleanDetail)"

        lock.lock()
        defer { lock.unlock() }

        let fm = FileManager.default
        let dir = logFileURL.deletingLastPathComponent()
        try? fm.createDirectory(at: dir, withIntermediateDirectories: true)

        var lines: [String] = []
        if let existing = try? String(contentsOf: logFileURL, encoding: .utf8), !existing.isEmpty {
            lines = existing
                .split(whereSeparator: \.isNewline)
                .map(String.init)
        }
        lines.append(line)
        if lines.count > maxLines {
            lines.removeFirst(lines.count - maxLines)
        }

        let payload = lines.joined(separator: "\n") + "\n"
        try? payload.write(to: logFileURL, atomically: true, encoding: .utf8)
    }

    public func recentLines(limit: Int = 50) -> [String] {
        guard limit > 0 else { return [] }
        lock.lock()
        defer { lock.unlock() }

        guard let existing = try? String(contentsOf: logFileURL, encoding: .utf8), !existing.isEmpty else {
            return []
        }
        let all = existing
            .split(whereSeparator: \.isNewline)
            .map(String.init)
        if all.count <= limit {
            return all
        }
        return Array(all.suffix(limit))
    }
}
