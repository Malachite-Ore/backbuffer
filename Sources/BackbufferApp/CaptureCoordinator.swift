import AppKit
import BackbufferCore
import CoreGraphics
import CoreMedia
import Darwin
import Foundation
import OSLog
@preconcurrency import ScreenCaptureKit

// MARK: - Capture Target & State

enum CaptureTarget: Identifiable, Hashable, @unchecked Sendable {
    case display(SCDisplay)
    case window(SCWindow)

    var id: String {
        switch self {
        case .display(let display):
            return "display-\(display.displayID)"
        case .window(let window):
            return "window-\(window.windowID)"
        }
    }

    var isDisplay: Bool {
        if case .display = self { return true }
        return false
    }

    var systemImageName: String {
        switch self {
        case .display: return "display"
        case .window: return "macwindow"
        }
    }

    var title: String {
        switch self {
        case .display(let display):
            if display.displayID == CGMainDisplayID() {
                return "Main Display"
            }
            return "Display \(display.displayID)"
        case .window(let window):
            let appName = window.owningApplication?.applicationName ?? "App"
            let rawTitle = (window.title ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            if rawTitle.isEmpty || rawTitle == appName {
                return appName
            }
            return "\(appName) — \(rawTitle)"
        }
    }

    var subtitle: String {
        switch self {
        case .display(let display):
            return "\(display.width)×\(display.height) pts"
        case .window(let window):
            let w = Int(window.frame.width.rounded())
            let h = Int(window.frame.height.rounded())
            return "\(window.owningApplication?.applicationName ?? "Window") · \(w)×\(h)"
        }
    }

    var logicalSize: CGSize {
        switch self {
        case .display(let display):
            return CGSize(width: CGFloat(display.width), height: CGFloat(display.height))
        case .window(let window):
            return window.frame.size
        }
    }

    static func == (lhs: CaptureTarget, rhs: CaptureTarget) -> Bool {
        lhs.id == rhs.id
    }

    func hash(into hasher: inout Hasher) {
        hasher.combine(id)
    }
}

enum CaptureState: Equatable, Sendable {
    case idle
    case buffering(secondsBuffered: Double, estimatedRAMBytes: Int64)
    case reconnecting(attempt: Int, maxAttempts: Int)
    case paused
    case recordIdle
    case recording(elapsedSeconds: Double, fileBytes: Int64)
    case recordingPaused(elapsedSeconds: Double, fileBytes: Int64)
    case recordingReconnecting(attempt: Int, maxAttempts: Int, elapsedSeconds: Double, fileBytes: Int64)
    case finalizingRecording
    case awaitingAllowedApps(allowedCount: Int)
    case permissionDenied
    case error(String)

    var isActivelyBuffering: Bool {
        if case .buffering = self { return true }
        return false
    }

    var isBufferingOrReconnecting: Bool {
        switch self {
        case .buffering, .reconnecting:
            return true
        default:
            return false
        }
    }

    var isRecordingSessionActive: Bool {
        switch self {
        case .recording, .recordingPaused, .recordingReconnecting, .finalizingRecording:
            return true
        default:
            return false
        }
    }

    var isActivelyRecording: Bool {
        if case .recording = self { return true }
        return false
    }

    var isRecordingPaused: Bool {
        if case .recordingPaused = self { return true }
        return false
    }

    var activeRecordingElapsedSeconds: Double? {
        switch self {
        case .recording(let elapsed, _),
             .recordingPaused(let elapsed, _),
             .recordingReconnecting(_, _, let elapsed, _):
            return elapsed
        default:
            return nil
        }
    }

    var activeRecordingFileBytes: Int64? {
        switch self {
        case .recording(_, let bytes),
             .recordingPaused(_, let bytes),
             .recordingReconnecting(_, _, _, let bytes):
            return bytes
        default:
            return nil
        }
    }
}

enum RecordingStopReason: Equatable, Sendable {
    case userRequested
    case modeSwitch
    case appQuit
    case lowDiskSpace
    case privacyLockClosed
    case streamInterrupted(String)
    case fatalWriteError(String)
}

private final class LiveMicControlBox: @unchecked Sendable {
    private let lock = NSLock()
    private var gain: Double = 1.0
    private var isMuted: Bool = false

    func update(gain: Double, isMuted: Bool) {
        lock.lock()
        self.gain = gain
        self.isMuted = isMuted
        lock.unlock()
    }

    func currentGain() -> Double {
        lock.lock()
        defer { lock.unlock() }
        return gain
    }

    func currentMuted() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return isMuted
    }
}

// MARK: - Non-Isolated Stream Callback Relay

private final class StreamPipelineRelay: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    let sink: any CaptureSink
    let replayRingBuffer: ReplayRingBuffer?
    let recordingWriter: StreamingRecordingWriter?
    let encoder: VideoEncoder

    private let pauseLock = NSLock()
    private var _isPaused: Bool = false
    private weak var activeStream: SCStream?
    private let onStreamStopped: @Sendable (SCStream, Error?) -> Void

    init(
        sink: any CaptureSink,
        replayRingBuffer: ReplayRingBuffer? = nil,
        recordingWriter: StreamingRecordingWriter? = nil,
        encoder: VideoEncoder,
        onStreamStopped: @escaping @Sendable (SCStream, Error?) -> Void
    ) {
        self.sink = sink
        self.replayRingBuffer = replayRingBuffer
        self.recordingWriter = recordingWriter
        self.encoder = encoder
        self.onStreamStopped = onStreamStopped
        super.init()
    }

    func setActiveStream(_ stream: SCStream?) {
        pauseLock.lock()
        activeStream = stream
        pauseLock.unlock()
    }

    func setPaused(_ paused: Bool) {
        pauseLock.lock()
        _isPaused = paused
        pauseLock.unlock()
        encoder.setKeepalivePaused(paused)
    }

    private func shouldProcessSample(from sourceStream: SCStream) -> Bool {
        pauseLock.lock()
        let allowed = !_isPaused && (activeStream == nil || activeStream === sourceStream)
        pauseLock.unlock()
        return allowed
    }

    func stream(
        _ stream: SCStream,
        didOutputSampleBuffer sampleBuffer: CMSampleBuffer,
        of type: SCStreamOutputType
    ) {
        guard shouldProcessSample(from: stream) else { return }
        guard CMSampleBufferIsValid(sampleBuffer) else { return }

        if type == .screen {
            handleVideoSample(sampleBuffer)
        } else if type == .audio {
            handleAudioSample(sampleBuffer)
        }
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        onStreamStopped(stream, error)
    }

    private func handleVideoSample(_ sampleBuffer: CMSampleBuffer) {
        guard let attachments = CMSampleBufferGetSampleAttachmentsArray(
            sampleBuffer,
            createIfNecessary: false
        ) as? [NSDictionary],
              let first = attachments.first,
              let rawStatus = first[SCStreamFrameInfo.status.rawValue] as? Int,
              let frameStatus = SCFrameStatus(rawValue: rawStatus),
              frameStatus == .complete else {
            return
        }

        guard let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else {
            return
        }

        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        try? encoder.ingestLivePixelBuffer(pixelBuffer, presentationTimeStamp: pts)
    }

    private func handleAudioSample(_ sampleBuffer: CMSampleBuffer) {
        guard let extracted = AudioSampleExtractor.extractStereoInt16(from: sampleBuffer) else {
            return
        }
        sink.appendSystemAudio(extracted.chunk)
    }
}

private final class CoordinatorTaskBag: @unchecked Sendable {
    var statsTask: Task<Void, Never>?
    var privacyRefreshTask: Task<Void, Never>?
    var privacyRecheckTask: Task<Void, Never>?
    var recoveryTask: Task<Void, Never>?
    var launchObserver: AnyObject?
    var terminateObserver: AnyObject?
    var wakeObserver: AnyObject?
    var screensDidSleepObserver: AnyObject?
    var screensDidWakeObserver: AnyObject?
    var screenParamsObserver: AnyObject?
    weak var workspaceNotificationCenter: NotificationCenter?
    weak var defaultNotificationCenter: NotificationCenter?

    deinit {
        statsTask?.cancel()
        privacyRefreshTask?.cancel()
        privacyRecheckTask?.cancel()
        recoveryTask?.cancel()
        if let center = workspaceNotificationCenter {
            if let launchObserver {
                center.removeObserver(launchObserver)
            }
            if let terminateObserver {
                center.removeObserver(terminateObserver)
            }
            if let wakeObserver {
                center.removeObserver(wakeObserver)
            }
            if let screensDidSleepObserver {
                center.removeObserver(screensDidSleepObserver)
            }
            if let screensDidWakeObserver {
                center.removeObserver(screensDidWakeObserver)
            }
        }
        if let center = defaultNotificationCenter, let screenParamsObserver {
            center.removeObserver(screenParamsObserver)
        }
    }
}

// MARK: - CaptureCoordinator

@MainActor
final class CaptureCoordinator: ObservableObject {
    @Published private(set) var state: CaptureState = .idle
    @Published private(set) var availableDisplays: [SCDisplay] = []
    @Published private(set) var availableWindows: [SCWindow] = []
    @Published private(set) var activeTarget: CaptureTarget?
    @Published private(set) var activePixelDimensions: (width: Int, height: Int)?
    @Published private(set) var isPaused: Bool = false
    @Published private(set) var isSaving: Bool = false
    @Published private(set) var lastSavedURL: URL?
    @Published private(set) var activeRecordingURL: URL?
    @Published private(set) var availableDiskBytes: Int64?
    @Published private(set) var activeCaptureSummary: String = ""
    @Published private(set) var installLocationIssue: AppInstallLocationIssue = .none
    @Published private(set) var bundleReplacedOnDisk: Bool = false
    @Published private(set) var didPerformStaleTCCAutoReset: Bool = false

    var onRecordingAutoFinalized: ((URL?, RecordingStopEvent) -> Void)?

    var hasSavableBuffer: Bool {
        relay?.replayRingBuffer != nil
    }

    private static let audioLogger = Logger(subsystem: "io.malachiteore.backbuffer", category: "AudioCapture")
    private static let diskSpacePollIntervalSeconds: TimeInterval = 2.0

