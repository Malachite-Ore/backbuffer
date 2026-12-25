import AppKit
import BackbufferCore
import Foundation
import SwiftUI

@main
struct BackbufferMain {
    @MainActor
    static func main() {
        let args = CommandLine.arguments
        if let previewFlagIndex = args.firstIndex(of: "--render-previews") {
            let outputPath: String
            if previewFlagIndex + 1 < args.count {
                outputPath = args[previewFlagIndex + 1]
            } else {
                outputPath = "ci-output/previews"
            }

            let outputURL = URL(fileURLWithPath: outputPath, isDirectory: true)
            do {
                try PreviewRenderer.renderAll(to: outputURL)
                Foundation.exit(0)
            } catch {
                fputs("Backbuffer preview render error: \(error.localizedDescription)\n", stderr)
                Foundation.exit(1)
            }
        }

        BackbufferGUIApp.main()
    }
}

@MainActor
final class BackbufferAppDelegate: NSObject, NSApplicationDelegate {
    let viewModel = AppViewModel(launchServices: true)
    private var didReplyToTerminate = false

    override init() {
        super.init()
    }

    private func replyToTerminateOnce() {
        guard !didReplyToTerminate else { return }
        didReplyToTerminate = true
        NSApp.reply(toApplicationShouldTerminate: true)
    }

    nonisolated func applicationDidFinishLaunching(_ notification: Notification) {
        Task { @MainActor in
            NSApp.setActivationPolicy(.regular)
            NSApp.activate(ignoringOtherApps: true)
            await self.viewModel.bootstrapIfNeeded()
        }
    }

    nonisolated func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        false
    }

    nonisolated func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        let isRecordingActive: Bool
        if #available(macOS 14.0, *) {
            isRecordingActive = MainActor.assumeIsolated { self.viewModel.isRecordingSessionActive }
        } else {
            precondition(Thread.isMainThread)
            typealias YesActor = @MainActor () -> Bool
            typealias NoActor = () -> Bool
            let op: YesActor = { self.viewModel.isRecordingSessionActive }
            isRecordingActive = withoutActuallyEscaping(op) { fn in
                unsafeBitCast(fn, to: NoActor.self)()
            }
        }

        guard isRecordingActive else {
            return .terminateNow
        }

        Task { @MainActor in
            self.didReplyToTerminate = false
            let timeoutTask = Task { @MainActor in
                try? await Task.sleep(nanoseconds: 5_000_000_000)
                self.replyToTerminateOnce()
            }

            await self.viewModel.finalizeActiveRecordingForQuit()
            timeoutTask.cancel()
            self.replyToTerminateOnce()
        }

        return .terminateLater
    }
}

struct BackbufferGUIApp: App {
    @NSApplicationDelegateAdaptor(BackbufferAppDelegate.self) private var appDelegate

    var body: some Scene {
        WindowGroup("Backbuffer", id: "library") {
            LibraryTrimmerWindowView(viewModel: appDelegate.viewModel, initialMode: .hub)
        }
        .defaultSize(width: 1160, height: 740)
        .commands {
            CommandGroup(replacing: .newItem) {}
            CaptureMenuCommands(viewModel: appDelegate.viewModel)
        }

        MenuBarExtra {
            MenuBarPopoverView(viewModel: appDelegate.viewModel)
        } label: {
            MenuBarStatusLabel(viewModel: appDelegate.viewModel)
        }
        .menuBarExtraStyle(.window)

        Window("Backbuffer Settings", id: "settings") {
            SettingsWindowView(viewModel: appDelegate.viewModel)
        }
        .defaultSize(width: 780, height: 640)
    }
}

private struct CaptureMenuCommands: Commands {
    @ObservedObject var viewModel: AppViewModel

