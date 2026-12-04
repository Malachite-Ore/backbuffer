import XCTest
@testable import BackbufferCore

final class StreamRecoveryPolicyTests: XCTestCase {
    func testClassifyPermissionDenied() {
        let disposition = StreamRecoveryPolicy.classifyStop(
            domain: StreamRecoveryPolicy.scStreamErrorDomain,
            code: -3801,
            localizedDescription: "The user declined TCCs for application, window, display capture"
        )
        XCTAssertEqual(disposition, .permissionDenied)
    }

    func testClassifyUserStoppedKeepsBuffer() {
        let disposition = StreamRecoveryPolicy.classifyStop(
            domain: StreamRecoveryPolicy.scStreamErrorDomain,
            code: -3817,
            localizedDescription: "Stream was stopped by the user"
        )
        XCTAssertEqual(disposition, .userStoppedKeepBuffer)
    }

    func testClassifySystemStoppedStreamAutoReconnects() {
        let disposition = StreamRecoveryPolicy.classifyStop(
            domain: StreamRecoveryPolicy.scStreamErrorDomain,
            code: -3821,
            localizedDescription: "Stream was stopped by the system"
        )
        XCTAssertEqual(disposition, .autoReconnect)
    }

    func testRetryDelaySchedule() {
        XCTAssertEqual(StreamRecoveryPolicy.maxAutoReconnectAttempts, 5)
        XCTAssertNil(StreamRecoveryPolicy.retryDelay(forAttempt: 0))
        XCTAssertEqual(StreamRecoveryPolicy.retryDelay(forAttempt: 1), 0.35)
        XCTAssertEqual(StreamRecoveryPolicy.retryDelay(forAttempt: 2), 0.75)
        XCTAssertEqual(StreamRecoveryPolicy.retryDelay(forAttempt: 3), 1.5)
        XCTAssertEqual(StreamRecoveryPolicy.retryDelay(forAttempt: 4), 3.0)
        XCTAssertEqual(StreamRecoveryPolicy.retryDelay(forAttempt: 5), 5.0)
        XCTAssertNil(StreamRecoveryPolicy.retryDelay(forAttempt: 6))
    }

    func testAudioRouteRefreshIgnoresBufferFrameSizeJitter() {
        XCTAssertFalse(
            StreamRecoveryPolicy.requiresAudioRouteRefresh(
                previousDeviceID: 42,
                previousSampleRate: 48_000,
                currentDeviceID: 42,
                currentSampleRate: 48_000
            )
        )
        XCTAssertFalse(
            StreamRecoveryPolicy.requiresAudioRouteRefresh(
                previousDeviceID: 42,
                previousSampleRate: 48_000,
                currentDeviceID: 0,
                currentSampleRate: 48_000
            )
        )
        XCTAssertTrue(
            StreamRecoveryPolicy.requiresAudioRouteRefresh(
                previousDeviceID: 42,
                previousSampleRate: 48_000,
                currentDeviceID: 99,
                currentSampleRate: 48_000
            )
        )
        XCTAssertTrue(
            StreamRecoveryPolicy.requiresAudioRouteRefresh(
                previousDeviceID: 42,
                previousSampleRate: 44_100,
                currentDeviceID: 42,
                currentSampleRate: 48_000
            )
        )
    }
}
