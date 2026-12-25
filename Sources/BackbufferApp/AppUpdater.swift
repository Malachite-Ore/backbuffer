import AppKit
import BackbufferCore
import Foundation
import OSLog

enum AppUpdateState: Equatable, Sendable {
    case idle
    case checking
    case upToDate(checkedVersion: String)
    case available(GitHubReleaseCandidate)
    case downloading(version: String)
    case installing(version: String)
    case readyAfterRecording(GitHubReleaseCandidate)
    case failed(String)

    var availableCandidate: GitHubReleaseCandidate? {
        switch self {
        case .available(let candidate), .readyAfterRecording(let candidate):
            return candidate
        default:
            return nil
        }
    }

    var isBusy: Bool {
        switch self {
        case .checking, .downloading, .installing:
            return true
        default:
            return false
        }
    }
}

@MainActor
final class AppUpdater: ObservableObject {
    @Published private(set) var state: AppUpdateState = .idle
    @Published private(set) var lastCheckedAt: Date?

    private static let logger = Logger(subsystem: "io.malachiteore.backbuffer", category: "Updater")

    var currentVersionString: String {
        if let short = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String,
           !short.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return short.trimmingCharacters(in: .whitespacesAndNewlines)
        }
        return "1.3.1"
    }

    func setPreviewState(_ previewState: AppUpdateState) {
        state = previewState
    }

    func checkForUpdates(
        settings: CaptureSettings,
        settingsStore: SettingsStore,
        permissionManager: ScreenCapturePermissionManager,
        isRecordingOrSaving: Bool,
        installIssue: AppInstallLocationIssue,
        userInitiated: Bool
    ) async {
        guard !state.isBusy else { return }

        state = .checking
        let currentVersion = currentVersionString

        var request = URLRequest(url: AppUpdatePolicy.releasesEndpointURL)
        request.timeoutInterval = 15
        request.cachePolicy = .reloadIgnoringLocalCacheData
        request.setValue("application/vnd.github+json", forHTTPHeaderField: "Accept")
        request.setValue("Backbuffer-macOS/\(currentVersion)", forHTTPHeaderField: "User-Agent")

        let data: Data
        let response: URLResponse
        do {
            (data, response) = try await URLSession.shared.data(for: request)
        } catch {
            lastCheckedAt = Date()
            if userInitiated {
                state = .failed("Could not reach GitHub Releases: \(error.localizedDescription)")
            } else {
                state = .idle
            }
            Self.logger.warning("Update check failed: \(error.localizedDescription, privacy: .public)")
            return
        }

        if let http = response as? HTTPURLResponse, !(200...299).contains(http.statusCode) {
            lastCheckedAt = Date()
            if userInitiated {
                state = .failed("GitHub Releases returned HTTP \(http.statusCode).")
            } else {
                state = .idle
            }
            return
        }

        lastCheckedAt = Date()

        guard let candidate = AppUpdatePolicy.selectMacOSRelease(
            fromJSON: data,
            currentVersionString: currentVersion
        ) else {
            state = .upToDate(checkedVersion: currentVersion)
            return
        }

        Self.logger.info("Update found: \(candidate.tagName, privacy: .public) (kind=\(String(describing: candidate.kind), privacy: .public))")

        let shouldAutoInstall = AppUpdatePolicy.shouldAutoInstallSilently(
            candidate: candidate,
            autoInstallPatchUpdates: settings.autoInstallPatchUpdates,
            isRecordingOrSaving: isRecordingOrSaving,
            installIssue: installIssue,
            lastAttemptedAutoUpdateVersion: settingsStore.lastAttemptedAutoUpdateVersion()
        )

        if shouldAutoInstall && !userInitiated {
            settingsStore.setLastAttemptedAutoUpdateVersion(candidate.version.versionString)
            RecordingEventLog.shared.append(
                event: "auto_update_patch_start",
                detail: "current=\(currentVersion) target=\(candidate.tagName)"
            )
            await installUpdate(
                candidate,
                settingsStore: settingsStore,
                permissionManager: permissionManager,
                isRecordingOrSaving: isRecordingOrSaving,
                installIssue: installIssue
            )
            return
        }

        if candidate.kind == .patchUpdate
            && settings.autoInstallPatchUpdates
            && isRecordingOrSaving
            && installIssue == .none {
            state = .readyAfterRecording(candidate)
            return
        }

        state = .available(candidate)
    }

    func installDeferredPatchIfReady(
        settings: CaptureSettings,
        settingsStore: SettingsStore,
        permissionManager: ScreenCapturePermissionManager,
        isRecordingOrSaving: Bool,
        installIssue: AppInstallLocationIssue
    ) async {
        guard case .readyAfterRecording(let candidate) = state else { return }
        guard AppUpdatePolicy.shouldAutoInstallSilently(
            candidate: candidate,
            autoInstallPatchUpdates: settings.autoInstallPatchUpdates,
            isRecordingOrSaving: isRecordingOrSaving,
            installIssue: installIssue,
            lastAttemptedAutoUpdateVersion: settingsStore.lastAttemptedAutoUpdateVersion()
        ) else {
            return
        }

        settingsStore.setLastAttemptedAutoUpdateVersion(candidate.version.versionString)
        await installUpdate(
            candidate,
            settingsStore: settingsStore,
            permissionManager: permissionManager,
            isRecordingOrSaving: isRecordingOrSaving,
            installIssue: installIssue
        )
    }

    func installUpdate(
        _ candidate: GitHubReleaseCandidate,
        settingsStore: SettingsStore,
        permissionManager: ScreenCapturePermissionManager,
        isRecordingOrSaving: Bool,
        installIssue: AppInstallLocationIssue
    ) async {
        guard !isRecordingOrSaving else {
            state = .readyAfterRecording(candidate)
            return
        }

        guard Bundle.main.bundleURL.pathExtension == "app" else {
            state = .failed("In-app updates require running the packaged Backbuffer.app bundle.")
            return
        }

        if installIssue.requiresMoveToApplications {
            state = .failed("Move Backbuffer into /Applications first before running in-app updates.")
            return
        }

        state = .downloading(version: candidate.tagName)
        settingsStore.setLastAttemptedAutoUpdateVersion(candidate.version.versionString)

        var downloadRequest = URLRequest(url: candidate.dmgDownloadURL)
        downloadRequest.timeoutInterval = 120
        downloadRequest.setValue("Backbuffer-macOS/\(currentVersionString)", forHTTPHeaderField: "User-Agent")

        let tempRoot = FileManager.default.temporaryDirectory
            .appendingPathComponent("backbuffer-update-\(UUID().uuidString)", isDirectory: true)
        let localDMGURL = tempRoot.appendingPathComponent(AppUpdatePolicy.expectedDMGAssetName)

        do {
            try FileManager.default.createDirectory(at: tempRoot, withIntermediateDirectories: true)
            let (downloadedTempURL, response) = try await URLSession.shared.download(for: downloadRequest)
            if let http = response as? HTTPURLResponse, !(200...299).contains(http.statusCode) {
                throw BackbufferError.libraryIOFailed("Update download returned HTTP \(http.statusCode).")
            }
            if FileManager.default.fileExists(atPath: localDMGURL.path) {
                try FileManager.default.removeItem(at: localDMGURL)
            }
            try FileManager.default.moveItem(at: downloadedTempURL, to: localDMGURL)

            let fileSize = ((try? FileManager.default.attributesOfItem(atPath: localDMGURL.path))?[.size] as? NSNumber)?.int64Value ?? 0
            guard fileSize >= 500_000 else {
                throw BackbufferError.libraryIOFailed("Downloaded update DMG appears incomplete (\(fileSize) bytes).")
            }
        } catch {
            try? FileManager.default.removeItem(at: tempRoot)
            state = .failed("Download failed: \(error.localizedDescription)")
            Self.logger.error("Update download failed: \(error.localizedDescription, privacy: .public)")
            return
        }

        state = .installing(version: candidate.tagName)

        let targetInstallURL = URL(fileURLWithPath: ScreenCaptureDiagnostics.applicationsBundlePath)
        let expectedVersion = candidate.version.versionString

        do {
            try await Task.detached(priority: .userInitiated) {
                defer {
                    try? FileManager.default.removeItem(at: tempRoot)
                }
                try Self.mountVerifyAndReplaceApp(
                    dmgURL: localDMGURL,
                    destinationAppURL: targetInstallURL,
                    expectedVersion: expectedVersion
                )
            }.value

            RecordingEventLog.shared.append(
                event: "app_update_installed",
                detail: "target=\(candidate.tagName) path=\(targetInstallURL.path)"
            )
            permissionManager.relaunchApplication(at: targetInstallURL)
        } catch {
            try? FileManager.default.removeItem(at: tempRoot)
            state = .failed("Install failed: \(error.localizedDescription)")
            Self.logger.error("Update install failed: \(error.localizedDescription, privacy: .public)")
        }
    }

    // MARK: - Atomic DMG Mount, Verify & Swap (Off Main Thread)

    private nonisolated static func mountVerifyAndReplaceApp(
        dmgURL: URL,
        destinationAppURL: URL,
        expectedVersion: String
    ) throws {
        let attachResult = runProcess(
            executablePath: "/usr/bin/hdiutil",
            arguments: ["attach", "-nobrowse", "-readonly", "-plist", dmgURL.path]
        )
        guard attachResult.status == 0 else {
            throw BackbufferError.libraryIOFailed(
                "Could not mount update DMG: \(attachResult.stderr.isEmpty ? "hdiutil status \(attachResult.status)" : attachResult.stderr)"
            )
        }

        guard let mountPointPath = extractMountPoint(fromPlistData: attachResult.stdoutData) else {
            throw BackbufferError.libraryIOFailed("Mounted update DMG did not expose a readable volume path.")
        }

        defer {
            _ = runProcess(
                executablePath: "/usr/bin/hdiutil",
                arguments: ["detach", "-force", mountPointPath]
            )
        }

        let mountURL = URL(fileURLWithPath: mountPointPath, isDirectory: true)
        let mountedAppURL = mountURL.appendingPathComponent("Backbuffer.app", isDirectory: true)
        let fm = FileManager.default
        guard fm.fileExists(atPath: mountedAppURL.path) else {
            throw BackbufferError.libraryIOFailed("Update DMG did not contain Backbuffer.app.")
        }

        // Verify bundle identity and version before touching /Applications/Backbuffer.app.
        let infoPlistURL = mountedAppURL
            .appendingPathComponent("Contents", isDirectory: true)
            .appendingPathComponent("Info.plist", isDirectory: false)
        guard let plistData = try? Data(contentsOf: infoPlistURL),
              let plistObj = try? PropertyListSerialization.propertyList(from: plistData, options: [], format: nil) as? [String: Any],
              let bundleID = plistObj["CFBundleIdentifier"] as? String,
              bundleID == ScreenCaptureDiagnostics.bundleIdentifier else {
            throw BackbufferError.libraryIOFailed("Downloaded app bundle failed Backbuffer identity verification.")
        }

        if let downloadedVersion = plistObj["CFBundleShortVersionString"] as? String,
           let parsedDownloaded = SemanticVersion(parsing: downloadedVersion),
           let parsedExpected = SemanticVersion(parsing: expectedVersion),
           parsedDownloaded < parsedExpected {
            throw BackbufferError.libraryIOFailed("Downloaded DMG version (\(downloadedVersion)) did not match expected \(expectedVersion).")
        }

        let applicationsDir = destinationAppURL.deletingLastPathComponent()
        let stagingAppURL = applicationsDir.appendingPathComponent(".Backbuffer-update-staging.app", isDirectory: true)
        let backupAppURL = applicationsDir.appendingPathComponent(".Backbuffer-update-backup.app", isDirectory: true)

        if fm.fileExists(atPath: stagingAppURL.path) {
            try? fm.removeItem(at: stagingAppURL)
        }
        if fm.fileExists(atPath: backupAppURL.path) {
            try? fm.removeItem(at: backupAppURL)
        }

        let dittoResult = runProcess(
            executablePath: "/usr/bin/ditto",
            arguments: [mountedAppURL.path, stagingAppURL.path]
        )
        guard dittoResult.status == 0 else {
            try? fm.removeItem(at: stagingAppURL)
            throw BackbufferError.libraryIOFailed(
                "Failed to copy update to /Applications: \(dittoResult.stderr.isEmpty ? "ditto status \(dittoResult.status)" : dittoResult.stderr)"
            )
        }

        _ = runProcess(
            executablePath: "/usr/bin/xattr",
            arguments: ["-cr", stagingAppURL.path]
        )

        // Atomic swap with rollback protection: recordings in ~/Movies/Backbuffer/ and settings are never touched.
        let hadExistingBundle = fm.fileExists(atPath: destinationAppURL.path)
        do {
            if hadExistingBundle {
                try fm.moveItem(at: destinationAppURL, to: backupAppURL)
            }
            try fm.moveItem(at: stagingAppURL, to: destinationAppURL)
            if fm.fileExists(atPath: backupAppURL.path) {
                try? fm.removeItem(at: backupAppURL)
            }
        } catch {
            if hadExistingBundle && !fm.fileExists(atPath: destinationAppURL.path) && fm.fileExists(atPath: backupAppURL.path) {
                try? fm.moveItem(at: backupAppURL, to: destinationAppURL)
            }
            try? fm.removeItem(at: stagingAppURL)
            throw BackbufferError.libraryIOFailed("Failed to swap /Applications/Backbuffer.app: \(error.localizedDescription)")
        }
    }

    private nonisolated static func extractMountPoint(fromPlistData data: Data) -> String? {
        guard let plist = try? PropertyListSerialization.propertyList(from: data, options: [], format: nil) as? [String: Any],
              let entities = plist["system-entities"] as? [[String: Any]] else {
            return nil
        }
        for entity in entities {
            if let mountPoint = entity["mount-point"] as? String, !mountPoint.isEmpty {
                return mountPoint
            }
        }
        return nil
    }

    private nonisolated static func runProcess(
        executablePath: String,
        arguments: [String]
    ) -> (status: Int32, stdoutData: Data, stderr: String) {
        let process = Process()
        let outPipe = Pipe()
        let errPipe = Pipe()
        process.executableURL = URL(fileURLWithPath: executablePath)
        process.arguments = arguments
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = outPipe
        process.standardError = errPipe

        do {
            try process.run()
            let stdoutData = (try? outPipe.fileHandleForReading.readToEnd()) ?? Data()
            let stderrData = (try? errPipe.fileHandleForReading.readToEnd()) ?? Data()
            process.waitUntilExit()
            let stderrText = String(data: stderrData, encoding: .utf8)?
                .trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            return (process.terminationStatus, stdoutData, stderrText)
        } catch {
            return (-1, Data(), error.localizedDescription)
        }
    }
}