    let microphoneEngine = MicrophoneCaptureEngine()
    let permissionManager = ScreenCapturePermissionManager()
    private let audioRouteMonitor = SystemAudioRouteMonitor()
    private let liveMicControlBox = LiveMicControlBox()

    private let videoQueue = DispatchQueue(label: "io.malachiteore.backbuffer.capture.video", qos: .userInteractive)
    private let audioQueue = DispatchQueue(label: "io.malachiteore.backbuffer.capture.audio", qos: .userInteractive)

    private var stream: SCStream?
    private var relay: StreamPipelineRelay?
    private let taskBag = CoordinatorTaskBag()
    private var currentSettings: CaptureSettings?
    private var lastRequestedTarget: CaptureTarget?
    private var isMicPreviewMonitoringActive: Bool = false
    private var isRefreshingAudioRoute: Bool = false
    private var pendingAudioRouteRefresh: OutputAudioRouteSnapshot?
    private var lastDiskCheckUptime: TimeInterval = 0
    private var activeFinalizationTask: Task<URL?, Error>?
    private var wasUserPausedBeforeReconnect: Bool = false
    private var lastAppliedPrivacyFilterSignature: PrivacyFilterSignature?
    private var privacyLossTracker = RecordingPrivacyLossTracker(requiredConsecutiveMisses: 2)
    private var lowDiskGuardTracker = LowDiskGuardTracker(
        minimumFreeBytes: ClipLibraryStore.minimumRecordingFreeSpaceBytes,
        requiredConsecutiveLowReadings: 2
    )
    private var isDisplaySleeping: Bool = false
    private var pausedForDisplaySleep: Bool = false

    private enum PrivacyFilterResolution {
        case ready(filter: SCContentFilter, summary: String, signature: PrivacyFilterSignature)
        case awaiting(allowedCount: Int, summary: String)
    }

    init() {
        refreshBundleDiagnostics()
    }

    func refreshBundleDiagnostics() {
        installLocationIssue = permissionManager.currentInstallIssue()
        bundleReplacedOnDisk = permissionManager.hasOnDiskBundleChangedSinceLaunch()
    }

    func attemptOneTimeStalePermissionRecovery(
        settingsStore: SettingsStore,
        hasExistingClips: Bool
    ) async -> Bool {
        refreshBundleDiagnostics()

        let currentHash = permissionManager.launchExecutableHash
        let decision = ScreenCaptureDiagnostics.evaluateStaleTCCAutoReset(
            installIssue: installLocationIssue,
            currentExecutableHash: currentHash,
            lastAuthorizedExecutableHash: settingsStore.lastAuthorizedExecutableHash(),
            lastAutoResetExecutableHash: settingsStore.lastAutoResetExecutableHash(),
            hasPriorUsageEvidence: hasExistingClips || settingsStore.hasPersistedSettings
        )

        guard decision == .autoResetOnce, let currentHash else {
            return false
        }

        // Persist the auto-reset marker before running tccutil so a repeated denial cannot loop.
        settingsStore.setLastAutoResetExecutableHash(currentHash)
        didPerformStaleTCCAutoReset = true
        _ = permissionManager.runTCCReset()
        _ = permissionManager.runMicrophoneTCCReset()
        _ = CGRequestScreenCaptureAccess()
        return true
    }

    func hasScreenCapturePermission() -> Bool {
        CGPreflightScreenCaptureAccess()
    }

    func requestScreenCapturePermission() {
        permissionManager.openSystemSettingsScreenCapture(triggerPrompt: true)
    }

    @discardableResult
    func availableTargets() async throws -> (displays: [SCDisplay], windows: [SCWindow]) {
        refreshBundleDiagnostics()

        do {
            let content = try await SCShareableContent.excludingDesktopWindows(
                false,
                onScreenWindowsOnly: false
            )
            let ownPID = ProcessInfo.processInfo.processIdentifier
            let ownBundleID = Bundle.main.bundleIdentifier?.lowercased()
            let filteredWindows = content.windows.filter { window in
                guard window.windowLayer == 0 else { return false }
                guard window.frame.width >= 200, window.frame.height >= 150 else { return false }
                guard let app = window.owningApplication else { return false }
                if app.processID == ownPID { return false }
                let lowerBundle = app.bundleIdentifier.lowercased()
                if let ownBundleID, lowerBundle == ownBundleID {
                    return false
                }
                if lowerBundle == "com.apple.dock"
                    || lowerBundle == "com.apple.windowmanager"
                    || lowerBundle == "com.apple.controlcenter"
                    || lowerBundle == "com.apple.windowserver"
                    || lowerBundle == "com.apple.wallpaper.agent" {
                    return false
                }
                return true
            }
            availableDisplays = content.displays
            availableWindows = filteredWindows
            if state == .permissionDenied {
                state = (currentSettings?.captureMode == .record) ? .recordIdle : .idle
            }
            didPerformStaleTCCAutoReset = false
            return (content.displays, filteredWindows)
        } catch {
            if Self.isPermissionError(error) {
                state = .permissionDenied
                throw BackbufferError.screenRecordingPermissionDenied
            }
            throw BackbufferError.captureStartFailed(error.localizedDescription)
        }
    }

    func startCapture(target: CaptureTarget, settings: CaptureSettings) async throws {
        refreshBundleDiagnostics()
        ensureWorkspaceObserversInstalled()
        await tearDownActivePipeline(clearLastTarget: false, preserveAwaitingState: false)

        lastRequestedTarget = target
        currentSettings = settings
        liveMicControlBox.update(
            gain: settings.clampedMicrophoneGain(),
            isMuted: settings.isMicrophoneMuted
        )

        let shareable: SCShareableContent
        do {
            shareable = try await SCShareableContent.excludingDesktopWindows(
                false,
                onScreenWindowsOnly: false
            )
            availableDisplays = shareable.displays
        } catch {
            if Self.isPermissionError(error) {
                state = .permissionDenied
                activeCaptureSummary = ""
                throw BackbufferError.screenRecordingPermissionDenied
            }
            state = .error(error.localizedDescription)
            activeCaptureSummary = ""
            throw BackbufferError.captureStartFailed(error.localizedDescription)
        }

        let filter: SCContentFilter
        let summary: String
        let filterSignature: PrivacyFilterSignature
        switch resolvePrivacyFilter(for: target, settings: settings, shareable: shareable) {
        case .ready(let resolvedFilter, let resolvedSummary, let resolvedSignature):
            filter = resolvedFilter
            summary = resolvedSummary
            filterSignature = resolvedSignature
        case .awaiting(let allowedCount, let awaitingSummary):
            activeTarget = target
            activePixelDimensions = nil
            isPaused = false
            activeCaptureSummary = awaitingSummary
            state = .awaitingAllowedApps(allowedCount: allowedCount)
            if !microphoneEngine.isPreviewMeterOnly {
                microphoneEngine.stop()
            }
            throw BackbufferError.noAllowedAppsSelected
        }

        let scale = resolvePointPixelScale(for: target, filter: filter)
        let logical = target.logicalSize
        let dims = CaptureDimensionCalculator.computeTargetDimensions(
            logicalWidth: logical.width,
            logicalHeight: logical.height,
            pointPixelScale: scale,
            cap: settings.resolutionCap
        )

        let pixelSize = CGSize(width: CGFloat(dims.width), height: CGFloat(dims.height))
        let bitrates = SettingsStore.bitratePair(
            for: settings.quality,
            resolutionCap: settings.resolutionCap,
            fps: settings.fps,
            targetPixelSize: pixelSize
        )

        let ringBuffer = ReplayRingBuffer(
            maxBufferSeconds: settings.bufferDuration.seconds,
            headroomSeconds: 2.0
        )

        let encoder = try VideoEncoder(
            width: dims.width,
            height: dims.height,
            codec: settings.codec,
            bitrateBps: bitrates.videoBps,
            fps: settings.fps.rawValue,
            maxKeyframeIntervalSeconds: 1.0,
            enableCFRKeepalive: true,
            onPacket: { packet in
                ringBuffer.appendVideo(packet)
            },
            onError: { [weak self] encoderError in
                Task { @MainActor [weak self] in
                    self?.state = .error(encoderError.localizedDescription)
                }
            }
        )

        let newRelay = StreamPipelineRelay(
            sink: ringBuffer,
            replayRingBuffer: ringBuffer,
            recordingWriter: nil,
            encoder: encoder,
            onStreamStopped: { [weak self] stoppedStream, error in
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    await self.handleUnexpectedStreamStop(stream: stoppedStream, error: error)
                }
            }
        )

        let config = Self.makeStreamConfiguration(dimensions: dims, fps: settings.fps)

        let newStream = SCStream(filter: filter, configuration: config, delegate: newRelay)
        newRelay.setActiveStream(newStream)

        do {
            try newStream.addStreamOutput(newRelay, type: .screen, sampleHandlerQueue: videoQueue)
            try newStream.addStreamOutput(newRelay, type: .audio, sampleHandlerQueue: audioQueue)
            try await newStream.startCapture()
        } catch {
            newRelay.setActiveStream(nil)
            encoder.invalidate()
            if Self.isPermissionError(error) {
                state = .permissionDenied
                activeCaptureSummary = ""
                throw BackbufferError.screenRecordingPermissionDenied
            }
            state = .error(error.localizedDescription)
            activeCaptureSummary = ""
            throw BackbufferError.captureStartFailed(error.localizedDescription)
        }

        self.stream = newStream
        self.relay = newRelay
        self.activeTarget = target
        self.activePixelDimensions = dims
        self.currentSettings = settings
        self.isPaused = false
        self.activeRecordingURL = nil
        self.didPerformStaleTCCAutoReset = false
        self.activeCaptureSummary = summary
        self.lastAppliedPrivacyFilterSignature = filterSignature
        self.pausedForDisplaySleep = false
        self.state = .buffering(secondsBuffered: 0, estimatedRAMBytes: 0)