    var body: some Commands {
        // Keep Capture menu items free of hardcoded .keyboardShortcut overrides so
        // HotKeyManager's user-configured shortcuts never collide with NSMenu shortcuts.
        CommandMenu("Capture") {
            Button(viewModel.settings.captureMode == .record ? "Switch to Replay Mode" : "Switch to Record Mode") {
                Task {
                    let nextMode: CaptureMode = (viewModel.settings.captureMode == .record) ? .replay : .record
                    await viewModel.switchCaptureMode(to: nextMode)
                }
            }
            .disabled(viewModel.effectiveCaptureState == .finalizingRecording)

            Divider()

            Button("Save Replay Clip") {
                Task {
                    await viewModel.saveClipNow()
                }
            }
            .disabled(
                viewModel.settings.captureMode == .record
                || viewModel.isRecordingSessionActive
                || (!viewModel.effectiveCaptureState.isBufferingOrReconnecting && !viewModel.captureCoordinator.hasSavableBuffer)
                || viewModel.captureCoordinator.isSaving
            )

            Button(viewModel.isRecordingSessionActive ? "Stop Recording" : "Start Recording") {
                Task {
                    await viewModel.toggleRecordingStartStop()
                }
            }
            .disabled(viewModel.effectiveCaptureState == .finalizingRecording)

            if viewModel.settings.captureMode == .record || viewModel.isRecordingSessionActive {
                Button(viewModel.effectiveCaptureState.isRecordingPaused ? "Resume Recording" : "Pause Recording") {
                    Task {
                        await viewModel.toggleRecordingPause()
                    }
                }
                .disabled(!viewModel.effectiveCaptureState.isActivelyRecording && !viewModel.effectiveCaptureState.isRecordingPaused)
            } else {
                Button(viewModel.captureCoordinator.isPaused ? "Resume Buffering" : "Pause Buffering") {
                    Task {
                        await viewModel.toggleRecordingPause()
                    }
                }
            }

            Divider()

            Button("Refresh Capture Targets") {
                Task {
                    await viewModel.refreshTargetsAndAutoStart()
                }
            }
            .disabled(viewModel.areRecordingLockedSettingsDisabled)

            Divider()

            Button("Check for Updates...") {
                Task {
                    await viewModel.checkForUpdatesNow()
                }
            }
            .disabled(viewModel.appUpdater.state.isBusy)

            Button("Reveal Recording Log...") {
                viewModel.revealRecordingDiagnosticsLog()
            }

            Divider()

            OpenSettingsTabCommandButton(title: "Allowed Apps...", tab: .privacy, viewModel: viewModel)
            OpenSettingsTabCommandButton(title: "Shortcuts & Microphone...", tab: .shortcutsAndMic, viewModel: viewModel)
            OpenSettingsTabCommandButton(title: "Video & Storage Settings...", tab: .videoAndStorage, viewModel: viewModel)
        }
    }
}

private struct OpenSettingsTabCommandButton: View {
    let title: String
    let tab: SettingsTab
    @ObservedObject var viewModel: AppViewModel
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        Button(title) {
            viewModel.openSettings(tab: tab)
            openWindow(id: "settings")
        }
    }
}

private struct MenuBarStatusLabel: View {
    @ObservedObject var viewModel: AppViewModel

    var body: some View {
        switch viewModel.effectiveCaptureState {
        case .recording(let elapsed, let fileBytes):
            HStack(spacing: 4) {
                Image(systemName: "record.circle.fill")
                    .symbolRenderingMode(.palette)
                    .foregroundStyle(Theme.crimson)
                Text(verbatim: "REC \(Self.formatMenuBarElapsed(elapsed)) · \(Self.formatMenuBarSize(fileBytes))")
                    .font(Theme.mono(11, weight: .semibold))
            }

        case .recordingPaused(let elapsed, let fileBytes):
            HStack(spacing: 4) {
                Image(systemName: "pause.circle.fill")
                    .symbolRenderingMode(.palette)
                    .foregroundStyle(Theme.amber)
                Text(verbatim: "PAUSED \(Self.formatMenuBarElapsed(elapsed)) · \(Self.formatMenuBarSize(fileBytes))")
                    .font(Theme.mono(11, weight: .semibold))
            }

        case .recordingReconnecting(_, _, let elapsed, _):
            HStack(spacing: 4) {
                Image(systemName: "arrow.triangle.2.circlepath")
                Text(verbatim: "RECONNECT \(Self.formatMenuBarElapsed(elapsed))")
                    .font(Theme.mono(11, weight: .semibold))
            }

        case .finalizingRecording:
            HStack(spacing: 4) {
                Image(systemName: "hourglass")
                Text("SAVING...")
                    .font(Theme.mono(11, weight: .semibold))
            }

        case .buffering, .reconnecting, .paused, .recordIdle, .awaitingAllowedApps, .permissionDenied, .error, .idle:
            Label {
                Text("Backbuffer")
            } icon: {
                Image(systemName: systemImageName)
            }
        }
    }

    private var systemImageName: String {
        switch viewModel.effectiveCaptureState {
        case .buffering:
            return "record.circle.fill"
        case .reconnecting, .recordingReconnecting:
            return "arrow.triangle.2.circlepath"
        case .paused:
            return "pause.circle"
        case .recording:
            return "record.circle.fill"
        case .recordingPaused:
            return "pause.circle.fill"
        case .finalizingRecording:
            return "hourglass"
        case .awaitingAllowedApps:
            return "lock.shield"
        case .permissionDenied, .error:
            return "exclamationmark.circle"
        case .idle, .recordIdle:
            return "record.circle"
        }
    }

    private static func formatMenuBarElapsed(_ seconds: Double) -> String {
        let whole = max(0, Int(seconds.rounded(.down)))
        let hours = whole / 3600
        let mins = (whole % 3600) / 60
        let secs = whole % 60
        if hours > 0 {
            return String(format: "%d:%02d:%02d", hours, mins, secs)
        }
        return String(format: "%02d:%02d", mins, secs)
    }

    private static func formatMenuBarSize(_ bytes: Int64) -> String {
        let safeBytes = max(Int64(0), bytes)
        if safeBytes >= 1_000_000_000 {
            let gb = Double(safeBytes) / 1_000_000_000.0
            return String(format: "%.2f GB", gb)
        }
        let mb = Double(safeBytes) / 1_000_000.0
        return "\(Int(mb.rounded())) MB"
    }
}
