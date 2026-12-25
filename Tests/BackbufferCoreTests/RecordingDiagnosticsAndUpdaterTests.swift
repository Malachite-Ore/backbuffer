import BackbufferCore
import Foundation
import XCTest

final class RecordingDiagnosticsAndUpdaterTests: XCTestCase {

    // MARK: - Privacy Filter Diff & Consecutive Miss Confirmation

    func testPrivacyFilterUpdateSuppressedWhenSignatureUnchanged() {
        let sig1 = PrivacyFilterSignature(
            targetID: "display-1",
            privacyMode: .strictAllowlist,
            matchedPIDs: [4201, 4202],
            selfWindowIDs: [101, 102]
        )
        let sigSame = PrivacyFilterSignature(
            targetID: "display-1",
            privacyMode: .strictAllowlist,
            matchedPIDs: [4202, 4201],
            selfWindowIDs: [102, 101]
        )
        let sigNewPID = PrivacyFilterSignature(
            targetID: "display-1",
            privacyMode: .strictAllowlist,
            matchedPIDs: [4201, 4202, 5555],
            selfWindowIDs: [101, 102]
        )

        XCTAssertTrue(RecordingPrivacyPolicy.shouldTriggerPrivacyFilterUpdate(previous: nil, current: sig1))
        XCTAssertFalse(RecordingPrivacyPolicy.shouldTriggerPrivacyFilterUpdate(previous: sig1, current: sigSame))
        XCTAssertTrue(RecordingPrivacyPolicy.shouldTriggerPrivacyFilterUpdate(previous: sig1, current: sigNewPID))
    }

    func testPrivacyLossTrackerRequiresTwoConsecutiveMissesAndResetsOnRecovery() {
        var tracker = RecordingPrivacyLossTracker(requiredConsecutiveMisses: 2)

        // Single transient miss (e.g. background helper churn / Space transition) must NOT stop recording.
        XCTAssertFalse(tracker.recordAllowedMissing())
        XCTAssertEqual(tracker.consecutiveMisses, 1)

        // Allowed app reappears on recheck -> resets cleanly.
        tracker.recordAllowedPresent()
        XCTAssertEqual(tracker.consecutiveMisses, 0)

        // Two consecutive misses confirm allowed app truly closed -> stop recording.
        XCTAssertFalse(tracker.recordAllowedMissing())
        XCTAssertTrue(tracker.recordAllowedMissing())
        XCTAssertEqual(tracker.consecutiveMisses, 2)
    }

    // MARK: - Low Disk Guard Tracker

    func testLowDiskGuardRequiresTwoConsecutiveReadingsAndIgnoresNilOrZeroGlitch() {
        var guardTracker = LowDiskGuardTracker(
            minimumFreeBytes: 500_000_000,
            requiredConsecutiveLowReadings: 2
        )

        XCTAssertFalse(guardTracker.recordSample(availableBytes: nil))
        XCTAssertFalse(guardTracker.recordSample(availableBytes: 0))
        XCTAssertFalse(guardTracker.recordSample(availableBytes: 400_000_000))
        XCTAssertEqual(guardTracker.consecutiveLowReadings, 1)

        // Recovery resets counter.
        XCTAssertFalse(guardTracker.recordSample(availableBytes: 2_000_000_000))
        XCTAssertEqual(guardTracker.consecutiveLowReadings, 0)

        // Sustained low disk across 2 polls triggers stop.
        XCTAssertFalse(guardTracker.recordSample(availableBytes: 300_000_000))
        XCTAssertTrue(guardTracker.recordSample(availableBytes: 250_000_000))
    }

    // MARK: - RecordingEventLog Rotation & Persistence

