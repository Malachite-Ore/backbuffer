import AppKit
import AVFoundation
import BackbufferCore
import Combine
import Foundation
import SwiftUI
import UniformTypeIdentifiers

struct CaptureTargetOption: Identifiable, Hashable {
    let id: String
    let title: String
    let subtitle: String
    let isDisplay: Bool
    let systemImageName: String
    let target: CaptureTarget?

    init(target: CaptureTarget) {
        self.id = target.id
        self.title = target.title
        self.subtitle = target.subtitle
        self.isDisplay = target.isDisplay
        self.systemImageName = target.systemImageName
        self.target = target
    }

    init(id: String, title: String, subtitle: String, isDisplay: Bool) {
        self.id = id
        self.title = title
        self.subtitle = subtitle
        self.isDisplay = isDisplay
        self.systemImageName = isDisplay ? "display" : "macwindow"
        self.target = nil
    }
}

struct ToastBanner: Equatable {
    enum Tone {
        case success
        case info
        case warning
        case error
    }

    let id: UUID
    let tone: Tone
    let message: String

    init(tone: Tone, message: String) {
        self.id = UUID()
        self.tone = tone
        self.message = message
    }
}

private final class ViewModelCleanupBag: @unchecked Sendable {
    let player: AVPlayer
    var playerEndObserver: NSObjectProtocol?
    var didBecomeActiveObserver: NSObjectProtocol?
    var timeObserverToken: Any?
    var toastDismissTask: Task<Void, Never>?

    init(player: AVPlayer) {
        self.player = player
    }

    deinit {
        toastDismissTask?.cancel()
        if let observer = playerEndObserver {
            NotificationCenter.default.removeObserver(observer)
        }
        if let activeObserver = didBecomeActiveObserver {
            NotificationCenter.default.removeObserver(activeObserver)
        }
        if let token = timeObserverToken {
            player.removeTimeObserver(token)
        }
    }
}

enum SettingsTab: String, CaseIterable, Identifiable {
    case privacy
    case shortcutsAndMic
    case videoAndStorage

    var id: String { rawValue }

    var title: String {
        switch self {
        case .privacy: return "Allowed Apps"
        case .shortcutsAndMic: return "Shortcuts & Mic"
        case .videoAndStorage: return "Video & Storage"
        }
    }

    var systemImageName: String {
        switch self {
        case .privacy: return "lock.shield.fill"
        case .shortcutsAndMic: return "keyboard"
        case .videoAndStorage: return "slider.horizontal.3"
        }
    }
}

enum AppListFilter: String, CaseIterable, Identifiable {
    case all
    case allowed
    case running

    var id: String { rawValue }

    var title: String {
        switch self {
        case .all: return "All"
        case .allowed: return "Allowed"
        case .running: return "Open Now"
        }
    }
}

enum LibraryKindFilter: String, CaseIterable, Identifiable {
    case all
    case clips
    case recordings

    var id: String { rawValue }

    var title: String {
        switch self {
        case .all: return "All"
        case .clips: return "Clips"
        case .recordings: return "Recordings"
        }
    }
}

@MainActor
final class AppViewModel: ObservableObject {
    @Published var settings: CaptureSettings
    @Published private(set) var estimate: CaptureSizeEstimate
    @Published private(set) var clips: [ClipPairRecord] = []
    @Published var selectedClipID: String?
    @Published var trimRange: TrimRange = TrimRange(startSeconds: 0, endSeconds: 30)
    @Published var playheadSeconds: Double = 0
    @Published var isPlaying: Bool = false

    @Published private(set) var thumbnailsByClipID: [String: NSImage] = [:]
    @Published private(set) var filmstripByClipID: [String: [NSImage]] = [:]
    @Published private(set) var compressingClipIDs: Set<String> = []
    @Published private(set) var isExportingTrim: Bool = false
    @Published private(set) var isLoadingLibrary: Bool = false
    @Published var toast: ToastBanner?
    @Published var persistentAutoStopBanner: RecordingStopEvent?

    @Published private(set) var targetOptions: [CaptureTargetOption] = []
    @Published var selectedTargetID: String?
    @Published var previewCaptureStateOverride: CaptureState?
    @Published var previewCaptureSummaryOverride: String?
    @Published var previewInstallIssueOverride: AppInstallLocationIssue? = nil
    @Published var previewBundleReplacedOverride: Bool? = nil
    @Published var previewAvailableDiskBytesOverride: Int64? = nil
    @Published var librarySearchText: String = ""
    @Published var libraryKindFilter: LibraryKindFilter = .all

    // v1.1.0 Studio Console, Privacy & Microphone state
    @Published var selectedSettingsTab: SettingsTab = .privacy
    @Published var appSearchQuery: String = ""
    @Published var appListFilter: AppListFilter = .all
    @Published var includeHelperApps: Bool = false
    @Published private(set) var discoveredApps: [RunningAppCandidate] = []

    let captureCoordinator: CaptureCoordinator
    let hotKeyManager: HotKeyManager
    let player: AVPlayer
    let saveSoundStore = SaveSoundStore()
    let saveCuePlayer = SaveCuePlayer()
    let appUpdater = AppUpdater()
    var onRequestOpenSettingsWindow: (() -> Void)?

    private let settingsStore: SettingsStore
    private let hadPriorSettingsAtLaunch: Bool
    private var libraryStore: ClipLibraryStore?
    private let launchServicesEnabled: Bool
    private var coordinatorCancellable: AnyCancellable?
    private var microphoneCancellable: AnyCancellable?
    private var updaterCancellable: AnyCancellable?
    private let cleanupBag: ViewModelCleanupBag
    private var hasBootstrapped = false
    private var lastActiveRecheckUptime: TimeInterval = 0