        startStatsPolling()
        audioRouteMonitor.start { [weak self] route in
            Task { @MainActor [weak self] in
                await self?.refreshStreamForAudioRouteChange(route)
            }
        }
        await applyMicrophoneSettings(settings)
    }

    func enterRecordIdleMode(settings: CaptureSettings? = nil) async {
        if let settings {
            currentSettings = settings
            liveMicControlBox.update(
                gain: settings.clampedMicrophoneGain(),
                isMuted: settings.isMicrophoneMuted
            )
        }

        if state.isRecordingSessionActive {
            return
        }

        await tearDownActivePipeline(
            clearLastTarget: false,
            preserveAwaitingState: false,
            targetIdleState: .recordIdle
        )
        if state != .permissionDenied {
            state = .recordIdle
        }
        activeCaptureSummary = "Ready to record"
        refreshAvailableDiskSpace(for: settings ?? currentSettings)
    }

    func startRecording(
        target: CaptureTarget,
        settings: CaptureSettings,
        libraryStore: ClipLibraryStore,
        audioBitrateBps: Int = 160_000
    ) async throws {
        if state.isRecordingSessionActive || relay?.recordingWriter != nil || activeFinalizationTask != nil {
            throw BackbufferError.recordingAlreadyActive
        }

        refreshBundleDiagnostics()
        ensureWorkspaceObserversInstalled()
        try libraryStore.ensureDirectoriesExist()

        let freeBytes = ClipLibraryStore.availableDiskSpaceBytes(at: settings.recordingsDirectoryURL)
        availableDiskBytes = freeBytes
        if let freeBytes, freeBytes < ClipLibraryStore.minimumRecordingFreeSpaceBytes {
            throw BackbufferError.insufficientDiskSpace(
                availableBytes: freeBytes,
                requiredBytes: ClipLibraryStore.minimumRecordingFreeSpaceBytes
            )
        }

        await tearDownActivePipeline(
            clearLastTarget: false,
            preserveAwaitingState: false,
            targetIdleState: .recordIdle
        )

        lastRequestedTarget = target
        currentSettings = settings
        liveMicControlBox.update(
            gain: settings.clampedMicrophoneGain(),
            isMuted: settings.isMicrophoneMuted
        )

        let shareable: SCShareableContent
        do {
            shareable = try await SCShareableContent.excludingDesktopWindows(
                false,
                onScreenWindowsOnly: false
            )
            availableDisplays = shareable.displays
        } catch {
            if Self.isPermissionError(error) {
                state = .permissionDenied
                activeCaptureSummary = ""
                throw BackbufferError.screenRecordingPermissionDenied
            }
            state = .recordIdle
            activeCaptureSummary = ""
            throw BackbufferError.captureStartFailed(error.localizedDescription)
        }

        // Privacy Lock Option 1: Explicit Start only — stay in .recordIdle and NEVER auto-arm.
        let filter: SCContentFilter
        let summary: String
        let filterSignature: PrivacyFilterSignature
        switch resolvePrivacyFilter(for: target, settings: settings, shareable: shareable) {
        case .ready(let resolvedFilter, let resolvedSummary, let resolvedSignature):
            filter = resolvedFilter
            summary = resolvedSummary
            filterSignature = resolvedSignature
        case .awaiting(_, let awaitingSummary):
            activeTarget = target
            activePixelDimensions = nil
            isPaused = false
            activeCaptureSummary = awaitingSummary
            state = .recordIdle
            syncMicrophonePreviewStateWhenInactive()
            throw BackbufferError.noAllowedAppsSelected
        }

        let scale = resolvePointPixelScale(for: target, filter: filter)
        let logical = target.logicalSize
        let dims = CaptureDimensionCalculator.computeTargetDimensions(
            logicalWidth: logical.width,
            logicalHeight: logical.height,
            pointPixelScale: scale,
            cap: settings.resolutionCap
        )

        let pixelSize = CGSize(width: CGFloat(dims.width), height: CGFloat(dims.height))
        let bitrates = SettingsStore.bitratePair(
            for: settings.quality,
            resolutionCap: settings.resolutionCap,
            fps: settings.fps,
            targetPixelSize: pixelSize
        )

        let outputURL = libraryStore.nextRecordingURL(for: Date())
        let micControl = liveMicControlBox
        let includeSeparateStems = settings.recordMicrophone && settings.separateAudioTracksInMaster
        let writer = StreamingRecordingWriter(
            outputURL: outputURL,
            audioBitrateBps: audioBitrateBps,
            recordMicrophone: settings.recordMicrophone,
            includeSeparateStems: includeSeparateStems,
            micGainProvider: { micControl.currentGain() },
            micMutedProvider: { micControl.currentMuted() },
            onFatalWriteError: { [weak self] writeError in
                Task { @MainActor [weak self] in
                    await self?.handleFatalRecordingWriteError(writeError)
                }
            }
        )

        let encoder: VideoEncoder
        do {
            encoder = try VideoEncoder(
                width: dims.width,
                height: dims.height,
                codec: settings.codec,
                bitrateBps: bitrates.videoBps,
                fps: settings.fps.rawValue,
                maxKeyframeIntervalSeconds: 1.0,
                enableCFRKeepalive: true,
                onPacket: { packet in
                    writer.appendVideo(packet)
                },
                onError: { [weak self] encoderError in
                    Task { @MainActor [weak self] in
                        await self?.handleFatalRecordingWriteError(encoderError)
                    }
                }
            )
        } catch {
            writer.cancel()
            state = .recordIdle
            throw error
        }

        let newRelay = StreamPipelineRelay(
            sink: writer,
            replayRingBuffer: nil,
            recordingWriter: writer,
            encoder: encoder,
            onStreamStopped: { [weak self] stoppedStream, error in
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    await self.handleUnexpectedStreamStop(stream: stoppedStream, error: error)
                }
            }
        )

        let config = Self.makeStreamConfiguration(dimensions: dims, fps: settings.fps)
        let newStream = SCStream(filter: filter, configuration: config, delegate: newRelay)
        newRelay.setActiveStream(newStream)

        do {
            try newStream.addStreamOutput(newRelay, type: .screen, sampleHandlerQueue: videoQueue)
            try newStream.addStreamOutput(newRelay, type: .audio, sampleHandlerQueue: audioQueue)
            try await newStream.startCapture()
        } catch {
            newRelay.setActiveStream(nil)
            encoder.invalidate()
            writer.cancel()
            activeRecordingURL = nil
            if Self.isPermissionError(error) {
                state = .permissionDenied
                activeCaptureSummary = ""
                throw BackbufferError.screenRecordingPermissionDenied
            }
            state = .recordIdle
            activeCaptureSummary = ""
            throw BackbufferError.captureStartFailed(error.localizedDescription)
        }

        self.stream = newStream
        self.relay = newRelay
        self.activeTarget = target
        self.activePixelDimensions = dims
        self.currentSettings = settings
        self.isPaused = false
        self.wasUserPausedBeforeReconnect = false
        self.activeRecordingURL = outputURL
        self.didPerformStaleTCCAutoReset = false
        self.activeCaptureSummary = summary
        self.lastAppliedPrivacyFilterSignature = filterSignature
        self.privacyLossTracker.reset()
        self.lowDiskGuardTracker.reset()
        self.lastDiskCheckUptime = ProcessInfo.processInfo.systemUptime
        self.state = .recording(elapsedSeconds: 0, fileBytes: 0)

        RecordingEventLog.shared.append(
            event: "recording_start",
            detail: "target=\(target.title) dims=\(dims.width)x\(dims.height) fps=\(settings.fps.rawValue) codec=\(settings.codec.rawValue) privacy=\(settings.privacyMode.rawValue) allowedCount=\(settings.allowedAppBundleIDs.count) mic=\(settings.recordMicrophone)",
            filename: outputURL.lastPathComponent
        )

        startStatsPolling()
        audioRouteMonitor.start { [weak self] route in
            Task { @MainActor [weak self] in
                await self?.refreshStreamForAudioRouteChange(route)
            }
        }
        await applyMicrophoneSettings(settings)
    }

    func pauseRecording() {
        guard let relay, let writer = relay.recordingWriter, !isPaused else { return }
        guard case .recording = state else { return }
        let nowHost = CMClockGetTime(CMClockGetHostTimeClock())
        isPaused = true
        relay.setPaused(true)
        writer.pause(at: nowHost)
        let stats = writer.currentStats(at: nowHost)
        state = .recordingPaused(elapsedSeconds: stats.elapsedSeconds, fileBytes: stats.fileBytes)
        syncMicrophonePreviewStateWhenInactive()
    }

    func resumeRecording() {
        guard let relay, let writer = relay.recordingWriter, isPaused else { return }
        guard case .recordingPaused = state else { return }
        let nowHost = CMClockGetTime(CMClockGetHostTimeClock())
        writer.resume(at: nowHost)
        relay.encoder.requestImmediateKeyframe()
        isPaused = false
        relay.setPaused(false)
        let stats = writer.currentStats(at: nowHost)
        state = .recording(elapsedSeconds: stats.elapsedSeconds, fileBytes: stats.fileBytes)
        if let settings = currentSettings {
            Task { @MainActor [weak self] in
                await self?.applyMicrophoneSettings(settings)
            }
        }
    }

    @discardableResult
    func stopRecording(reason: RecordingStopReason = .userRequested) async throws -> URL? {
        if let existingTask = activeFinalizationTask {
            return try await existingTask.value
        }

        guard let existingRelay = relay, let writer = existingRelay.recordingWriter else {
            return nil
        }

        let task = Task<URL?, Error> { @MainActor [self] in
            self.audioRouteMonitor.stop()
            self.pendingAudioRouteRefresh = nil
            self.taskBag.recoveryTask?.cancel()
            self.taskBag.recoveryTask = nil
            self.taskBag.statsTask?.cancel()
            self.taskBag.statsTask = nil
            self.taskBag.privacyRefreshTask?.cancel()
            self.taskBag.privacyRefreshTask = nil
            self.taskBag.privacyRecheckTask?.cancel()
            self.taskBag.privacyRecheckTask = nil
            self.privacyLossTracker.reset()
            self.lowDiskGuardTracker.reset()
            self.lastAppliedPrivacyFilterSignature = nil

            let oldStream = self.stream
            self.stream = nil
            self.relay = nil
            self.activePixelDimensions = nil
            self.isPaused = false
            self.wasUserPausedBeforeReconnect = false
            existingRelay.setActiveStream(nil)
            existingRelay.setPaused(true)
            self.state = .finalizingRecording

            self.syncMicrophonePreviewStateWhenInactive()

            if let oldStream {
                try? await oldStream.stopCapture()
            }

            try? existingRelay.encoder.flush()
            existingRelay.encoder.invalidate()

            do {
                let result = try await writer.finish()
                self.activeRecordingURL = nil
                if self.state != .permissionDenied {
                    self.state = (self.currentSettings?.captureMode == .record) ? .recordIdle : .idle
                }
                self.activeCaptureSummary = (self.currentSettings?.captureMode == .record) ? "Ready to record" : ""
                self.refreshAvailableDiskSpace(for: self.currentSettings)

                let savedURL: URL?
                let durationSec: Double
                let fileBytes: Int64
                switch result {
                case .saved(let url, let duration, let bytes):
                    self.lastSavedURL = url
                    savedURL = url
                    durationSec = duration
                    fileBytes = bytes
                case .cancelledEmpty:
                    savedURL = nil
                    durationSec = 0
                    fileBytes = 0
                }

                let stopEvent = Self.recordingStopEvent(for: reason, savedURL: savedURL, finishError: nil)
                let logDetail = "reason=\(stopEvent.reasonCode) duration=\(String(format: "%.1fs", durationSec)) bytes=\(fileBytes) msg=\(stopEvent.userMessage)"
                if stopEvent.wasAutomatic {
                    Self.audioLogger.warning("Recording auto-stopped: \(logDetail, privacy: .public)")
                } else {
                    Self.audioLogger.info("Recording stopped: \(logDetail, privacy: .public)")
                }
                RecordingEventLog.shared.append(
                    event: stopEvent.wasAutomatic ? "recording_auto_stop" : "recording_stop",
                    detail: logDetail,
                    filename: savedURL?.lastPathComponent
                )

                if stopEvent.wasAutomatic {
                    self.onRecordingAutoFinalized?(savedURL, stopEvent)
                }
                return savedURL
            } catch {
                self.activeRecordingURL = nil
                if self.state != .permissionDenied {
                    self.state = (self.currentSettings?.captureMode == .record) ? .recordIdle : .idle
                }
                self.activeCaptureSummary = (self.currentSettings?.captureMode == .record) ? "Ready to record" : ""
                self.refreshAvailableDiskSpace(for: self.currentSettings)

                let stopEvent = Self.recordingStopEvent(for: reason, savedURL: nil, finishError: error)
                let logDetail = "reason=\(stopEvent.reasonCode) error=\(error.localizedDescription)"
                Self.audioLogger.error("Recording stop failed: \(logDetail, privacy: .public)")
                RecordingEventLog.shared.append(
                    event: "recording_stop_error",
                    detail: logDetail
                )

                if stopEvent.wasAutomatic {
                    self.onRecordingAutoFinalized?(nil, stopEvent)
                }
                throw error
            }
        }

        activeFinalizationTask = task
        defer { activeFinalizationTask = nil }
        return try await task.value
    }

    func refreshAvailableDiskSpace(for settings: CaptureSettings? = nil) {
        let resolvedSettings = settings ?? currentSettings ?? .default
        availableDiskBytes = ClipLibraryStore.availableDiskSpaceBytes(at: resolvedSettings.recordingsDirectoryURL)
    }

    func stopCapture() async {
        if relay?.recordingWriter != nil {
            _ = try? await stopRecording(reason: .userRequested)
            activeTarget = nil
            lastRequestedTarget = nil
            activeCaptureSummary = ""
            return
        }
        await tearDownActivePipeline(clearLastTarget: true, preserveAwaitingState: false)
    }

    func pauseBuffering() {
        guard let relay, relay.replayRingBuffer != nil, !isPaused else { return }
        isPaused = true
        relay.setPaused(true)
        state = .paused
        syncMicrophonePreviewStateWhenInactive()
    }

    func resumeBuffering() {
        guard let relay, let ringBuffer = relay.replayRingBuffer, isPaused else { return }
        isPaused = false
        relay.setPaused(false)
        let stats = ringBuffer.currentStats()
        state = .buffering(
            secondsBuffered: stats.bufferedSeconds,
            estimatedRAMBytes: Int64(stats.estimatedBytes)
        )
        if let settings = currentSettings {
            Task { @MainActor [weak self] in
                await self?.applyMicrophoneSettings(settings)
            }
        }
    }

    func updateBufferDurationIfActive(_ duration: BufferDurationOption) {
        relay?.replayRingBuffer?.updateMaxBufferSeconds(duration.seconds)
        currentSettings?.bufferDuration = duration
    }

    func applyPrivacySettings(_ settings: CaptureSettings) async {
        ensureWorkspaceObserversInstalled()
        currentSettings = settings
        await refreshActivePrivacyFilter()
    }

    func setMicrophonePreviewMonitoring(_ active: Bool, settings: CaptureSettings) async {
        isMicPreviewMonitoringActive = active
        await applyMicrophoneSettings(settings)
    }

    func applyMicrophoneSettings(_ settings: CaptureSettings) async {
        currentSettings = settings
        liveMicControlBox.update(
            gain: settings.clampedMicrophoneGain(),
            isMuted: settings.isMicrophoneMuted
        )

        guard settings.recordMicrophone else {
            microphoneEngine.stop()
            return
        }

        let hasActiveSink = (!isPaused && relay != nil)
        guard hasActiveSink || isMicPreviewMonitoringActive else {
            microphoneEngine.stop()
            return
        }

        let wantPreviewOnly = !hasActiveSink
        let targetSink: (any CaptureSink)? = hasActiveSink ? relay?.sink : nil

        let normalizedDeviceID: String? = (
            settings.selectedMicrophoneID == nil
            || settings.selectedMicrophoneID == MicrophoneDeviceOption.systemDefaultID
            || settings.selectedMicrophoneID?.isEmpty == true
        ) ? nil : settings.selectedMicrophoneID

        if microphoneEngine.isRunning,
           microphoneEngine.activeDeviceID == normalizedDeviceID {
            microphoneEngine.updateOutputTarget(
                audioSink: targetSink,
                enablePreviewMeterOnly: wantPreviewOnly,
                isMuted: settings.isMicrophoneMuted
            )
            return
        }

        do {
            try await microphoneEngine.start(
                deviceID: normalizedDeviceID,
                isMuted: settings.isMicrophoneMuted,
                audioSink: targetSink,
                enablePreviewMeterOnly: wantPreviewOnly
            )
        } catch {
            // Preserve microphoneEngine.lastErrorMessage for Settings & Menu Bar recovery banners.
        }
    }

    func saveCurrentBuffer(
        libraryStore: ClipLibraryStore,
        activeCap: ShareCapOption,
        audioBitrateBps: Int = 160_000
    ) async throws -> URL {
        _ = activeCap
        guard let relay, let ringBuffer = relay.replayRingBuffer else {
            throw BackbufferError.emptyBuffer
        }

        isSaving = true
        defer { isSaving = false }

        let snapshot = ringBuffer.snapshotWithMic(includeOverlappingAudio: true)
        let sortedVideo = snapshot.video
            .filter { $0.pts.isNumeric }
            .sorted { CMTimeCompare($0.pts, $1.pts) < 0 }

        guard let firstKeyframeIdx = sortedVideo.firstIndex(where: { $0.isKeyframe }),
              let lastVideo = sortedVideo.last else {
            throw BackbufferError.emptyBuffer
        }

        let originPTS = sortedVideo[firstKeyframeIdx].pts
        let endPTS: CMTime
        if lastVideo.duration.isNumeric && CMTimeCompare(lastVideo.duration, .zero) > 0 {
            endPTS = CMTimeAdd(lastVideo.pts, lastVideo.duration)
        } else {
            endPTS = lastVideo.pts
        }

        let activeSettings = currentSettings ?? .default
        let audioTracks = try AudioPCMTrackMixer.buildAudioTracks(
            systemChunks: snapshot.systemAudio,
            micChunks: snapshot.micAudio,
            originPTS: originPTS,
            endPTS: endPTS,
            micGain: activeSettings.clampedMicrophoneGain(),
            aacBitrateBps: audioBitrateBps,
            includeSeparateStems: activeSettings.separateAudioTracksInMaster
        )

        try libraryStore.ensureDirectoriesExist()
        let outputURL = libraryStore.nextMasterURL(for: Date())

        try await ClipMuxer.writeMP4(
            videoPackets: snapshot.video,
            audioTracks: audioTracks,
            to: outputURL
        )

        lastSavedURL = outputURL
        return outputURL
    }

    // MARK: - Helpers

    private func tearDownActivePipeline(
        clearLastTarget: Bool,
        preserveAwaitingState: Bool,
        targetIdleState: CaptureState = .idle
    ) async {
        audioRouteMonitor.stop()
        pendingAudioRouteRefresh = nil
        taskBag.recoveryTask?.cancel()
        taskBag.recoveryTask = nil
        taskBag.statsTask?.cancel()
        taskBag.statsTask = nil
        taskBag.privacyRecheckTask?.cancel()
        taskBag.privacyRecheckTask = nil
        privacyLossTracker.reset()
        lowDiskGuardTracker.reset()
        lastAppliedPrivacyFilterSignature = nil
        pausedForDisplaySleep = false
        if clearLastTarget {
            taskBag.privacyRefreshTask?.cancel()
            taskBag.privacyRefreshTask = nil
            lastRequestedTarget = nil
        }

        let oldStream = stream
        let oldRelay = relay
        stream = nil
        relay = nil
        oldRelay?.setActiveStream(nil)
        activePixelDimensions = nil
        isPaused = false
        wasUserPausedBeforeReconnect = false
        activeRecordingURL = nil

        syncMicrophonePreviewStateWhenInactive()

        if let oldStream {
            try? await oldStream.stopCapture()
        }
        oldRelay?.encoder.invalidate()
        oldRelay?.replayRingBuffer?.clear()
        oldRelay?.recordingWriter?.cancel()

        if clearLastTarget {
            activeTarget = nil
            activeCaptureSummary = ""
        }

        if !preserveAwaitingState && state != .permissionDenied {
            state = targetIdleState
        }
    }

    private func ensureWorkspaceObserversInstalled() {
        guard taskBag.launchObserver == nil, taskBag.terminateObserver == nil else { return }

        let center = NSWorkspace.shared.notificationCenter
        taskBag.workspaceNotificationCenter = center

        taskBag.launchObserver = center.addObserver(
            forName: NSWorkspace.didLaunchApplicationNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.schedulePrivacyRefresh(followUpRetry: true)
            }
        } as AnyObject?

        taskBag.terminateObserver = center.addObserver(
            forName: NSWorkspace.didTerminateApplicationNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.schedulePrivacyRefresh(followUpRetry: false)
            }
        } as AnyObject?

        taskBag.wakeObserver = center.addObserver(
            forName: NSWorkspace.didWakeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.isDisplaySleeping = false
                await self?.recoverAfterSystemWakeOrDisplayChange()
            }
        } as AnyObject?

        taskBag.screensDidSleepObserver = center.addObserver(
            forName: NSWorkspace.screensDidSleepNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                await self?.handleScreensDidSleep()
            }
        } as AnyObject?

        taskBag.screensDidWakeObserver = center.addObserver(
            forName: NSWorkspace.screensDidWakeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                await self?.handleScreensDidWake()
            }
        } as AnyObject?

        let appCenter = NotificationCenter.default
        taskBag.defaultNotificationCenter = appCenter
        taskBag.screenParamsObserver = appCenter.addObserver(
            forName: NSApplication.didChangeScreenParametersNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                await self?.recoverAfterSystemWakeOrDisplayChange()
            }
        } as AnyObject?
    }

    private func handleScreensDidSleep() async {
        isDisplaySleeping = true

        // In Replay mode, cleanly pause capture while the screen sleeps so macOS does not
        // repeatedly fire SCStreamError -3821 every 5 minutes against an asleep display.
        guard currentSettings?.captureMode != .record,
              relay?.recordingWriter == nil,
              let existingRelay = relay,
              !isPaused else {
            return
        }

        pausedForDisplaySleep = true
        taskBag.recoveryTask?.cancel()
        taskBag.recoveryTask = nil
        existingRelay.setActiveStream(nil)
        existingRelay.setPaused(true)
        isPaused = true
        if let activeStream = stream {
            stream = nil
            try? await activeStream.stopCapture()
        }
        state = .paused
        syncMicrophonePreviewStateWhenInactive()
        Self.audioLogger.info("Display went to sleep — paused Replay SCStream cleanly until wake.")
    }

    private func handleScreensDidWake() async {
        isDisplaySleeping = false
        if pausedForDisplaySleep {
            pausedForDisplaySleep = false
            guard currentSettings?.captureMode != .record,
                  let target = activeTarget ?? lastRequestedTarget,
                  let settings = currentSettings else {
                return
            }
            if let existingRelay = relay, existingRelay.replayRingBuffer != nil, stream == nil {
                Self.audioLogger.info("Display woke up — reconnecting paused Replay SCStream.")
                isPaused = false
                beginAutoReconnect(using: existingRelay, reason: "Display woke from sleep")
            } else {
                try? await startCapture(target: target, settings: settings)
            }
            return
        }
        await recoverAfterSystemWakeOrDisplayChange()
    }

    private func recoverAfterSystemWakeOrDisplayChange() async {
        guard !isDisplaySleeping else { return }
        guard let target = activeTarget ?? lastRequestedTarget,
              let settings = currentSettings else {
            return
        }
        switch state {
        case .error:
            if settings.captureMode == .replay {
                try? await startCapture(target: target, settings: settings)
            }
        case .reconnecting, .recordingReconnecting:
            if let existingRelay = relay, taskBag.recoveryTask == nil {
                beginAutoReconnect(using: existingRelay, reason: "Display configuration changed")
            }
        default:
            break
        }
    }

    private func schedulePrivacyRefresh(followUpRetry: Bool) {
        guard let settings = currentSettings else { return }
        if settings.captureMode == .record {
            // Record mode never auto-starts on app launch; only monitor active recordings for privacy filter updates or app close.
            guard stream != nil, relay?.recordingWriter != nil else { return }
        } else {
            guard stream != nil || isAwaitingAllowedApps else { return }
        }

        taskBag.privacyRefreshTask?.cancel()
        taskBag.privacyRefreshTask = Task { [weak self] in
            // Allow newly launched apps time to register their PID/windows with ScreenCaptureKit.
            try? await Task.sleep(nanoseconds: 250_000_000)
            guard !Task.isCancelled, let self else { return }
            await self.refreshActivePrivacyFilter()

            if followUpRetry, !Task.isCancelled, self.currentSettings?.captureMode == .replay, self.isAwaitingAllowedApps {
                try? await Task.sleep(nanoseconds: 650_000_000)
                guard !Task.isCancelled else { return }
                await self.refreshActivePrivacyFilter()
            }
        }
    }

    private var isAwaitingAllowedApps: Bool {
        if case .awaitingAllowedApps = state { return true }
        return false
    }

    private func refreshActivePrivacyFilter() async {
        guard let settings = currentSettings else { return }
        guard let target = activeTarget ?? lastRequestedTarget else { return }

        let isRecordingMode = (settings.captureMode == .record || relay?.recordingWriter != nil)
        if isRecordingMode {
            // Privacy Lock Option 1: NEVER auto-start recording when an allowed app launches while idle.
            guard let activeStream = stream, relay?.recordingWriter != nil else { return }

            let shareable: SCShareableContent
            do {
                shareable = try await SCShareableContent.excludingDesktopWindows(
                    false,
                    onScreenWindowsOnly: false
                )
                availableDisplays = shareable.displays
            } catch {
                if Self.isPermissionError(error) {
                    _ = try? await stopRecording(reason: .streamInterrupted("Screen Recording permission revoked"))
                    state = .permissionDenied
                    activeCaptureSummary = ""
                }
                return
            }

            switch resolvePrivacyFilter(for: target, settings: settings, shareable: shareable) {
            case .ready(let filter, let summary, let signature):
                privacyLossTracker.recordAllowedPresent()
                taskBag.privacyRecheckTask?.cancel()
                taskBag.privacyRecheckTask = nil
                activeCaptureSummary = summary
                guard RecordingPrivacyPolicy.shouldTriggerPrivacyFilterUpdate(
                    previous: lastAppliedPrivacyFilterSignature,
                    current: signature
                ) else {
                    return
                }
                do {
                    try await activeStream.updateContentFilter(filter)
                    lastAppliedPrivacyFilterSignature = signature
                } catch {
                    // Never fall back to Replay startCapture while recording.
                    Self.audioLogger.warning("Failed to update active recording privacy filter: \(error.localizedDescription, privacy: .public)")
                }

            case .awaiting(_, let summary):
                let confirmedLoss = privacyLossTracker.recordAllowedMissing()
                if !confirmedLoss {
                    Self.audioLogger.warning(
                        "Transient Privacy Lock miss during recording (\(self.privacyLossTracker.consecutiveMisses, privacy: .public)/\(self.privacyLossTracker.requiredConsecutiveMisses, privacy: .public)): \(summary, privacy: .public). Rechecking in 1.0s before stopping."
                    )
                    RecordingEventLog.shared.append(
                        event: "privacy_lock_transient_miss",
                        detail: "miss=\(privacyLossTracker.consecutiveMisses)/\(privacyLossTracker.requiredConsecutiveMisses) summary=\(summary)"
                    )
                    taskBag.privacyRecheckTask?.cancel()
                    taskBag.privacyRecheckTask = Task { [weak self] in
                        try? await Task.sleep(nanoseconds: 1_000_000_000)
                        guard !Task.isCancelled, let self else { return }
                        await self.refreshActivePrivacyFilter()
                    }
                    return
                }

                activeCaptureSummary = summary
                Self.audioLogger.warning("Confirmed Privacy Lock loss during active recording (\(summary, privacy: .public)) — finalizing MP4 cleanly.")
                _ = try? await stopRecording(reason: .privacyLockClosed)
            }
            return
        }

        guard stream != nil || isAwaitingAllowedApps else { return }

        let shareable: SCShareableContent
        do {
            shareable = try await SCShareableContent.excludingDesktopWindows(
                false,
                onScreenWindowsOnly: false
            )
            availableDisplays = shareable.displays
        } catch {
            if Self.isPermissionError(error) {
                state = .permissionDenied
                activeCaptureSummary = ""
            }
            return
        }

        switch resolvePrivacyFilter(for: target, settings: settings, shareable: shareable) {
        case .ready(let filter, let summary, let signature):
            activeCaptureSummary = summary
            if let activeStream = stream {
                guard RecordingPrivacyPolicy.shouldTriggerPrivacyFilterUpdate(
                    previous: lastAppliedPrivacyFilterSignature,
                    current: signature
                ) else {
                    return
                }
                do {
                    try await activeStream.updateContentFilter(filter)
                    lastAppliedPrivacyFilterSignature = signature
                } catch {
                    if let refreshedTarget = resolveLiveTarget(target, in: shareable) {
                        try? await startCapture(target: refreshedTarget, settings: settings)
                    }
                }
            } else if isAwaitingAllowedApps, let refreshedTarget = resolveLiveTarget(target, in: shareable) {
                try? await startCapture(target: refreshedTarget, settings: settings)
            }

        case .awaiting(let allowedCount, let summary):
            activeCaptureSummary = summary
            if stream != nil {
                await tearDownActivePipeline(clearLastTarget: false, preserveAwaitingState: true)
            }
            state = .awaitingAllowedApps(allowedCount: allowedCount)
        }
    }

    private func resolveLiveTarget(_ target: CaptureTarget, in shareable: SCShareableContent) -> CaptureTarget? {
        switch target {
        case .display(let display):
            if let matched = shareable.displays.first(where: { $0.displayID == display.displayID }) ?? shareable.displays.first {
                return .display(matched)
            }
            return target
        case .window(let window):
            if let matched = shareable.windows.first(where: { $0.windowID == window.windowID }) {
                return .window(matched)
            }
            return nil
        }
    }

    private func resolvePrivacyFilter(
        for target: CaptureTarget,
        settings: CaptureSettings,
        shareable: SCShareableContent
    ) -> PrivacyFilterResolution {
        let ownPID = ProcessInfo.processInfo.processIdentifier
        let ownBundleID = Bundle.main.bundleIdentifier?.lowercased()

        let selfWindows = shareable.windows.filter { window in
            guard let app = window.owningApplication else { return false }
            if app.processID == ownPID { return true }
            if let ownBundleID, app.bundleIdentifier.lowercased() == ownBundleID {
                return true
            }
            return false
        }

        let externalApps = shareable.applications.filter { app in
            if app.processID == ownPID { return false }
            if let ownBundleID, app.bundleIdentifier.lowercased() == ownBundleID {
                return false
            }
            return true
        }

        let selfWindowIDs = Set(selfWindows.map(\.windowID))

        switch target {
        case .window(let window):
            let liveWindow = shareable.windows.first(where: { $0.windowID == window.windowID }) ?? window
            let ownerApp = liveWindow.owningApplication
            let runningOwner = ownerApp.flatMap { NSRunningApplication(processIdentifier: $0.processID) }
            let resolvedExePath = runningOwner?.executableURL?.path ?? ownerApp.flatMap { Self.executablePath(for: $0.processID) }
            let resolvedExeName = runningOwner?.executableURL?.lastPathComponent
                ?? resolvedExePath.map { URL(fileURLWithPath: $0).lastPathComponent }
            guard settings.isApplicationAllowed(
                bundleIdentifier: ownerApp?.bundleIdentifier,
                applicationName: runningOwner?.localizedName ?? ownerApp?.applicationName,
                executableName: resolvedExeName,
                executablePath: resolvedExePath
            ) else {
                let allowedCount = settings.allowedAppBundleIDs.count
                let summary: String
                if settings.privacyMode == .strictAllowlist {
                    summary = allowedCount == 0
                        ? "Privacy Lock · Select an allowed app to begin capture"
                        : "Privacy Lock · Window app not in allowlist"
                } else {
                    summary = "Privacy Lock · Target window app is blocked"
                }
                return .awaiting(allowedCount: allowedCount, summary: summary)
            }

            let filter = SCContentFilter(desktopIndependentWindow: liveWindow)
            let appName = liveWindow.owningApplication?.applicationName ?? "Allowed Window"
            let summary = settings.privacyMode == .strictAllowlist
                ? "Privacy Lock · Capturing \(appName)"
                : "Capturing \(appName)"
            let signature = PrivacyFilterSignature(
                targetID: target.id,
                privacyMode: settings.privacyMode,
                matchedPIDs: ownerApp.map { Set([$0.processID]) } ?? [],
                selfWindowIDs: selfWindowIDs
            )
            return .ready(filter: filter, summary: summary, signature: signature)

        case .display(let display):
            let liveDisplay = shareable.displays.first(where: { $0.displayID == display.displayID }) ?? display

            switch settings.privacyMode {
            case .strictAllowlist:
                let includedApps = externalApps.filter {
                    Self.isSCRunningAppAllowed($0, settings: settings)
                }
                guard !includedApps.isEmpty else {
                    let allowedCount = settings.allowedAppBundleIDs.count
                    let summary = allowedCount == 0
                        ? "Privacy Lock · No allowed apps selected"
                        : "Privacy Lock · Waiting for \(allowedCount == 1 ? "allowed app" : "\(allowedCount) allowed apps") to open"
                    return .awaiting(allowedCount: allowedCount, summary: summary)
                }

                let filter = SCContentFilter(
                    display: liveDisplay,
                    including: includedApps,
                    exceptingWindows: selfWindows
                )
                let summary: String
                if includedApps.count == 1 {
                    summary = "Privacy Lock · Capturing \(includedApps[0].applicationName)"
                } else {
                    summary = "Privacy Lock · Capturing \(includedApps.count) allowed apps"
                }
                let signature = PrivacyFilterSignature(
                    targetID: target.id,
                    privacyMode: settings.privacyMode,
                    matchedPIDs: Set(includedApps.map(\.processID)),
                    selfWindowIDs: selfWindowIDs
                )
                return .ready(filter: filter, summary: summary, signature: signature)

            case .allowAllExceptBlocked:
                let excludedApps = externalApps.filter {
                    !Self.isSCRunningAppAllowed($0, settings: settings)
                }
                let filter = SCContentFilter(
                    display: liveDisplay,
                    excludingApplications: excludedApps,
                    exceptingWindows: selfWindows
                )
                let summary: String
                if excludedApps.isEmpty {
                    summary = "Capturing \(target.title)"
                } else {
                    summary = "Capturing \(target.title) · \(excludedApps.count) hidden"
                }
                let signature = PrivacyFilterSignature(
                    targetID: target.id,
                    privacyMode: settings.privacyMode,
                    matchedPIDs: Set(excludedApps.map(\.processID)),
                    selfWindowIDs: selfWindowIDs
                )
                return .ready(filter: filter, summary: summary, signature: signature)
            }
        }
    }

    private func startStatsPolling() {
        taskBag.statsTask?.cancel()
        taskBag.statsTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 500_000_000)
                guard !Task.isCancelled, let self else { break }
                guard let relay = self.relay else { continue }

                if let writer = relay.recordingWriter {
                    let nowHost = CMClockGetTime(CMClockGetHostTimeClock())
                    let stats = writer.currentStats(at: nowHost)
                    switch self.state {
                    case .recording:
                        self.state = .recording(elapsedSeconds: stats.elapsedSeconds, fileBytes: stats.fileBytes)
                    case .recordingPaused:
                        self.state = .recordingPaused(elapsedSeconds: stats.elapsedSeconds, fileBytes: stats.fileBytes)
                    case .recordingReconnecting(let attempt, let maxAttempts, _, _):
                        self.state = .recordingReconnecting(
                            attempt: attempt,
                            maxAttempts: maxAttempts,
                            elapsedSeconds: stats.elapsedSeconds,
                            fileBytes: stats.fileBytes
                        )
                    default:
                        break
                    }

                    let uptime = ProcessInfo.processInfo.systemUptime
                    if (uptime - self.lastDiskCheckUptime) >= Self.diskSpacePollIntervalSeconds {
                        self.lastDiskCheckUptime = uptime
                        self.refreshAvailableDiskSpace(for: self.currentSettings)
                        if self.lowDiskGuardTracker.recordSample(availableBytes: self.availableDiskBytes) {
                            let freeBytes = self.availableDiskBytes ?? 0
                            Self.audioLogger.warning("Confirmed low disk space during recording (\(freeBytes, privacy: .public) bytes free). Auto-stopping cleanly.")
                            Task { @MainActor [weak self] in
                                _ = try? await self?.stopRecording(reason: .lowDiskSpace)
                            }
                            break
                        }
                    }
                } else if let ringBuffer = relay.replayRingBuffer {
                    if !self.isPaused && self.state.isActivelyBuffering {
                        let stats = ringBuffer.currentStats()
                        self.state = .buffering(
                            secondsBuffered: stats.bufferedSeconds,
                            estimatedRAMBytes: Int64(stats.estimatedBytes)
                        )
                    }
                }
            }
        }
    }

    private func handleFatalRecordingWriteError(_ error: BackbufferError) async {
        guard relay?.recordingWriter != nil else { return }
        Self.audioLogger.error("Fatal recording write/encode error: \(error.localizedDescription, privacy: .public)")
        _ = try? await stopRecording(reason: .fatalWriteError(error.localizedDescription))
    }

    private func handleUnexpectedStreamStop(stream stoppedStream: SCStream, error: Error?) async {
        guard self.stream === stoppedStream else { return }

        let oldRelay = relay
        stream = nil
        oldRelay?.setActiveStream(nil)

        if let existingRelay = oldRelay, let writer = existingRelay.recordingWriter {
            guard let error else {
                _ = try? await stopRecording(reason: .streamInterrupted("Capture stream ended"))
                return
            }

            let nsError = error as NSError
            let disposition = StreamRecoveryPolicy.classifyStop(
                domain: nsError.domain,
                code: nsError.code,
                localizedDescription: error.localizedDescription
            )

            switch disposition {
            case .permissionDenied:
                _ = try? await stopRecording(reason: .streamInterrupted("Screen Recording permission revoked"))
                state = .permissionDenied
                activeCaptureSummary = ""

            case .userStoppedKeepBuffer:
                Self.audioLogger.warning(
                    "SCStream stopped with userStopped (-3817) during active recording: \(error.localizedDescription, privacy: .public). Finalizing MP4 cleanly."
                )
                _ = try? await stopRecording(reason: .streamInterrupted("Stopped by macOS (-3817)"))

            case .autoReconnect:
                Self.audioLogger.warning(
                    "SCStream stopped during active recording (\(nsError.domain) \(nsError.code)): \(error.localizedDescription, privacy: .public). Pausing writer and attempting reconnect."
                )
                wasUserPausedBeforeReconnect = isPaused
                existingRelay.encoder.setKeepalivePaused(true)
                if !wasUserPausedBeforeReconnect {
                    writer.pause(at: CMClockGetTime(CMClockGetHostTimeClock()))
                }
                beginAutoReconnect(using: existingRelay, reason: error.localizedDescription)
            }
            return
        }

        guard let error else {
            audioRouteMonitor.stop()
            pendingAudioRouteRefresh = nil
            taskBag.recoveryTask?.cancel()
            taskBag.recoveryTask = nil
            taskBag.statsTask?.cancel()
            taskBag.statsTask = nil
            relay = nil
            isPaused = false
            syncMicrophonePreviewStateWhenInactive()
            oldRelay?.encoder.invalidate()
            oldRelay?.replayRingBuffer?.clear()
            state = .idle
            activeCaptureSummary = ""
            return
        }

        let nsError = error as NSError
        let disposition = StreamRecoveryPolicy.classifyStop(
            domain: nsError.domain,
            code: nsError.code,
            localizedDescription: error.localizedDescription
        )

        switch disposition {
        case .permissionDenied:
            audioRouteMonitor.stop()
            pendingAudioRouteRefresh = nil
            taskBag.recoveryTask?.cancel()
            taskBag.recoveryTask = nil
            taskBag.statsTask?.cancel()
            taskBag.statsTask = nil
            relay = nil
            isPaused = false
            syncMicrophonePreviewStateWhenInactive()
            oldRelay?.encoder.invalidate()
            oldRelay?.replayRingBuffer?.clear()
            state = .permissionDenied
            activeCaptureSummary = ""

        case .userStoppedKeepBuffer:
            // Preserve relay + ringBuffer so the user can still save the last buffered clip.
            oldRelay?.encoder.setKeepalivePaused(true)
            isPaused = true
            state = .paused

        case .autoReconnect:
            guard let existingRelay = oldRelay else {
                state = .error("Capture target closed or interrupted: \(error.localizedDescription)")
                return
            }
            if isDisplaySleeping {
                Self.audioLogger.info("SCStream stopped while display is sleeping — deferring Replay reconnect until wake.")
                pausedForDisplaySleep = true
                existingRelay.encoder.setKeepalivePaused(true)
                isPaused = true
                state = .paused
                return
            }
            Self.audioLogger.warning(
                "SCStream stopped by system (\(nsError.domain) \(nsError.code)): \(error.localizedDescription, privacy: .public). Preserving ring buffer and auto-reconnecting."
            )
            existingRelay.encoder.setKeepalivePaused(true)
            beginAutoReconnect(using: existingRelay, reason: error.localizedDescription)
        }
    }

    private func beginAutoReconnect(using existingRelay: StreamPipelineRelay, reason: String) {
        taskBag.recoveryTask?.cancel()
        let maxAttempts = StreamRecoveryPolicy.maxAutoReconnectAttempts
        let isRecording = (existingRelay.recordingWriter != nil)

        taskBag.recoveryTask = Task { @MainActor [weak self] in
            guard let self else { return }
            defer { self.taskBag.recoveryTask = nil }

            for attempt in 1...maxAttempts {
                guard !Task.isCancelled, self.relay === existingRelay else { return }
                if let writer = existingRelay.recordingWriter {
                    let stats = writer.currentStats(at: CMClockGetTime(CMClockGetHostTimeClock()))
                    self.state = .recordingReconnecting(
                        attempt: attempt,
                        maxAttempts: maxAttempts,
                        elapsedSeconds: stats.elapsedSeconds,
                        fileBytes: stats.fileBytes
                    )
                } else {
                    self.state = .reconnecting(attempt: attempt, maxAttempts: maxAttempts)
                }

                if let delay = StreamRecoveryPolicy.retryDelay(forAttempt: attempt) {
                    try? await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000))
                }
                guard !Task.isCancelled, self.relay === existingRelay else { return }

                guard let target = self.activeTarget ?? self.lastRequestedTarget,
                      let settings = self.currentSettings else {
                    return
                }

                let shareable: SCShareableContent
                do {
                    shareable = try await SCShareableContent.excludingDesktopWindows(
                        false,
                        onScreenWindowsOnly: false
                    )
                    self.availableDisplays = shareable.displays
                } catch {
                    if Self.isPermissionError(error) {
                        if isRecording {
                            _ = try? await self.stopRecording(reason: .streamInterrupted("Screen Recording permission revoked"))
                        } else {
                            await self.tearDownActivePipeline(clearLastTarget: false, preserveAwaitingState: false)
                        }
                        self.state = .permissionDenied
                        return
                    }
                    continue
                }

                guard let liveTarget = self.resolveLiveTarget(target, in: shareable) else {
                    if isRecording {
                        if attempt < maxAttempts {
                            continue
                        }
                        _ = try? await self.stopRecording(reason: .streamInterrupted("Capture target window closed"))
                        return
                    }
                    // Explicit window closed permanently; pause while keeping the ring buffer savable.
                    existingRelay.encoder.setKeepalivePaused(true)
                    self.isPaused = true
                    self.state = .paused
                    return
                }

                let filter: SCContentFilter
                let summary: String
                let filterSignature: PrivacyFilterSignature
                switch self.resolvePrivacyFilter(for: liveTarget, settings: settings, shareable: shareable) {
                case .ready(let resolvedFilter, let resolvedSummary, let resolvedSignature):
                    filter = resolvedFilter
                    summary = resolvedSummary
                    filterSignature = resolvedSignature
                case .awaiting(let allowedCount, let awaitingSummary):
                    self.activeCaptureSummary = awaitingSummary
                    if isRecording {
                        if attempt < maxAttempts {
                            continue
                        }
                        _ = try? await self.stopRecording(reason: .privacyLockClosed)
                        return
                    }
                    await self.tearDownActivePipeline(clearLastTarget: false, preserveAwaitingState: true)
                    self.state = .awaitingAllowedApps(allowedCount: allowedCount)
                    return
                }

                let scale = self.resolvePointPixelScale(for: liveTarget, filter: filter)
                let logical = liveTarget.logicalSize
                let newDims = CaptureDimensionCalculator.computeTargetDimensions(
                    logicalWidth: logical.width,
                    logicalHeight: logical.height,
                    pointPixelScale: scale,
                    cap: settings.resolutionCap
                )

                let streamDims: (width: Int, height: Int)
                if isRecording {
                    // Keep the active recording's encoder/AVAssetWriter pixel dimensions pinned across
                    // reconnects — ScreenCaptureKit scales the target automatically into streamDims so
                    // pointPixelScale or window-resize jitter never aborts a take.
                    streamDims = self.activePixelDimensions ?? newDims
                } else {
                    if let activeDims = self.activePixelDimensions,
                       (activeDims.width != newDims.width || activeDims.height != newDims.height) {
                        // Display resolution changed mid-game: rebuild encoder cleanly for new dimensions.
                        do {
                            try await self.startCapture(target: liveTarget, settings: settings)
                            return
                        } catch {
                            continue
                        }
                    }
                    streamDims = newDims
                }

                let config = Self.makeStreamConfiguration(dimensions: streamDims, fps: settings.fps)
                let newStream = SCStream(filter: filter, configuration: config, delegate: existingRelay)
                existingRelay.setActiveStream(newStream)

                do {
                    try newStream.addStreamOutput(existingRelay, type: .screen, sampleHandlerQueue: self.videoQueue)
                    try newStream.addStreamOutput(existingRelay, type: .audio, sampleHandlerQueue: self.audioQueue)
                    try await newStream.startCapture()
                } catch {
                    existingRelay.setActiveStream(nil)
                    if Self.isPermissionError(error) {
                        if isRecording {
                            _ = try? await self.stopRecording(reason: .streamInterrupted("Screen Recording permission revoked"))
                        } else {
                            await self.tearDownActivePipeline(clearLastTarget: false, preserveAwaitingState: false)
                        }
                        self.state = .permissionDenied
                        return
                    }
                    continue
                }

                guard !Task.isCancelled, self.relay === existingRelay else {
                    existingRelay.setActiveStream(self.stream)
                    try? await newStream.stopCapture()
                    return
                }

                self.stream = newStream
                self.activeTarget = liveTarget
                self.activePixelDimensions = streamDims
                self.activeCaptureSummary = summary
                self.lastAppliedPrivacyFilterSignature = filterSignature
                self.privacyLossTracker.recordAllowedPresent()

                if let writer = existingRelay.recordingWriter {
                    let nowHost = CMClockGetTime(CMClockGetHostTimeClock())
                    if self.wasUserPausedBeforeReconnect {
                        self.isPaused = true
                        existingRelay.setPaused(true)
                        let stats = writer.currentStats(at: nowHost)
                        self.state = .recordingPaused(elapsedSeconds: stats.elapsedSeconds, fileBytes: stats.fileBytes)
                    } else {
                        self.isPaused = false
                        writer.resume(at: nowHost)
                        existingRelay.encoder.requestImmediateKeyframe()
                        existingRelay.setPaused(false)
                        let stats = writer.currentStats(at: nowHost)
                        self.state = .recording(elapsedSeconds: stats.elapsedSeconds, fileBytes: stats.fileBytes)
                    }
                    self.wasUserPausedBeforeReconnect = false
                    Self.audioLogger.info("Auto-recovered SCStream on attempt \(attempt, privacy: .public) during active recording.")
                    return
                }

                self.isPaused = false
                existingRelay.encoder.setKeepalivePaused(false)
                if let ringBuffer = existingRelay.replayRingBuffer {
                    let stats = ringBuffer.currentStats()
                    self.state = .buffering(
                        secondsBuffered: stats.bufferedSeconds,
                        estimatedRAMBytes: Int64(stats.estimatedBytes)
                    )
                }
                Self.audioLogger.info("Auto-recovered SCStream on attempt \(attempt, privacy: .public) with ring buffer intact.")
                return
            }

            guard !Task.isCancelled, self.relay === existingRelay else { return }
            if isRecording {
                // Recovery exhausted: cleanly finalize and save everything recorded so far.
                _ = try? await self.stopRecording(reason: .streamInterrupted(reason))
                return
            }
            // Keep existingRelay + ringBuffer alive even on final error so buffered clips remain savable.
            self.state = .error("Capture target closed or interrupted: \(reason)")
        }
    }

    private func refreshStreamForAudioRouteChange(_ route: OutputAudioRouteSnapshot) async {
        guard !isPaused,
              (state.isActivelyBuffering || state.isActivelyRecording),
              let oldStream = stream,
              let existingRelay = relay,
              let target = activeTarget ?? lastRequestedTarget,
              let settings = currentSettings,
              !isSaving,
              activeFinalizationTask == nil else {
            return
        }

        if isRefreshingAudioRoute {
            pendingAudioRouteRefresh = route
            return
        }

        isRefreshingAudioRoute = true
        defer {
            isRefreshingAudioRoute = false
            if let queuedRoute = pendingAudioRouteRefresh {
                pendingAudioRouteRefresh = nil
                Task { @MainActor [weak self] in
                    await self?.refreshStreamForAudioRouteChange(queuedRoute)
                }
            }
        }

        let shareable: SCShareableContent
        do {
            shareable = try await SCShareableContent.excludingDesktopWindows(
                false,
                onScreenWindowsOnly: false
            )
            availableDisplays = shareable.displays
        } catch {
            return
        }

        guard self.stream === oldStream,
              self.relay === existingRelay,
              !isPaused,
              (state.isActivelyBuffering || state.isActivelyRecording),
              !isSaving,
              activeFinalizationTask == nil else {
            return
        }

        let liveTarget = resolveLiveTarget(target, in: shareable) ?? target
        let filter: SCContentFilter
        let summary: String
        let filterSignature: PrivacyFilterSignature
        switch resolvePrivacyFilter(for: liveTarget, settings: settings, shareable: shareable) {
        case .ready(let resolvedFilter, let resolvedSummary, let resolvedSignature):
            filter = resolvedFilter
            summary = resolvedSummary
            filterSignature = resolvedSignature
        case .awaiting(let allowedCount, let awaitingSummary):
            activeCaptureSummary = awaitingSummary
            if existingRelay.recordingWriter != nil {
                Self.audioLogger.warning("Privacy Lock awaiting during audio route change — deferring to debounced privacy check instead of immediate stop.")
                schedulePrivacyRefresh(followUpRetry: false)
                return
            }
            await tearDownActivePipeline(clearLastTarget: false, preserveAwaitingState: true)
            state = .awaitingAllowedApps(allowedCount: allowedCount)
            return
        }

        let dims: (width: Int, height: Int)
        if let activePixelDimensions {
            dims = activePixelDimensions
        } else {
            let scale = resolvePointPixelScale(for: liveTarget, filter: filter)
            let logical = liveTarget.logicalSize
            dims = CaptureDimensionCalculator.computeTargetDimensions(
                logicalWidth: logical.width,
                logicalHeight: logical.height,
                pointPixelScale: scale,
                cap: settings.resolutionCap
            )
        }

        let config = Self.makeStreamConfiguration(dimensions: dims, fps: settings.fps)

        // Stop oldStream BEFORE starting newStream so macOS never has two overlapping
        // capturesAudio = true SCStreams (which triggers SCStreamError.systemStoppedStream on Sequoia+).
        existingRelay.setActiveStream(nil)
        existingRelay.encoder.setKeepalivePaused(true)
        self.stream = nil
        try? await oldStream.stopCapture()

        guard self.relay === existingRelay, !isPaused, !isSaving, activeFinalizationTask == nil else {
            return
        }

        let newStream = SCStream(filter: filter, configuration: config, delegate: existingRelay)
        existingRelay.setActiveStream(newStream)

        do {
            try newStream.addStreamOutput(existingRelay, type: .screen, sampleHandlerQueue: videoQueue)
            try newStream.addStreamOutput(existingRelay, type: .audio, sampleHandlerQueue: audioQueue)
            try await newStream.startCapture()
        } catch {
            existingRelay.setActiveStream(nil)
            if let writer = existingRelay.recordingWriter, !isPaused {
                wasUserPausedBeforeReconnect = false
                writer.pause(at: CMClockGetTime(CMClockGetHostTimeClock()))
            }
            beginAutoReconnect(using: existingRelay, reason: error.localizedDescription)
            return
        }

        // Guard against capture being stopped, paused, or replaced while awaiting newStream.startCapture().
        guard self.relay === existingRelay, !isPaused, activeFinalizationTask == nil else {
            existingRelay.setActiveStream(self.stream)
            try? await newStream.stopCapture()
            return
        }

        self.stream = newStream
        self.activeTarget = liveTarget
        self.activeCaptureSummary = summary
        self.lastAppliedPrivacyFilterSignature = filterSignature
        if existingRelay.recordingWriter != nil {
            existingRelay.encoder.requestImmediateKeyframe()
        }
        existingRelay.encoder.setKeepalivePaused(false)

        Self.audioLogger.info(
            "Refreshed SCStream for audio route change: deviceID=\(route.deviceID, privacy: .public) sampleRate=\(route.nominalSampleRate, privacy: .public) bufferFrameSize=\(route.bufferFrameSize, privacy: .public)"
        )
    }

    private static func recordingStopEvent(
        for reason: RecordingStopReason,
        savedURL: URL?,
        finishError: Error?
    ) -> RecordingStopEvent {
        let filename = savedURL?.lastPathComponent
        switch reason {
        case .userRequested:
            return RecordingStopEvent(
                reasonCode: "user_requested",
                userMessage: savedURL != nil ? "Recording stopped by user" : "Recording cancelled (too short)",
                savedFilename: filename,
                wasAutomatic: false
            )
        case .modeSwitch:
            return RecordingStopEvent(
                reasonCode: "mode_switch",
                userMessage: "Recording saved before switching to Replay mode",
                savedFilename: filename,
                wasAutomatic: false
            )
        case .appQuit:
            return RecordingStopEvent(
                reasonCode: "app_quit",
                userMessage: "Recording finalized on app quit",
                savedFilename: filename,
                wasAutomatic: false
            )
        case .lowDiskSpace:
            return RecordingStopEvent(
                reasonCode: "low_disk_space",
                userMessage: "Recording auto-stopped — less than 500 MB disk space remaining",
                savedFilename: filename,
                wasAutomatic: true
            )
        case .privacyLockClosed:
            return RecordingStopEvent(
                reasonCode: "privacy_lock_closed",
                userMessage: savedURL != nil
                    ? "Recording auto-stopped & saved — no Allowed App stayed open (Privacy Lock)"
                    : "Recording stopped — no Allowed App stayed open (Privacy Lock)",
                savedFilename: filename,
                wasAutomatic: true
            )
        case .streamInterrupted(let detail):
            return RecordingStopEvent(
                reasonCode: "stream_interrupted",
                userMessage: savedURL != nil
                    ? "Recording auto-stopped & saved — capture interrupted (\(detail))"
                    : "Recording stopped — capture interrupted (\(detail))",
                savedFilename: filename,
                wasAutomatic: true
            )
        case .fatalWriteError(let detail):
            let msg = finishError.map { "Recording auto-stopped due to write error: \($0.localizedDescription)" }
                ?? "Recording auto-stopped due to write error: \(detail)"
            return RecordingStopEvent(
                reasonCode: "fatal_write_error",
                userMessage: msg,
                savedFilename: filename,
                wasAutomatic: true
            )
        }
    }

    private static func makeStreamConfiguration(
        dimensions: (width: Int, height: Int),
        fps: CaptureFPS
    ) -> SCStreamConfiguration {
        let config = SCStreamConfiguration()
        config.width = dimensions.width
        config.height = dimensions.height
        config.minimumFrameInterval = CMTime(value: 1, timescale: Int32(fps.rawValue))
        config.queueDepth = 6
        config.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        config.showsCursor = true
        config.capturesAudio = true
        config.excludesCurrentProcessAudio = true
        config.sampleRate = 48_000
        config.channelCount = 2
        return config
    }

    private func resolvePointPixelScale(for target: CaptureTarget, filter: SCContentFilter) -> CGFloat {
        if #available(macOS 14.0, *) {
            let scale = CGFloat(filter.pointPixelScale)
            if scale > 0 {
                return scale
            }
        }

        switch target {
        case .display(let display):
            if let screen = Self.screen(forDisplayID: display.displayID) {
                return screen.backingScaleFactor
            }
        case .window(let window):
            if let bestDisplay = availableDisplays.max(by: { lhs, rhs in
                let areaL = Self.intersectionArea(lhs.frame, window.frame)
                let areaR = Self.intersectionArea(rhs.frame, window.frame)
                return areaL < areaR
            }), Self.intersectionArea(bestDisplay.frame, window.frame) > 0,
               let screen = Self.screen(forDisplayID: bestDisplay.displayID) {
                return screen.backingScaleFactor
            }
        }
        return NSScreen.main?.backingScaleFactor ?? 2.0
    }

    private static func screen(forDisplayID displayID: CGDirectDisplayID) -> NSScreen? {
        NSScreen.screens.first { screen in
            (screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?.uint32Value == displayID
        }
    }

    private static func intersectionArea(_ a: CGRect, _ b: CGRect) -> CGFloat {
        let inter = a.intersection(b)
        guard !inter.isNull, !inter.isEmpty else { return 0 }
        return inter.width * inter.height
    }

    private func syncMicrophonePreviewStateWhenInactive() {
        if isMicPreviewMonitoringActive && (currentSettings?.recordMicrophone == true) {
            microphoneEngine.updateOutputTarget(
                audioSink: nil,
                enablePreviewMeterOnly: true,
                isMuted: currentSettings?.isMicrophoneMuted ?? false
            )
        } else {
            microphoneEngine.stop()
        }
    }

    private static func isSCRunningAppAllowed(
        _ app: SCRunningApplication,
        settings: CaptureSettings
    ) -> Bool {
        let runningApp = NSRunningApplication(processIdentifier: app.processID)
        let resolvedExePath = runningApp?.executableURL?.path ?? executablePath(for: app.processID)
        let resolvedExeName = runningApp?.executableURL?.lastPathComponent
            ?? resolvedExePath.map { URL(fileURLWithPath: $0).lastPathComponent }
        return settings.isApplicationAllowed(
            bundleIdentifier: app.bundleIdentifier,
            applicationName: runningApp?.localizedName ?? app.applicationName,
            executableName: resolvedExeName,
            executablePath: resolvedExePath
        )
    }

    private static func executablePath(for pid: pid_t) -> String? {
        var buffer = [CChar](repeating: 0, count: 4096)
        return buffer.withUnsafeMutableBufferPointer { ptr -> String? in
            guard let baseAddress = ptr.baseAddress else { return nil }
            let bytes = proc_pidpath(pid, baseAddress, UInt32(ptr.count))
            guard bytes > 0 else { return nil }
            return String(cString: baseAddress)
        }
    }

    private static func isPermissionError(_ error: Error) -> Bool {
        if let scError = error as? SCStreamError, scError.code == .userDeclined {
            return true
        }
        let nsError = error as NSError
        return ScreenCaptureDiagnostics.isScreenCapturePermissionError(
            domain: nsError.domain,
            code: nsError.code,
            localizedDescription: error.localizedDescription
        )
    }
}