    func testRecordingEventLogAppendsAndRotatesAtMaxLines() throws {
        let tempDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("backbuffer-eventlog-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let logURL = tempDir.appendingPathComponent("recording-events.log")
        let log = RecordingEventLog(logFileURL: logURL, maxLines: 25)

        for index in 1...35 {
            log.append(
                event: "test_event",
                detail: "entry-\(index)",
                filename: "Recording_\(index).mp4"
            )
        }

        let recent = log.recentLines(limit: 50)
        XCTAssertEqual(recent.count, 25)
        XCTAssertTrue(recent.first?.contains("entry-11") == true)
        XCTAssertTrue(recent.last?.contains("entry-35") == true)
        XCTAssertTrue(recent.last?.contains("file=Recording_35.mp4") == true)
    }

    // MARK: - Semantic Version & Silent Patch vs Major Update Policy

    func testSemanticVersionParsingAndComparison() {
        let v130 = SemanticVersion(parsing: "v1.3.0")
        let v131 = SemanticVersion(parsing: "1.3.1")
        let v140 = SemanticVersion(parsing: "v1.4.0")
        let v200 = SemanticVersion(parsing: "v2.0.0")

        XCTAssertNotNil(v130)
        XCTAssertNotNil(v131)
        XCTAssertNotNil(v140)
        XCTAssertNotNil(v200)

        XCTAssertTrue(v130! < v131!)
        XCTAssertTrue(v131! < v140!)
        XCTAssertTrue(v140! < v200!)

        // Windows tags and prereleases must be rejected for macOS stable auto-updates.
        XCTAssertNil(SemanticVersion(parsing: "win-v0.1.0-beta.4"))
        XCTAssertNil(SemanticVersion(parsing: "v1.3.2-beta.1"))
        XCTAssertNil(SemanticVersion(parsing: "not-a-version"))
    }

    func testClassifyUpdateDistinguishesPatchFromFeatureAndMajor() {
        let current = SemanticVersion(major: 1, minor: 3, patch: 0)

        XCTAssertEqual(
            AppUpdatePolicy.classifyUpdate(current: current, latest: SemanticVersion(major: 1, minor: 3, patch: 0)),
            .upToDate
        )
        XCTAssertEqual(
            AppUpdatePolicy.classifyUpdate(current: current, latest: SemanticVersion(major: 1, minor: 2, patch: 9)),
            .upToDate
        )
        XCTAssertEqual(
            AppUpdatePolicy.classifyUpdate(current: current, latest: SemanticVersion(major: 1, minor: 3, patch: 1)),
            .patchUpdate
        )
        XCTAssertEqual(
            AppUpdatePolicy.classifyUpdate(current: current, latest: SemanticVersion(major: 1, minor: 4, patch: 0)),
            .featureOrMajorUpdate
        )
        XCTAssertEqual(
            AppUpdatePolicy.classifyUpdate(current: current, latest: SemanticVersion(major: 2, minor: 0, patch: 0)),
            .featureOrMajorUpdate
        )
    }

    func testSelectMacOSReleaseIgnoresWindowsPrereleasesAndDrafts() {
        let json = """
        [
          {
            "tag_name": "win-v0.1.0-beta.4",
            "draft": false,
            "prerelease": true,
            "html_url": "https://github.com/Malachite-Ore/backbuffer/releases/tag/win-v0.1.0-beta.4",
            "body": "Windows beta",
            "assets": [
              {
                "name": "Backbuffer-Windows-x64.exe",
                "browser_download_url": "https://github.com/Malachite-Ore/backbuffer/releases/download/win-v0.1.0-beta.4/Backbuffer-Windows-x64.exe"
              }
            ]
          },
          {
            "tag_name": "v1.4.0",
            "draft": true,
            "prerelease": false,
            "html_url": "https://github.com/Malachite-Ore/backbuffer/releases/tag/v1.4.0",
            "body": "Draft feature",
            "assets": [
              {
                "name": "Backbuffer-Universal.dmg",
                "browser_download_url": "https://github.com/Malachite-Ore/backbuffer/releases/download/v1.4.0/Backbuffer-Universal.dmg"
              }
            ]
          },
          {
            "tag_name": "v1.3.1",
            "draft": false,
            "prerelease": false,
            "html_url": "https://github.com/Malachite-Ore/backbuffer/releases/tag/v1.3.1",
            "body": "Stability patch",
            "assets": [
              {
                "name": "Backbuffer-Universal.dmg",
                "browser_download_url": "https://github.com/Malachite-Ore/backbuffer/releases/download/v1.3.1/Backbuffer-Universal.dmg"
              }
            ]
          },
          {
            "tag_name": "v1.3.0",
            "draft": false,
            "prerelease": false,
            "html_url": "https://github.com/Malachite-Ore/backbuffer/releases/tag/v1.3.0",
            "body": "Previous release",
            "assets": [
              {
                "name": "Backbuffer-Universal.dmg",
                "browser_download_url": "https://github.com/Malachite-Ore/backbuffer/releases/download/v1.3.0/Backbuffer-Universal.dmg"
              }
            ]
          }
        ]
        """

        let candidate = AppUpdatePolicy.selectMacOSRelease(
            fromJSON: Data(json.utf8),
            currentVersionString: "1.3.0"
        )
        XCTAssertNotNil(candidate)
        XCTAssertEqual(candidate?.tagName, "v1.3.1")
        XCTAssertEqual(candidate?.kind, .patchUpdate)
        XCTAssertEqual(
            candidate?.dmgDownloadURL.absoluteString,
            "https://github.com/Malachite-Ore/backbuffer/releases/download/v1.3.1/Backbuffer-Universal.dmg"
        )

        // When already on 1.3.1, returns nil (up to date).
        XCTAssertNil(
            AppUpdatePolicy.selectMacOSRelease(
                fromJSON: Data(json.utf8),
                currentVersionString: "1.3.1"
            )
        )
    }

    func testShouldAutoInstallSilentlyEnforcesAllSafetyGuards() {
        let patchCandidate = GitHubReleaseCandidate(
            tagName: "v1.3.2",
            version: SemanticVersion(major: 1, minor: 3, patch: 2),
            dmgDownloadURL: URL(string: "https://example.com/Backbuffer-Universal.dmg")!,
            releasePageURL: URL(string: "https://example.com/release")!,
            releaseNotes: "Fix",
            kind: .patchUpdate
        )
        let featureCandidate = GitHubReleaseCandidate(
            tagName: "v1.4.0",
            version: SemanticVersion(major: 1, minor: 4, patch: 0),
            dmgDownloadURL: URL(string: "https://example.com/Backbuffer-Universal.dmg")!,
            releasePageURL: URL(string: "https://example.com/release")!,
            releaseNotes: "Big feature",
            kind: .featureOrMajorUpdate
        )

        // Happy path: patch + toggle ON + idle + clean install + not yet attempted -> silent install!
        XCTAssertTrue(
            AppUpdatePolicy.shouldAutoInstallSilently(
                candidate: patchCandidate,
                autoInstallPatchUpdates: true,
                isRecordingOrSaving: false,
                installIssue: .none,
                lastAttemptedAutoUpdateVersion: nil
            )
        )

        // Feature/major release must NEVER auto-install silently even when toggle is ON.
        XCTAssertFalse(
            AppUpdatePolicy.shouldAutoInstallSilently(
                candidate: featureCandidate,
                autoInstallPatchUpdates: true,
                isRecordingOrSaving: false,
                installIssue: .none,
                lastAttemptedAutoUpdateVersion: nil
            )
        )

        // Toggle OFF -> never auto-installs.
        XCTAssertFalse(
            AppUpdatePolicy.shouldAutoInstallSilently(
                candidate: patchCandidate,
                autoInstallPatchUpdates: false,
                isRecordingOrSaving: false,
                installIssue: .none,
                lastAttemptedAutoUpdateVersion: nil
            )
        )

        // Recording or saving active -> never interrupts!
        XCTAssertFalse(
            AppUpdatePolicy.shouldAutoInstallSilently(
                candidate: patchCandidate,
                autoInstallPatchUpdates: true,
                isRecordingOrSaving: true,
                installIssue: .none,
                lastAttemptedAutoUpdateVersion: nil
            )
        )

        // Running from DMG -> must not auto-install.
        XCTAssertFalse(
            AppUpdatePolicy.shouldAutoInstallSilently(
                candidate: patchCandidate,
                autoInstallPatchUpdates: true,
                isRecordingOrSaving: false,
                installIssue: .runningFromDiskImage(bundlePath: "/Volumes/Backbuffer/Backbuffer.app"),
                lastAttemptedAutoUpdateVersion: nil
            )
        )

        // Anti-loop guard: already attempted this exact version -> do not auto-install again.
        XCTAssertFalse(
            AppUpdatePolicy.shouldAutoInstallSilently(
                candidate: patchCandidate,
                autoInstallPatchUpdates: true,
                isRecordingOrSaving: false,
                installIssue: .none,
                lastAttemptedAutoUpdateVersion: "1.3.2"
            )
        )
    }

    func testLegacySettingsJSONDefaultsAutoInstallPatchUpdatesToTrue() throws {
        let legacyJSON = """
        {
          "fps": 60,
          "resolutionCap": "p1080",
          "quality": "balanced",
          "codec": "hevc",
          "bufferDuration": 30,
          "shareCap": 20,
          "captureMode": "record"
        }
        """
        let decoded = try JSONDecoder().decode(CaptureSettings.self, from: Data(legacyJSON.utf8))
        XCTAssertTrue(decoded.autoInstallPatchUpdates)
        XCTAssertEqual(decoded.captureMode, .record)
    }

    func testSettingsStorePersistsAutoStopEventAndAttemptedUpdateVersion() {
        let suiteName = "io.malachiteore.backbuffer.test.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suiteName)!
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let store = SettingsStore(userDefaults: defaults)
        XCTAssertNil(store.lastAttemptedAutoUpdateVersion())
        XCTAssertNil(store.lastAutoStopEvent())

        store.setLastAttemptedAutoUpdateVersion("1.3.2")
        XCTAssertEqual(store.lastAttemptedAutoUpdateVersion(), "1.3.2")

        let event = RecordingStopEvent(
            reasonCode: "privacy_lock_closed",
            userMessage: "Recording auto-stopped & saved — no Allowed App stayed open",
            savedFilename: "Recording_2026-12-25.mp4",
            wasAutomatic: true
        )
        store.setLastAutoStopEvent(event)
        XCTAssertEqual(store.lastAutoStopEvent(), event)

        store.setLastAutoStopEvent(nil)
        XCTAssertNil(store.lastAutoStopEvent())
    }
}