    init(
        settingsStore: SettingsStore = SettingsStore(),
        launchServices: Bool = true
    ) {
        self.settingsStore = settingsStore
        self.hadPriorSettingsAtLaunch = settingsStore.hasPersistedSettings
        self.launchServicesEnabled = launchServices
        let loadedSettings = settingsStore.load()
        self.settings = loadedSettings
        self.estimate = SettingsStore.estimate(for: loadedSettings)
        self.captureCoordinator = CaptureCoordinator()
        self.hotKeyManager = HotKeyManager.shared
        let avPlayer = AVPlayer()
        self.player = avPlayer
        self.cleanupBag = ViewModelCleanupBag(player: avPlayer)

        if launchServices {
            self.libraryStore = try? ClipLibraryStore(settings: loadedSettings)
            self.persistentAutoStopBanner = settingsStore.lastAutoStopEvent()
            self.coordinatorCancellable = captureCoordinator.objectWillChange.sink { [weak self] _ in
                self?.objectWillChange.send()
            }
            self.microphoneCancellable = captureCoordinator.microphoneEngine.objectWillChange.sink { [weak self] _ in
                self?.objectWillChange.send()
            }
            self.updaterCancellable = appUpdater.objectWillChange.sink { [weak self] _ in
                self?.objectWillChange.send()
            }
            self.cleanupBag.didBecomeActiveObserver = NotificationCenter.default.addObserver(
                forName: NSApplication.didBecomeActiveNotification,
                object: nil,
                queue: .main
            ) { [weak self] _ in
                Task { @MainActor [weak self] in
                    await self?.handleApplicationDidBecomeActive()
                }
            }
            setupPlayerObservers()
            captureCoordinator.onRecordingAutoFinalized = { [weak self] savedURL, stopEvent in
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.persistentAutoStopBanner = stopEvent
                    self.settingsStore.setLastAutoStopEvent(stopEvent)
                    if let savedURL {
                        _ = self.saveCuePlayer.playRecordStop(settings: self.settings)
                        self.showToast(.warning, stopEvent.userMessage)
                        await self.reloadClips(selectingMasterURL: savedURL)
                    } else {
                        _ = self.saveCuePlayer.playBlockedOrEmptyCue(settings: self.settings)
                        self.showToast(.warning, stopEvent.userMessage)
                        await self.reloadClips()
                    }
                    await self.installDeferredPatchUpdateIfReady()
                }
            }
            hotKeyManager.setHandler(for: .saveClip) { [weak self] in
                Task { @MainActor [weak self] in
                    await self?.saveClipNow()
                }
            }
            hotKeyManager.setHandler(for: .togglePause) { [weak self] in
                Task { @MainActor [weak self] in
                    await self?.toggleRecordingPause()
                }
            }
            hotKeyManager.setHandler(for: .toggleRecord) { [weak self] in
                Task { @MainActor [weak self] in
                    await self?.handleToggleRecordHotKey()
                }
            }
        }
    }

    // MARK: - Computed Properties

    var effectiveCaptureState: CaptureState {
        previewCaptureStateOverride ?? captureCoordinator.state
    }

    var effectiveCaptureSummary: String {
        previewCaptureSummaryOverride ?? captureCoordinator.activeCaptureSummary
    }

    var effectiveInstallIssue: AppInstallLocationIssue {
        previewInstallIssueOverride ?? captureCoordinator.installLocationIssue
    }

    var effectiveBundleReplacedOnDisk: Bool {
        previewBundleReplacedOverride ?? captureCoordinator.bundleReplacedOnDisk
    }

    var filteredApps: [RunningAppCandidate] {
        AppPrivacyCatalog.filterApps(
            discoveredApps,
            searchQuery: appSearchQuery,
            onlyAllowed: appListFilter == .allowed,
            onlyRunning: appListFilter == .running,
            settings: settings
        )
    }

    var allowedAppCount: Int {
        switch settings.privacyMode {
        case .strictAllowlist:
            return settings.allowedAppBundleIDs.count
        case .allowAllExceptBlocked:
            return discoveredApps.filter { isCandidateAllowed($0) }.count
        }
    }

    var openAllowedAppCount: Int {
        discoveredApps.filter { $0.isRunning && isCandidateAllowed($0) }.count
    }

    func isCandidateAllowed(_ candidate: RunningAppCandidate) -> Bool {
        settings.isApplicationAllowed(
            bundleIdentifier: candidate.bundleIdentifier,
            applicationName: candidate.displayName
        )
    }

    var availableMicDevices: [MicrophoneDeviceOption] {
        captureCoordinator.microphoneEngine.availableDevices
    }

    var micInputLevel: Double {
        captureCoordinator.microphoneEngine.inputLevel
    }

    var micPermissionState: MicrophonePermissionState {
        captureCoordinator.microphoneEngine.permissionState
    }

    var micErrorMessage: String? {
        captureCoordinator.microphoneEngine.lastErrorMessage
    }

    var isMicSuspectedSilentTCCLock: Bool {
        captureCoordinator.microphoneEngine.suspectedSilentTCCLock
    }

    var isPrivacyLocked: Bool {
        if case .awaitingAllowedApps = effectiveCaptureState {
            return true
        }
        return false
    }

    var isRecordingSessionActive: Bool {
        effectiveCaptureState.isRecordingSessionActive
    }

    var areRecordingLockedSettingsDisabled: Bool {
        isRecordingSessionActive
    }

    var availableRecordingsDiskBytes: Int64? {
        previewAvailableDiskBytesOverride ?? captureCoordinator.availableDiskBytes
    }

    var selectedClip: ClipPairRecord? {
        if let selectedClipID, let match = clips.first(where: { $0.id == selectedClipID }) {
            return match
        }
        return clips.first
    }

    var filteredClips: [ClipPairRecord] {
        let kindFiltered: [ClipPairRecord]
        switch libraryKindFilter {
        case .all:
            kindFiltered = clips
        case .clips:
            kindFiltered = clips.filter { $0.kind == .clip }
        case .recordings:
            kindFiltered = clips.filter { $0.kind == .recording }
        }

        let query = librarySearchText.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !query.isEmpty else { return kindFiltered }
        return kindFiltered.filter { clip in
            clip.displayTitle.lowercased().contains(query)
            || clip.codecName.lowercased().contains(query)
            || clip.resolutionLabel.lowercased().contains(query)
        }
    }

    var selectedTargetOption: CaptureTargetOption? {
        if let selectedTargetID, let match = targetOptions.first(where: { $0.id == selectedTargetID }) {
            return match
        }
        return targetOptions.first
    }

    func effectiveShareStatus(for record: ClipPairRecord) -> ShareStatus {
        if compressingClipIDs.contains(record.id) {
            return .compressing
        }
        return record.shareStatus
    }

    var activePixelSizeHint: CGSize? {
        if let dims = captureCoordinator.activePixelDimensions {
            return CGSize(width: CGFloat(dims.width), height: CGFloat(dims.height))
        }
        if let target = selectedTargetOption?.target {
            let logical = target.logicalSize
            let dims = CaptureDimensionCalculator.computeTargetDimensions(
                logicalWidth: logical.width,
                logicalHeight: logical.height,
                pointPixelScale: 2.0,
                cap: settings.resolutionCap
            )
            return CGSize(width: CGFloat(dims.width), height: CGFloat(dims.height))
        }
        return nil
    }

    // MARK: - Bootstrap & Live Capture

    func bootstrapIfNeeded() async {
        guard launchServicesEnabled, !hasBootstrapped else { return }
        hasBootstrapped = true

        registerConfiguredHotKeys(showConflictToasts: true)

        captureCoordinator.refreshBundleDiagnostics()
        captureCoordinator.refreshAvailableDiskSpace(for: settings)
        refreshDiscoveredApps()
        refreshMicrophoneDevices()
        await captureCoordinator.applyMicrophoneSettings(settings)
        await reloadClips()
        await refreshTargetsAndAutoStart()

        Task { [weak self] in
            try? await Task.sleep(nanoseconds: 2_500_000_000)
            guard let self else { return }
            await self.checkForUpdates(userInitiated: false)
        }
    }

    func openSettings(tab: SettingsTab) {
        selectedSettingsTab = tab
        if tab == .privacy {
            refreshDiscoveredApps()
        } else if tab == .shortcutsAndMic {
            refreshMicrophoneDevices()
        }
        guard launchServicesEnabled else { return }
        setMicrophonePreviewMonitoring(tab == .shortcutsAndMic)
        NSApp.activate(ignoringOtherApps: true)
        if let existing = NSApp.windows.first(where: {
            $0.isVisible && ($0.title == "Backbuffer Settings" || $0.identifier?.rawValue == "settings")
        }) {
            existing.makeKeyAndOrderFront(nil)
        } else {
            onRequestOpenSettingsWindow?()
        }
    }

    func refreshTargetsAndAutoStart() async {
        guard launchServicesEnabled else { return }
        captureCoordinator.refreshBundleDiagnostics()
        refreshDiscoveredApps()

        do {
            let result = try await captureCoordinator.availableTargets()
            settingsStore.setLastAuthorizedExecutableHash(captureCoordinator.permissionManager.launchExecutableHash)

            var options: [CaptureTargetOption] = result.displays.map {
                CaptureTargetOption(target: .display($0))
            }
            options.append(contentsOf: result.windows.map {
                CaptureTargetOption(target: .window($0))
            })
            targetOptions = options

            if selectedTargetID == nil || !options.contains(where: { $0.id == selectedTargetID }) {
                selectedTargetID = options.first?.id
            }

            captureCoordinator.refreshAvailableDiskSpace(for: settings)

            if settings.captureMode == .record {
                if !captureCoordinator.state.isRecordingSessionActive {
                    await captureCoordinator.enterRecordIdleMode(settings: settings)
                }
            } else if !captureCoordinator.state.isActivelyBuffering,
                      !captureCoordinator.isPaused,
                      let chosen = selectedTargetOption?.target {
                try await captureCoordinator.startCapture(target: chosen, settings: settings)
                settingsStore.setLastAuthorizedExecutableHash(captureCoordinator.permissionManager.launchExecutableHash)
            }
        } catch BackbufferError.screenRecordingPermissionDenied {
            let didReset = await captureCoordinator.attemptOneTimeStalePermissionRecovery(
                settingsStore: settingsStore,
                hasExistingClips: hadPriorSettingsAtLaunch || !clips.isEmpty
            )
            if didReset {
                showToast(
                    .warning,
                    "Reset outdated Screen Recording signature after update — click Allow or Check & Relaunch once."
                )
            }
        } catch BackbufferError.noAllowedAppsSelected {
            // SCShareableContent already succeeded before entering Privacy Lock.
            settingsStore.setLastAuthorizedExecutableHash(captureCoordinator.permissionManager.launchExecutableHash)
        } catch {
            showToast(.error, error.localizedDescription)
        }
    }

    func selectCaptureTarget(_ option: CaptureTargetOption) async {
        guard !areRecordingLockedSettingsDisabled else {
            showToast(.warning, "Stop active recording before changing the capture target.")
            return
        }

        selectedTargetID = option.id
        guard launchServicesEnabled, let target = option.target else { return }

        if settings.captureMode == .record {
            estimate = SettingsStore.estimate(for: settings, targetPixelSize: activePixelSizeHint)
            showToast(.info, "Recording target set to \(option.title)")
            return
        }

        do {
            try await captureCoordinator.startCapture(target: target, settings: settings)
            settingsStore.setLastAuthorizedExecutableHash(captureCoordinator.permissionManager.launchExecutableHash)
            estimate = SettingsStore.estimate(for: settings, targetPixelSize: activePixelSizeHint)
            showToast(.info, "Capturing \(option.title)")
        } catch BackbufferError.noAllowedAppsSelected {
            // SCShareableContent succeeded before Privacy Lock paused buffering.
            settingsStore.setLastAuthorizedExecutableHash(captureCoordinator.permissionManager.launchExecutableHash)
        } catch BackbufferError.screenRecordingPermissionDenied {
            // Permission recovery banner surfaces controls cleanly without duplicate error toast.
        } catch {
            showToast(.error, error.localizedDescription)
        }
    }

    // MARK: - Capture Mode & Continuous Recording

    func switchCaptureMode(to mode: CaptureMode) async {
        if !launchServicesEnabled {
            settings.captureMode = mode
            previewCaptureStateOverride = (mode == .record)
                ? .recordIdle
                : .buffering(secondsBuffered: 45, estimatedRAMBytes: 38_000_000)
            return
        }

        if settings.captureMode == mode {
            if mode == .record,
               !captureCoordinator.state.isRecordingSessionActive,
               captureCoordinator.state != .recordIdle,
               captureCoordinator.state != .permissionDenied {
                await captureCoordinator.enterRecordIdleMode(settings: settings)
            }
            captureCoordinator.refreshAvailableDiskSpace(for: settings)
            return
        }

        switch mode {
        case .record:
            settings.captureMode = .record
            settingsStore.save(settings)
            await captureCoordinator.enterRecordIdleMode(settings: settings)
            captureCoordinator.refreshAvailableDiskSpace(for: settings)

        case .replay:
            var savedRecordingURL: URL?
            if captureCoordinator.state.isRecordingSessionActive {
                do {
                    savedRecordingURL = try await captureCoordinator.stopRecording(reason: .modeSwitch)
                    if let savedRecordingURL {
                        _ = saveCuePlayer.playRecordStop(settings: settings)
                        await reloadClips(selectingMasterURL: savedRecordingURL)
                    } else {
                        await reloadClips()
                    }
                } catch {
                    showToast(.error, error.localizedDescription)
                }
            }

            settings.captureMode = .replay
            settingsStore.save(settings)

            if let target = selectedTargetOption?.target {
                do {
                    try await captureCoordinator.startCapture(target: target, settings: settings)
                    settingsStore.setLastAuthorizedExecutableHash(captureCoordinator.permissionManager.launchExecutableHash)
                } catch BackbufferError.noAllowedAppsSelected {
                    settingsStore.setLastAuthorizedExecutableHash(captureCoordinator.permissionManager.launchExecutableHash)
                } catch BackbufferError.screenRecordingPermissionDenied {
                    // Permission recovery banner handles UI.
                } catch {
                    showToast(.error, error.localizedDescription)
                }
            } else {
                await refreshTargetsAndAutoStart()
            }

            if savedRecordingURL != nil {
                showToast(.success, "Recording saved — switched to Replay")
            }
        }
    }

    func toggleRecordingStartStop() async {
        if captureCoordinator.state.isRecordingSessionActive {
            await stopRecordingNow()
        } else {
            if settings.captureMode != .record {
                await switchCaptureMode(to: .record)
            }
            await startRecordingNow()
        }
    }

    func startRecordingNow() async {
        guard launchServicesEnabled else {
            previewCaptureStateOverride = .recording(elapsedSeconds: 0, fileBytes: 0)
            return
        }
        guard !captureCoordinator.state.isRecordingSessionActive else { return }

        if selectedTargetOption?.target == nil {
            await refreshTargetsAndAutoStart()
        }

        guard let target = selectedTargetOption?.target else {
            _ = saveCuePlayer.playBlockedOrEmptyCue(settings: settings)
            showToast(.warning, "No capture target available — click Refresh Targets.")
            return
        }

        do {
            let store = try ensureLibraryStore()
            try await captureCoordinator.startRecording(
                target: target,
                settings: settings,
                libraryStore: store,
                audioBitrateBps: estimate.audioBitrateBps
            )
            settingsStore.setLastAuthorizedExecutableHash(captureCoordinator.permissionManager.launchExecutableHash)
            persistentAutoStopBanner = nil
            settingsStore.setLastAutoStopEvent(nil)
            _ = saveCuePlayer.playRecordStart(settings: settings)
        } catch BackbufferError.noAllowedAppsSelected {
            settingsStore.setLastAuthorizedExecutableHash(captureCoordinator.permissionManager.launchExecutableHash)
            _ = saveCuePlayer.playBlockedOrEmptyCue(settings: settings)
            showToast(.warning, "Privacy Lock — open an allowed app first")
        } catch BackbufferError.insufficientDiskSpace(let availableBytes, let requiredBytes) {
            _ = saveCuePlayer.playBlockedOrEmptyCue(settings: settings)
            let err = BackbufferError.insufficientDiskSpace(availableBytes: availableBytes, requiredBytes: requiredBytes)
            showToast(.warning, err.localizedDescription)
        } catch BackbufferError.screenRecordingPermissionDenied {
            _ = saveCuePlayer.playBlockedOrEmptyCue(settings: settings)
            let didReset = await captureCoordinator.attemptOneTimeStalePermissionRecovery(
                settingsStore: settingsStore,
                hasExistingClips: hadPriorSettingsAtLaunch || !clips.isEmpty
            )
            if didReset {
                showToast(
                    .warning,
                    "Reset outdated Screen Recording signature after update — click Allow or Check & Relaunch once."
                )
            }
        } catch {
            _ = saveCuePlayer.playBlockedOrEmptyCue(settings: settings)
            showToast(.error, error.localizedDescription)
        }
    }

    func stopRecordingNow() async {
        guard launchServicesEnabled else {
            previewCaptureStateOverride = .recordIdle
            return
        }
        guard captureCoordinator.state.isRecordingSessionActive else { return }

        do {
            if let savedURL = try await captureCoordinator.stopRecording(reason: .userRequested) {
                _ = saveCuePlayer.playRecordStop(settings: settings)
                showToast(.success, "Saved Recording: \(savedURL.lastPathComponent)")
                await reloadClips(selectingMasterURL: savedURL)
            } else {
                showToast(.info, "Recording cancelled (too short)")
                await reloadClips()
            }
            await installDeferredPatchUpdateIfReady()
        } catch {
            _ = saveCuePlayer.playBlockedOrEmptyCue(settings: settings)
            showToast(.error, error.localizedDescription)
        }
    }

    func handleToggleRecordHotKey() async {
        guard launchServicesEnabled else { return }

        if captureCoordinator.state.isRecordingSessionActive {
            await stopRecordingNow()
            return
        }

        if settings.captureMode == .record {
            await startRecordingNow()
            return
        }

        switch settings.recordHotKeyBehavior {
        case .strictModeSeparation:
            _ = saveCuePlayer.playBlockedOrEmptyCue(settings: settings)
            showToast(.warning, "Switch to Record mode first (or enable Auto-Switch in Shortcuts & Mic)")

        case .autoSwitchToRecord:
            await switchCaptureMode(to: .record)
            await startRecordingNow()
        }
    }

    func finalizeActiveRecordingForQuit() async {
        guard launchServicesEnabled, captureCoordinator.state.isRecordingSessionActive else {
            return
        }
        _ = try? await captureCoordinator.stopRecording(reason: .appQuit)
    }

    // MARK: - Diagnostics & Software Updates

    func dismissAutoStopBanner() {
        persistentAutoStopBanner = nil
        if launchServicesEnabled {
            settingsStore.setLastAutoStopEvent(nil)
        }
    }

    func revealRecordingDiagnosticsLog() {
        let logURL = RecordingEventLog.shared.logFileURL
        guard launchServicesEnabled else {
            showToast(.info, "Revealed \(logURL.lastPathComponent) in Finder")
            return
        }
        if !FileManager.default.fileExists(atPath: logURL.path) {
            RecordingEventLog.shared.append(event: "diagnostics_opened", detail: "Created log file on request")
        }
        NSWorkspace.shared.activateFileViewerSelecting([logURL])
    }

    func updateAutoInstallPatchUpdates(_ enabled: Bool) {
        guard settings.autoInstallPatchUpdates != enabled else { return }
        settings.autoInstallPatchUpdates = enabled
        settingsStore.save(settings)
        showToast(
            .info,
            enabled
                ? "Silent bug-fix patch updates enabled (v1.3.x)"
                : "Silent patch updates off — all updates will ask first"
        )
    }

    func checkForUpdatesNow() async {
        await checkForUpdates(userInitiated: true)
    }

    func checkForUpdates(userInitiated: Bool) async {
        guard launchServicesEnabled else {
            if userInitiated {
                showToast(.info, "Up to date (v\(appUpdater.currentVersionString))")
            }
            return
        }
        await appUpdater.checkForUpdates(
            settings: settings,
            settingsStore: settingsStore,
            permissionManager: captureCoordinator.permissionManager,
            isRecordingOrSaving: isRecordingSessionActive || captureCoordinator.isSaving,
            installIssue: captureCoordinator.installLocationIssue,
            userInitiated: userInitiated
        )
        if userInitiated {
            switch appUpdater.state {
            case .upToDate(let version):
                showToast(.success, "Backbuffer v\(version) is up to date")
            case .available(let candidate):
                let label = candidate.kind == .patchUpdate ? "Bug-fix update" : "Feature update"
                showToast(.info, "\(label) \(candidate.tagName) available")
            case .failed(let message):
                showToast(.error, message)
            default:
                break
            }
        }
    }

    func installAvailableUpdateNow() async {
        guard let candidate = appUpdater.state.availableCandidate else { return }
        guard launchServicesEnabled else {
            showToast(.info, "Installing Backbuffer \(candidate.tagName)...")
            return
        }
        if isRecordingSessionActive || captureCoordinator.isSaving {
            showToast(.warning, "Stop your active recording before updating Backbuffer.")
            return
        }
        await appUpdater.installUpdate(
            candidate,
            settingsStore: settingsStore,
            permissionManager: captureCoordinator.permissionManager,
            isRecordingOrSaving: isRecordingSessionActive || captureCoordinator.isSaving,
            installIssue: captureCoordinator.installLocationIssue
        )
        if case .failed(let message) = appUpdater.state {
            showToast(.error, message)
        }
    }

    private func installDeferredPatchUpdateIfReady() async {
        guard launchServicesEnabled else { return }
        await appUpdater.installDeferredPatchIfReady(
            settings: settings,
            settingsStore: settingsStore,
            permissionManager: captureCoordinator.permissionManager,
            isRecordingOrSaving: isRecordingSessionActive || captureCoordinator.isSaving,
            installIssue: captureCoordinator.installLocationIssue
        )
    }

    // MARK: - Screen Recording Permission & Install Recovery

    func openScreenCaptureSettings() {
        captureCoordinator.permissionManager.openSystemSettingsScreenCapture(triggerPrompt: true)
    }

    func checkOrRelaunchAfterPermissionGrant() async {
        guard launchServicesEnabled else {
            showToast(.info, "Rechecked Screen Recording status")
            return
        }
        await refreshTargetsAndAutoStart()
        if captureCoordinator.state != .permissionDenied {
            showToast(.success, "Screen Recording active — replay buffering ready")
        } else {
            showToast(.info, "Relaunching Backbuffer so macOS applies Screen Recording permission...")
            captureCoordinator.permissionManager.relaunchApplication()
        }
    }

    func resetStuckScreenPermissionAndRelaunch() {
        guard launchServicesEnabled else {
            showToast(.info, "Reset Screen Recording signature & relaunch")
            return
        }
        if let hash = captureCoordinator.permissionManager.launchExecutableHash {
            settingsStore.setLastAutoResetExecutableHash(hash)
        }
        captureCoordinator.permissionManager.runTCCReset()
        captureCoordinator.permissionManager.openSystemSettingsScreenCapture(triggerPrompt: true)
        captureCoordinator.permissionManager.relaunchApplication()
    }

    func installToApplicationsAndRelaunch() {
        guard launchServicesEnabled else {
            showToast(.info, "Install to /Applications & relaunch")
            return
        }
        do {
            try captureCoordinator.permissionManager.installToApplicationsAndRelaunch(resetTCC: true)
        } catch {
            showToast(.error, error.localizedDescription)
        }
    }

    func relaunchApplicationNow() {
        guard launchServicesEnabled else {
            showToast(.info, "Relaunching Backbuffer...")
            return
        }
        captureCoordinator.permissionManager.relaunchApplication()
    }

    private func handleApplicationDidBecomeActive() async {
        guard launchServicesEnabled, hasBootstrapped else { return }
        captureCoordinator.refreshBundleDiagnostics()
        let now = ProcessInfo.processInfo.systemUptime
        guard now - lastActiveRecheckUptime >= 1.5 else { return }
        lastActiveRecheckUptime = now

        if captureCoordinator.state == .permissionDenied {
            await refreshTargetsAndAutoStart()
        }
    }

    func toggleRecordingPause() async {
        if settings.captureMode == .record || captureCoordinator.state.isRecordingSessionActive {
            if captureCoordinator.state.isActivelyRecording {
                captureCoordinator.pauseRecording()
            } else if captureCoordinator.state.isRecordingPaused {
                captureCoordinator.resumeRecording()
            }
            return
        }

        if captureCoordinator.isPaused {
            captureCoordinator.resumeBuffering()
        } else if captureCoordinator.state.isActivelyBuffering {
            captureCoordinator.pauseBuffering()
        } else {
            await refreshTargetsAndAutoStart()
        }
    }

    func saveClipNow() async {
        guard launchServicesEnabled else { return }

        if settings.captureMode == .record || captureCoordinator.state.isRecordingSessionActive {
            _ = saveCuePlayer.playBlockedOrEmptyCue(settings: settings)
            showToast(.warning, "Switch to Replay mode to save instant replay clips")
            return
        }

        if isPrivacyLocked {
            _ = saveCuePlayer.playBlockedOrEmptyCue(settings: settings)
            showToast(.warning, "Privacy Lock active — allow and open a game to save a clip.")
            return
        }

        if effectiveCaptureState == .permissionDenied {
            _ = saveCuePlayer.playBlockedOrEmptyCue(settings: settings)
            showToast(.warning, "Screen Recording permission is needed before saving clips.")
            return
        }

        do {
            let store = try ensureLibraryStore()
            let savedURL = try await captureCoordinator.saveCurrentBuffer(
                libraryStore: store,
                activeCap: settings.shareCap,
                audioBitrateBps: estimate.audioBitrateBps
            )
            let outcome = saveCuePlayer.playSaveConfirmation(settings: settings, soundStore: saveSoundStore)
            if case .fellBackToDefault = outcome {
                showToast(.warning, "Saved Master: \(savedURL.lastPathComponent) (custom sound missing — played default chime)")
            } else {
                showToast(.success, "Saved Master: \(savedURL.lastPathComponent)")
            }
            await reloadClips(selectingMasterURL: savedURL)

            if settings.shareCap != .off,
               let savedRecord = clips.first(where: { $0.masterURL.standardizedFileURL == savedURL.standardizedFileURL }),
               case .overNewCap = savedRecord.shareStatus {
                scheduleBackgroundShareCompression(for: savedRecord)
            }
        } catch {
            _ = saveCuePlayer.playBlockedOrEmptyCue(settings: settings)
            showToast(.error, error.localizedDescription)
        }
    }

    // MARK: - Settings Mutations

    func updateFPS(_ fps: CaptureFPS) {
        guard !areRecordingLockedSettingsDisabled else {
            showToast(.warning, "Stop active recording before changing FPS.")
            return
        }
        guard settings.fps != fps else { return }
        settings.fps = fps
        persistAndApplyCaptureChange(requiresStreamRestart: true)
    }

    func updateResolutionCap(_ cap: ResolutionCap) {
        guard !areRecordingLockedSettingsDisabled else {
            showToast(.warning, "Stop active recording before changing resolution cap.")
            return
        }
        guard settings.resolutionCap != cap else { return }
        settings.resolutionCap = cap
        persistAndApplyCaptureChange(requiresStreamRestart: true)
    }

    func updateQuality(_ quality: QualityPreset) {
        guard !areRecordingLockedSettingsDisabled else {
            showToast(.warning, "Stop active recording before changing quality preset.")
            return
        }
        guard settings.quality != quality else { return }
        settings.quality = quality
        persistAndApplyCaptureChange(requiresStreamRestart: true)
    }

    func updateCodec(_ codec: VideoCodecChoice) {
        guard !areRecordingLockedSettingsDisabled else {
            showToast(.warning, "Stop active recording before changing video codec.")
            return
        }
        guard settings.codec != codec else { return }
        settings.codec = codec
        persistAndApplyCaptureChange(requiresStreamRestart: true)
    }

    func updateBufferDuration(_ duration: BufferDurationOption) {
        guard settings.bufferDuration != duration else { return }
        settings.bufferDuration = duration
        persistAndApplyCaptureChange(requiresStreamRestart: false)
        if launchServicesEnabled {
            captureCoordinator.updateBufferDurationIfActive(duration)
        }
    }

    func updateShareCap(_ cap: ShareCapOption) {
        guard settings.shareCap != cap else { return }
        settings.shareCap = cap
        settingsStore.save(settings)
        estimate = SettingsStore.estimate(for: settings, targetPixelSize: activePixelSizeHint)

        // Q7 = A: NEVER trigger background batch re-encoding when Share Cap changes.
        // Only recompute ShareStatus badges lazily so Copy Share Clip resolves on demand.
        if launchServicesEnabled {
            Task { [weak self] in
                await self?.reloadClips()
            }
        }
    }

    func updateSaveHotKey(_ shortcut: HotKeyShortcut?) {
        guard let shortcut else { return }
        if let conflictName = conflictingHotKeySlotName(for: shortcut, excluding: .saveClip) {
            showToast(.warning, "\(shortcut.displayString) is already assigned to \(conflictName) — choose a different shortcut.")
            return
        }
        settings.saveHotKey = shortcut
        settingsStore.save(settings)
        guard launchServicesEnabled else { return }
        if !hotKeyManager.register(shortcut: shortcut, for: .saveClip) {
            showToast(.error, "Could not register \(shortcut.displayString) — reserved by macOS or another app.")
        } else if HotKeyManager.isSystemSymbolicConflict(shortcut) {
            showToast(.warning, "Save hotkey \(shortcut.displayString) active, but overlaps a macOS system shortcut.")
        } else {
            showToast(.success, "Save hotkey updated to \(shortcut.displayString)")
        }
    }

    func updateTogglePauseHotKey(_ shortcut: HotKeyShortcut?) {
        if let shortcut,
           let conflictName = conflictingHotKeySlotName(for: shortcut, excluding: .togglePause) {
            showToast(.warning, "\(shortcut.displayString) is already assigned to \(conflictName) — choose a different shortcut.")
            return
        }
        settings.togglePauseHotKey = shortcut
        settingsStore.save(settings)
        guard launchServicesEnabled else { return }
        if let shortcut {
            if !hotKeyManager.register(shortcut: shortcut, for: .togglePause) {
                showToast(.error, "Could not register pause hotkey \(shortcut.displayString).")
            } else if HotKeyManager.isSystemSymbolicConflict(shortcut) {
                showToast(.warning, "Pause hotkey \(shortcut.displayString) overlaps a macOS system shortcut.")
            } else {
                showToast(.success, "Pause/Resume hotkey updated to \(shortcut.displayString)")
            }
        } else {
            hotKeyManager.unregister(slot: .togglePause)
            showToast(.info, "Pause/Resume hotkey cleared")
        }
    }

    func updateToggleRecordHotKey(_ shortcut: HotKeyShortcut?) {
        if let shortcut,
           let conflictName = conflictingHotKeySlotName(for: shortcut, excluding: .toggleRecord) {
            showToast(.warning, "\(shortcut.displayString) is already assigned to \(conflictName) — choose a different shortcut.")
            return
        }
        settings.toggleRecordHotKey = shortcut
        settingsStore.save(settings)
        guard launchServicesEnabled else { return }
        if let shortcut {
            if !hotKeyManager.register(shortcut: shortcut, for: .toggleRecord) {
                showToast(.error, "Could not register record hotkey \(shortcut.displayString).")
            } else if HotKeyManager.isSystemSymbolicConflict(shortcut) {
                showToast(.warning, "Record hotkey \(shortcut.displayString) overlaps a macOS system shortcut.")
            } else {
                showToast(.success, "Record hotkey updated to \(shortcut.displayString)")
            }
        } else {
            hotKeyManager.unregister(slot: .toggleRecord)
            showToast(.info, "Record hotkey cleared")
        }
    }

    func updateRecordHotKeyBehavior(_ behavior: RecordHotKeyBehavior) {
        guard settings.recordHotKeyBehavior != behavior else { return }
        settings.recordHotKeyBehavior = behavior
        settingsStore.save(settings)
    }

    func updatePlaySoundOnSave(_ enabled: Bool) {
        guard settings.playSoundOnSave != enabled else { return }
        settings.playSoundOnSave = enabled
        settingsStore.save(settings)
        if !enabled {
            saveCuePlayer.stop()
        }
    }

    func selectSaveSoundChoice(_ choice: SaveSoundChoice) {
        if choice == .custom && (settings.customSaveSoundStoredFilename?.isEmpty ?? true) {
            chooseCustomSaveSoundFile()
            return
        }
        settings.saveSoundChoice = choice
        settingsStore.save(settings)
        previewSaveSound()
    }

    func previewSaveSound() {
        guard launchServicesEnabled else {
            showToast(.info, "Previewing \(settings.activeSaveSoundLabel)")
            return
        }
        let outcome = saveCuePlayer.previewSelectedSound(settings: settings, soundStore: saveSoundStore)
        if case .fellBackToDefault(let reason) = outcome {
            showToast(.warning, reason)
        }
    }

    func chooseCustomSaveSoundFile() {
        guard launchServicesEnabled else {
            showToast(.info, "Choose custom save sound file")
            return
        }

        let panel = NSOpenPanel()
        panel.title = "Choose Save Sound Effect"
        panel.message = "Select any macOS-supported audio file (MP3, WAV, M4A, AAC, AIFF, CAF, FLAC) to play when a replay saves."
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false

        var allowedTypes: [UTType] = [.audio, .mp3, .wav, .aiff]
        let extraIdentifiers = [
            "public.mpeg-4-audio",
            "com.apple.coreaudio-format",
            "public.aac-audio",
            "org.xiph.flac"
        ]
        allowedTypes.append(contentsOf: extraIdentifiers.compactMap { UTType($0) })
        panel.allowedContentTypes = allowedTypes

        guard panel.runModal() == .OK, let url = panel.url else { return }

        do {
            let imported = try saveSoundStore.importCustomSound(
                from: url,
                replacingStoredFilename: settings.customSaveSoundStoredFilename
            )
            settings.saveSoundChoice = .custom
            settings.customSaveSoundStoredFilename = imported.storedFilename
            settings.customSaveSoundOriginalName = imported.originalFilename
            settingsStore.save(settings)
            previewSaveSound()
            showToast(.success, "Save sound set to \(imported.originalFilename)")
        } catch {
            showToast(.error, error.localizedDescription)
        }
    }

    // MARK: - Microphone Controls

    func toggleMicrophone() {
        guard !areRecordingLockedSettingsDisabled else {
            showToast(.warning, "Stop active recording before enabling or disabling microphone capture.")
            return
        }
        let nextEnabled = !settings.recordMicrophone
        settings.recordMicrophone = nextEnabled
        settingsStore.save(settings)
        estimate = SettingsStore.estimate(for: settings, targetPixelSize: activePixelSizeHint)

        guard launchServicesEnabled else { return }
        Task { [weak self] in
            guard let self else { return }
            if nextEnabled {
                let perm = self.captureCoordinator.microphoneEngine.currentPermissionState()
                if perm == .notDetermined {
                    let granted = await self.captureCoordinator.microphoneEngine.requestPermissionIfNeeded()
                    self.captureCoordinator.microphoneEngine.refreshDevices()
                    if !granted {
                        self.settings.recordMicrophone = false
                        self.settingsStore.save(self.settings)
                        self.estimate = SettingsStore.estimate(for: self.settings, targetPixelSize: self.activePixelSizeHint)
                        self.showToast(.warning, "Microphone permission was declined.")
                        return
                    }
                } else if perm == .denied || perm == .restricted {
                    self.settings.recordMicrophone = false
                    self.settingsStore.save(self.settings)
                    self.estimate = SettingsStore.estimate(for: self.settings, targetPixelSize: self.activePixelSizeHint)
                    self.openMicrophonePrivacySettings()
                    self.showToast(.warning, "Enable Microphone permission for Backbuffer in System Settings.")
                    return
                }
            }
            await self.captureCoordinator.applyMicrophoneSettings(self.settings)
            if nextEnabled, let micError = self.captureCoordinator.microphoneEngine.lastErrorMessage, !micError.isEmpty {
                self.showToast(.warning, micError)
            }
        }
    }

    func toggleMicrophoneMute() {
        settings.isMicrophoneMuted.toggle()
        settingsStore.save(settings)
        guard launchServicesEnabled else { return }
        Task { [weak self] in
            guard let self else { return }
            await self.captureCoordinator.applyMicrophoneSettings(self.settings)
        }
    }

    func setMicrophoneGain(_ gain: Double) {
        let clamped = min(max(gain, 0.0), 2.0)
        guard abs(settings.microphoneGain - clamped) > 0.001 else { return }
        settings.microphoneGain = clamped
        settingsStore.save(settings)
        guard launchServicesEnabled else { return }
        Task { [weak self] in
            guard let self else { return }
            await self.captureCoordinator.applyMicrophoneSettings(self.settings)
        }
    }

    func selectMicrophone(id: String?) {
        guard !areRecordingLockedSettingsDisabled else {
            showToast(.warning, "Stop active recording before switching microphone devices.")
            return
        }
        let normalized: String? = (id == nil || id == MicrophoneDeviceOption.systemDefaultID) ? nil : id
        guard settings.selectedMicrophoneID != normalized else { return }
        settings.selectedMicrophoneID = normalized
        settingsStore.save(settings)
        guard launchServicesEnabled else { return }
        Task { [weak self] in
            guard let self else { return }
            await self.captureCoordinator.applyMicrophoneSettings(self.settings)
            if self.settings.recordMicrophone,
               let micError = self.captureCoordinator.microphoneEngine.lastErrorMessage,
               !micError.isEmpty {
                self.showToast(.warning, micError)
            }
        }
    }

    func setSeparateAudioTracks(_ enabled: Bool) {
        guard !areRecordingLockedSettingsDisabled else {
            showToast(.warning, "Stop active recording before changing separate audio track layout.")
            return
        }
        guard settings.separateAudioTracksInMaster != enabled else { return }
        settings.separateAudioTracksInMaster = enabled
        settingsStore.save(settings)
        estimate = SettingsStore.estimate(for: settings, targetPixelSize: activePixelSizeHint)
    }

    func refreshMicrophoneDevices() {
        guard launchServicesEnabled else { return }
        captureCoordinator.microphoneEngine.refreshDevices()
    }

    func requestMicrophonePermission() {
        guard launchServicesEnabled else { return }
        let perm = captureCoordinator.microphoneEngine.currentPermissionState()
        if perm == .denied || perm == .restricted {
            openMicrophonePrivacySettings()
            return
        }
        Task { [weak self] in
            guard let self else { return }
            let granted = await self.captureCoordinator.microphoneEngine.requestPermissionIfNeeded()
            self.captureCoordinator.microphoneEngine.refreshDevices()
            if granted {
                if self.areRecordingLockedSettingsDisabled {
                    self.showToast(.info, "Microphone access granted — stop active recording to enable commentary.")
                    return
                }
                if !self.settings.recordMicrophone {
                    self.settings.recordMicrophone = true
                    self.settingsStore.save(self.settings)
                    self.estimate = SettingsStore.estimate(for: self.settings, targetPixelSize: self.activePixelSizeHint)
                }
                await self.captureCoordinator.applyMicrophoneSettings(self.settings)
                if let micError = self.captureCoordinator.microphoneEngine.lastErrorMessage, !micError.isEmpty {
                    self.showToast(.warning, micError)
                } else {
                    self.showToast(.success, "Microphone ready for commentary recording")
                }
            } else {
                self.showToast(.warning, "Microphone access is required to record voice commentary.")
            }
        }
    }

    func setMicrophonePreviewMonitoring(_ active: Bool) {
        guard launchServicesEnabled else { return }
        Task { @MainActor [weak self] in
            guard let self else { return }
            await self.captureCoordinator.setMicrophonePreviewMonitoring(active, settings: self.settings)
        }
    }

    func resetStuckMicrophonePermissionAndRelaunch() {
        guard launchServicesEnabled else {
            showToast(.info, "Reset Microphone permission & relaunch")
            return
        }
        _ = captureCoordinator.permissionManager.runMicrophoneTCCReset()
        openMicrophonePrivacySettings()
        captureCoordinator.permissionManager.relaunchApplication()
    }

    // MARK: - App Privacy Allowlist / Blocklist

    func refreshDiscoveredApps() {
        guard launchServicesEnabled else { return }
        discoveredApps = AppPrivacyCatalog.discoverApps(
            settings: settings,
            includeHelpers: includeHelperApps
        )
    }

    func setIncludeHelperApps(_ include: Bool) {
        guard includeHelperApps != include else { return }
        includeHelperApps = include
        refreshDiscoveredApps()
    }

    func setPrivacyMode(_ mode: AppPrivacyMode) {
        guard settings.privacyMode != mode else { return }
        settings.privacyMode = mode
        persistAndApplyPrivacyChange()
    }

    func setApplicationAllowed(_ bundleIdentifier: String, displayName: String, allowed: Bool) {
        rememberApp(bundleIdentifier: bundleIdentifier, displayName: displayName)
        switch settings.privacyMode {
        case .strictAllowlist:
            if allowed {
                settings.allowedAppBundleIDs.insert(bundleIdentifier)
            } else {
                settings.allowedAppBundleIDs.remove(bundleIdentifier)
            }
        case .allowAllExceptBlocked:
            if allowed {
                settings.blockedAppBundleIDs.remove(bundleIdentifier)
            } else {
                settings.blockedAppBundleIDs.insert(bundleIdentifier)
            }
        }
        persistAndApplyPrivacyChange()
    }

    func allowAllRunningApps() {
        let running = discoveredApps.filter(\.isRunning)
        for app in running {
            rememberApp(bundleIdentifier: app.bundleIdentifier, displayName: app.displayName)
        }
        switch settings.privacyMode {
        case .strictAllowlist:
            settings.allowedAppBundleIDs.formUnion(running.map(\.bundleIdentifier))
        case .allowAllExceptBlocked:
            settings.blockedAppBundleIDs.subtract(running.map(\.bundleIdentifier))
        }
        persistAndApplyPrivacyChange()
        showToast(.info, "Allowed \(running.count) running app(s)")
    }

    func clearAllowedApps() {
        switch settings.privacyMode {
        case .strictAllowlist:
            settings.allowedAppBundleIDs.removeAll()
        case .allowAllExceptBlocked:
            settings.blockedAppBundleIDs.formUnion(discoveredApps.map(\.bundleIdentifier))
        }
        persistAndApplyPrivacyChange()
        showToast(.info, settings.privacyMode == .strictAllowlist ? "Privacy Lock active — allowed apps cleared" : "All listed apps hidden")
    }

    func chooseOutputFolder() {
        guard !areRecordingLockedSettingsDisabled else {
            showToast(.warning, "Stop active recording before changing the output folder.")
            return
        }
        let panel = NSOpenPanel()
        panel.title = "Choose Backbuffer Clip Folder"
        panel.message = "Backbuffer stores replay clips in Masters/, continuous recordings in Recordings/, and Discord copies in Shared/."
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.canCreateDirectories = true
        panel.allowsMultipleSelection = false
        panel.directoryURL = settings.outputRootURL

        if panel.runModal() == .OK, let chosenURL = panel.url {
            settings.outputRootPath = chosenURL.path
            settingsStore.save(settings)
            if launchServicesEnabled {
                do {
                    libraryStore = try ClipLibraryStore(settings: settings)
                    captureCoordinator.refreshAvailableDiskSpace(for: settings)
                    Task { [weak self] in
                        await self?.reloadClips()
                    }
                    showToast(.success, "Output folder set to \(chosenURL.lastPathComponent)")
                } catch {
                    showToast(.error, error.localizedDescription)
                }
            }
        }
    }

    func resetSettingsToDefault() {
        guard !areRecordingLockedSettingsDisabled else {
            showToast(.warning, "Stop active recording before resetting settings.")
            return
        }
        let previous = settings
        settings = settingsStore.reset()
        estimate = SettingsStore.estimate(for: settings, targetPixelSize: activePixelSizeHint)

        guard launchServicesEnabled else { return }
        saveSoundStore.removeCustomSound(storedFilename: previous.customSaveSoundStoredFilename)
        saveCuePlayer.stop()
        registerConfiguredHotKeys(showConflictToasts: false)
        libraryStore = try? ClipLibraryStore(settings: settings)
        captureCoordinator.refreshAvailableDiskSpace(for: settings)
        refreshDiscoveredApps()
        Task { [weak self] in
            guard let self else { return }
            await self.reloadClips()
            await self.captureCoordinator.applyMicrophoneSettings(self.settings)
            await self.captureCoordinator.applyPrivacySettings(self.settings)
            if self.settings.captureMode == .record {
                await self.captureCoordinator.enterRecordIdleMode(settings: self.settings)
            } else if self.captureCoordinator.state.isActivelyBuffering,
                      let target = self.captureCoordinator.activeTarget {
                try? await self.captureCoordinator.startCapture(target: target, settings: self.settings)
            } else {
                await self.refreshTargetsAndAutoStart()
            }
        }
        showToast(.info, "Settings reset to Balanced defaults")
    }

    // MARK: - Library & Trimmer Actions

    func reloadClips(selectingMasterURL: URL? = nil) async {
        guard launchServicesEnabled else { return }
        isLoadingLibrary = true
        defer { isLoadingLibrary = false }

        do {
            let store = try ensureLibraryStore()
            let excludedURLs: Set<URL> = captureCoordinator.activeRecordingURL.map { [$0] } ?? []
            let loaded = try await store.loadClips(activeCap: settings.shareCap, excludingURLs: excludedURLs)
            clips = loaded

            if let targetURL = selectingMasterURL?.standardizedFileURL,
               let match = loaded.first(where: { $0.masterURL.standardizedFileURL == targetURL }) {
                selectClip(match)
            } else if let currentID = selectedClipID,
                      let stillPresent = loaded.first(where: { $0.id == currentID }) {
                selectedClipID = stillPresent.id
            } else if let first = loaded.first {
                selectClip(first)
            } else {
                selectedClipID = nil
                pausePlayer()
                player.replaceCurrentItem(with: nil)
            }

            await loadThumbnailsIfNeeded(for: loaded, store: store)
        } catch {
            showToast(.error, error.localizedDescription)
        }
    }

    func selectClip(_ record: ClipPairRecord) {
        selectedClipID = record.id
        let safeDuration = max(0.5, record.durationSeconds)
        trimRange = TrimRange(startSeconds: 0, endSeconds: safeDuration)
        playheadSeconds = 0
        pausePlayer()

        guard launchServicesEnabled else { return }
        if FileManager.default.fileExists(atPath: record.masterURL.path) {
            let item = AVPlayerItem(url: record.masterURL)
            player.replaceCurrentItem(with: item)
            player.seek(to: .zero, toleranceBefore: .zero, toleranceAfter: .zero)
        }

        Task { [weak self] in
            await self?.loadFilmstripIfNeeded(for: record)
        }
    }

    func scrubPlayer(to seconds: Double) {
        playheadSeconds = seconds
        guard launchServicesEnabled, player.currentItem != nil else { return }
        let target = CMTime(seconds: max(0, seconds), preferredTimescale: 600)
        player.seek(to: target, toleranceBefore: .zero, toleranceAfter: .zero)
    }

    func togglePlayPause() {
        guard launchServicesEnabled else {
            isPlaying.toggle()
            return
        }
        if isPlaying {
            pausePlayer()
        } else {
            if playheadSeconds < trimRange.startSeconds || playheadSeconds >= trimRange.endSeconds - 0.05 {
                scrubPlayer(to: trimRange.startSeconds)
            }
            player.play()
            isPlaying = true
        }
    }

    func copyShareClip(_ record: ClipPairRecord) async {
        guard launchServicesEnabled else {
            showToast(.success, "Copied \(record.stem)_share.mp4 to clipboard")
            return
        }

        do {
            let store = try ensureLibraryStore()
            compressingClipIDs.insert(record.id)
            defer { compressingClipIDs.remove(record.id) }

            let shareURL = try await store.resolveShareClip(
                for: record,
                activeCap: settings.shareCap,
                codec: settings.codec
            )
            writeURLToPasteboard(shareURL)
            await reloadClips(selectingMasterURL: record.masterURL)

            let sizeText = (try? FileManager.default.attributesOfItem(atPath: shareURL.path)[.size] as? NSNumber)
                .map { Theme.formatMB($0.int64Value) } ?? ""
            let suffix = sizeText.isEmpty ? "" : " (\(sizeText))"
            showToast(.success, "Copied \(shareURL.lastPathComponent)\(suffix) — ready to paste in Discord")
        } catch {
            showToast(.error, error.localizedDescription)
        }
    }

    func revealMaster(_ record: ClipPairRecord) {
        guard launchServicesEnabled else {
            let folder = record.kind == .recording ? "Recordings" : "Masters"
            showToast(.info, "Revealed \(folder)/\(record.masterURL.lastPathComponent) in Finder")
            return
        }
        NSWorkspace.shared.activateFileViewerSelecting([record.masterURL])
    }

    func trimSelectedClipLossless() async {
        await saveMasterTrim()
    }

    func saveMasterTrim() async {
        guard let clip = selectedClip else { return }
        guard launchServicesEnabled else {
            let folder = clip.kind == .recording ? "Recordings/" : "Masters/"
            showToast(.success, "Saved lossless trim to \(folder)")
            return
        }

        isExportingTrim = true
        defer { isExportingTrim = false }

        do {
            let store = try ensureLibraryStore()
            let outputURL = store.nextTrimURL(for: clip, range: trimRange)
            _ = try await ClipTrimmer.trimLossless(
                masterURL: clip.masterURL,
                range: trimRange,
                outputURL: outputURL
            )
            if clip.kind == .recording {
                showToast(.success, "Saved trimmed recording: \(outputURL.lastPathComponent)")
            } else {
                showToast(.success, "Saved lossless trim: \(outputURL.lastPathComponent)")
            }
            await reloadClips(selectingMasterURL: outputURL)

            if clip.kind == .clip,
               settings.shareCap != .off,
               let newRecord = clips.first(where: { $0.masterURL.standardizedFileURL == outputURL.standardizedFileURL }),
               case .overNewCap = newRecord.shareStatus {
                scheduleBackgroundShareCompression(for: newRecord)
            }
        } catch {
            showToast(.error, error.localizedDescription)
        }
    }

    func copyCompressedTrim() async {
        guard let clip = selectedClip else { return }
        guard launchServicesEnabled else {
            showToast(.success, "Copied compressed trim to clipboard")
            return
        }

        isExportingTrim = true
        defer { isExportingTrim = false }

        do {
            let store = try ensureLibraryStore()
            let outputURL = store.shareURL(for: clip.masterURL, trimRange: trimRange)
            let resultURL = try await ClipTrimmer.trimCompressed(
                masterURL: clip.masterURL,
                range: trimRange,
                outputURL: outputURL,
                shareCap: settings.shareCap,
                codec: settings.codec
            )
            writeURLToPasteboard(resultURL)
            let bytes = (try? FileManager.default.attributesOfItem(atPath: resultURL.path)[.size] as? NSNumber)?.int64Value ?? 0
            let mbLabel = bytes > 0 ? " (\(Theme.formatMB(bytes)))" : ""
            showToast(.success, "Copied Discord trim \(resultURL.lastPathComponent)\(mbLabel)")
        } catch {
            showToast(.error, error.localizedDescription)
        }
    }

    func deleteClip(_ record: ClipPairRecord, shareOnly: Bool = false) async {
        guard launchServicesEnabled else {
            if !shareOnly {
                clips.removeAll { $0.id == record.id }
            }
            return
        }

        do {
            let store = try ensureLibraryStore()
            try store.deleteClip(record, shareOnly: shareOnly)
            if shareOnly {
                showToast(.info, "Removed Shared/ copy for \(record.displayTitle)")
            } else {
                showToast(.info, "Deleted \(record.displayTitle)")
            }
            await reloadClips()
        } catch {
            showToast(.error, error.localizedDescription)
        }
    }

    func estimatedTrimMasterMB(for record: ClipPairRecord) -> Double {
        let safeSourceDur = max(0.25, record.durationSeconds)
        let ratio = min(1.0, max(0.0, trimRange.durationSeconds / safeSourceDur))
        return (Double(record.masterBytes) * ratio) / 1_000_000.0
    }

    // MARK: - Preview Harness Factory (Zero TCC / Zero Disk)

    static func makePreviewSample(
        settings: CaptureSettings = .default,
        clips: [ClipPairRecord],
        selectedClipID: String?,
        trimRange: TrimRange,
        playheadSeconds: Double,
        thumbnailsByClipID: [String: NSImage],
        filmstripByClipID: [String: [NSImage]],
        targetOptions: [CaptureTargetOption],
        selectedTargetID: String?,
        captureState: CaptureState,
        toast: ToastBanner? = nil,
        selectedSettingsTab: SettingsTab = .privacy,
        previewApps: [RunningAppCandidate] = [],
        previewMicDevices: [MicrophoneDeviceOption] = [],
        previewMicLevel: Double = 0.0,
        previewMicPermission: MicrophonePermissionState = .authorized,
        appSearchQuery: String = "",
        appListFilter: AppListFilter = .all,
        activeCaptureSummary: String? = nil,
        installIssueOverride: AppInstallLocationIssue? = nil,
        bundleReplacedOverride: Bool? = nil,
        availableDiskBytesOverride: Int64? = nil
    ) -> AppViewModel {
        let vm = AppViewModel(settingsStore: SettingsStore(userDefaults: UserDefaults(suiteName: "io.malachiteore.backbuffer.preview") ?? .standard), launchServices: false)
        vm.settings = settings
        vm.estimate = SettingsStore.estimate(
            for: settings,
            targetPixelSize: CGSize(width: 1920, height: 1080)
        )
        vm.clips = clips
        vm.selectedClipID = selectedClipID
        vm.trimRange = trimRange
        vm.playheadSeconds = playheadSeconds
        vm.thumbnailsByClipID = thumbnailsByClipID
        vm.filmstripByClipID = filmstripByClipID
        vm.targetOptions = targetOptions
        vm.selectedTargetID = selectedTargetID
        vm.previewCaptureStateOverride = captureState
        vm.previewCaptureSummaryOverride = activeCaptureSummary
        vm.previewInstallIssueOverride = installIssueOverride
        vm.previewBundleReplacedOverride = bundleReplacedOverride
        vm.previewAvailableDiskBytesOverride = availableDiskBytesOverride
        vm.toast = toast
        vm.selectedSettingsTab = selectedSettingsTab
        vm.discoveredApps = previewApps
        vm.appSearchQuery = appSearchQuery
        vm.appListFilter = appListFilter
        vm.captureCoordinator.microphoneEngine.setPreviewState(
            devices: previewMicDevices,
            level: previewMicLevel,
            permission: previewMicPermission
        )
        return vm
    }

    // MARK: - Private Helpers

    private static func shortcutsCollide(_ lhs: HotKeyShortcut, _ rhs: HotKeyShortcut) -> Bool {
        lhs.keyCode == rhs.keyCode && lhs.carbonModifiers == rhs.carbonModifiers
    }

    private func conflictingHotKeySlotName(for shortcut: HotKeyShortcut, excluding slot: HotKeySlot) -> String? {
        if slot != .saveClip && Self.shortcutsCollide(settings.saveHotKey, shortcut) {
            return "Save Replay Clip"
        }
        if slot != .togglePause, let pauseKey = settings.togglePauseHotKey, Self.shortcutsCollide(pauseKey, shortcut) {
            return "Pause / Resume Capture"
        }
        if slot != .toggleRecord, let recordKey = settings.toggleRecordHotKey, Self.shortcutsCollide(recordKey, shortcut) {
            return "Start / Stop Recording"
        }
        return nil
    }

    private func registerConfiguredHotKeys(showConflictToasts: Bool) {
        if !hotKeyManager.register(shortcut: settings.saveHotKey, for: .saveClip), showConflictToasts {
            showToast(.warning, "Hotkey \(settings.saveHotKey.displayString) conflict — pick another in Shortcuts & Mic.")
        }

        if let pauseHotKey = settings.togglePauseHotKey {
            if Self.shortcutsCollide(pauseHotKey, settings.saveHotKey) {
                hotKeyManager.unregister(slot: .togglePause)
                if showConflictToasts {
                    showToast(.warning, "Pause hotkey \(pauseHotKey.displayString) collides with Save Clip — pick another in Shortcuts & Mic.")
                }
            } else if !hotKeyManager.register(shortcut: pauseHotKey, for: .togglePause), showConflictToasts {
                showToast(.warning, "Pause hotkey \(pauseHotKey.displayString) conflict — pick another in Shortcuts & Mic.")
            }
        } else {
            hotKeyManager.unregister(slot: .togglePause)
        }

        if let recordHotKey = settings.toggleRecordHotKey {
            let collidesWithSave = Self.shortcutsCollide(recordHotKey, settings.saveHotKey)
            let collidesWithPause = settings.togglePauseHotKey.map { Self.shortcutsCollide(recordHotKey, $0) } ?? false
            if collidesWithSave || collidesWithPause {
                hotKeyManager.unregister(slot: .toggleRecord)
                if showConflictToasts {
                    showToast(.warning, "Record hotkey \(recordHotKey.displayString) collides with another shortcut — pick another in Shortcuts & Mic.")
                }
            } else if !hotKeyManager.register(shortcut: recordHotKey, for: .toggleRecord), showConflictToasts {
                showToast(.warning, "Record hotkey \(recordHotKey.displayString) conflict — pick another in Shortcuts & Mic.")
            }
        } else {
            hotKeyManager.unregister(slot: .toggleRecord)
        }
    }

    private func rememberApp(bundleIdentifier: String, displayName: String) {
        if let idx = settings.rememberedApps.firstIndex(where: { $0.bundleIdentifier == bundleIdentifier }) {
            if settings.rememberedApps[idx].displayName != displayName {
                settings.rememberedApps[idx] = RememberedAppInfo(
                    bundleIdentifier: bundleIdentifier,
                    displayName: displayName
                )
            }
        } else {
            settings.rememberedApps.append(
                RememberedAppInfo(bundleIdentifier: bundleIdentifier, displayName: displayName)
            )
        }
    }

    private func persistAndApplyPrivacyChange() {
        settingsStore.save(settings)
        guard launchServicesEnabled else {
            // Re-trigger SwiftUI updates on static/offline view models if needed.
            discoveredApps = discoveredApps.map { $0 }
            return
        }
        Task { [weak self] in
            guard let self else { return }
            await self.captureCoordinator.applyPrivacySettings(self.settings)
            self.refreshDiscoveredApps()
        }
    }

    private func openMicrophonePrivacySettings() {
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone") {
            NSWorkspace.shared.open(url)
        }
    }

    private func ensureLibraryStore() throws -> ClipLibraryStore {
        if let existing = libraryStore,
           existing.rootDirectory.standardizedFileURL == settings.outputRootURL.standardizedFileURL {
            return existing
        }
        let created = try ClipLibraryStore(settings: settings)
        libraryStore = created
        return created
    }

    private func persistAndApplyCaptureChange(requiresStreamRestart: Bool) {
        settingsStore.save(settings)
        estimate = SettingsStore.estimate(for: settings, targetPixelSize: activePixelSizeHint)

        guard launchServicesEnabled, requiresStreamRestart else { return }
        if captureCoordinator.state.isActivelyBuffering,
           let activeTarget = captureCoordinator.activeTarget {
            Task { [weak self] in
                guard let self else { return }
                do {
                    try await self.captureCoordinator.startCapture(target: activeTarget, settings: self.settings)
                } catch {
                    self.showToast(.error, error.localizedDescription)
                }
            }
        }
    }

    private func scheduleBackgroundShareCompression(for record: ClipPairRecord) {
        compressingClipIDs.insert(record.id)
        let activeCap = settings.shareCap
        let activeCodec = settings.codec
        Task { [weak self] in
            guard let self else { return }
            defer { self.compressingClipIDs.remove(record.id) }
            do {
                let store = try self.ensureLibraryStore()
                _ = try await store.resolveShareClip(
                    for: record,
                    activeCap: activeCap,
                    codec: activeCodec
                )
                await self.reloadClips(selectingMasterURL: self.selectedClip?.masterURL)
            } catch {
                self.showToast(.warning, "Background Share compress deferred: \(error.localizedDescription)")
            }
        }
    }

    private func loadThumbnailsIfNeeded(for records: [ClipPairRecord], store: ClipLibraryStore) async {
        for record in records {
            if thumbnailsByClipID[record.id] != nil { continue }
            if let cgImage = try? await store.thumbnail(for: record.masterURL, atSeconds: min(0.5, max(0.0, record.durationSeconds * 0.2))) {
                let nsImage = NSImage(cgImage: cgImage, size: NSSize(width: cgImage.width, height: cgImage.height))
                thumbnailsByClipID[record.id] = nsImage
            }
        }
    }

    private func loadFilmstripIfNeeded(for record: ClipPairRecord) async {
        if filmstripByClipID[record.id] != nil { return }
        guard let store = try? ensureLibraryStore() else { return }
        if let cgImages = try? await store.filmstripThumbnails(for: record.masterURL, count: 10) {
            let images = cgImages.map { NSImage(cgImage: $0, size: NSSize(width: $0.width, height: $0.height)) }
            filmstripByClipID[record.id] = images
        }
    }

    private func writeURLToPasteboard(_ url: URL) {
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        pasteboard.writeObjects([url as NSURL])
    }

    private func pausePlayer() {
        player.pause()
        isPlaying = false
    }

    private func setupPlayerObservers() {
        let interval = CMTime(seconds: 0.1, preferredTimescale: 600)
        cleanupBag.timeObserverToken = player.addPeriodicTimeObserver(forInterval: interval, queue: .main) { [weak self] cmTime in
            let secs = CMTimeGetSeconds(cmTime)
            Task { @MainActor [weak self] in
                guard let self, secs.isFinite else { return }
                self.playheadSeconds = secs
                if self.isPlaying && secs >= self.trimRange.endSeconds {
                    self.pausePlayer()
                    self.scrubPlayer(to: self.trimRange.startSeconds)
                }
            }
        }

        cleanupBag.playerEndObserver = NotificationCenter.default.addObserver(
            forName: .AVPlayerItemDidPlayToEndTime,
            object: nil,
            queue: .main
        ) { [weak self] notification in
            let objectID = (notification.object as AnyObject?).map(ObjectIdentifier.init)
            Task { @MainActor [weak self] in
                guard let self,
                      let current = self.player.currentItem,
                      objectID == ObjectIdentifier(current) else {
                    return
                }
                self.pausePlayer()
                self.scrubPlayer(to: self.trimRange.startSeconds)
            }
        }
    }

    private func showToast(_ tone: ToastBanner.Tone, _ message: String) {
        cleanupBag.toastDismissTask?.cancel()
        let banner = ToastBanner(tone: tone, message: message)
        toast = banner
        let bannerID = banner.id
        cleanupBag.toastDismissTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: 4_000_000_000)
            guard !Task.isCancelled, let self, self.toast?.id == bannerID else { return }
            self.toast = nil
        }
    }
}
