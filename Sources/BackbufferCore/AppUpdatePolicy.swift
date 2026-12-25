import Foundation

/// Strict `MAJOR.MINOR.PATCH` semantic version parser for macOS Backbuffer releases (`v1.3.1`).
/// Rejects prerelease suffixes (`-beta.1`) and Windows-prefixed tags (`win-v0.1.0`).
public struct SemanticVersion: Comparable, Equatable, Hashable, Codable, Sendable, CustomStringConvertible {
    public let major: Int
    public let minor: Int
    public let patch: Int

    public init(major: Int, minor: Int, patch: Int) {
        self.major = max(0, major)
        self.minor = max(0, minor)
        self.patch = max(0, patch)
    }

    public init?(parsing raw: String) {
        var trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }

        // Reject Windows tags (win-v...) or any prerelease/build suffix (-beta, -rc, +meta).
        if trimmed.lowercased().hasPrefix("win-") || trimmed.contains("-") || trimmed.contains("+") {
            return nil
        }

        if trimmed.hasPrefix("v") || trimmed.hasPrefix("V") {
            trimmed.removeFirst()
        }

        let parts = trimmed.split(separator: ".", omittingEmptySubsequences: false)
        guard parts.count == 2 || parts.count == 3 else { return nil }
        guard let maj = Int(parts[0]), maj >= 0,
              let min = Int(parts[1]), min >= 0 else {
            return nil
        }
        let pat: Int
        if parts.count == 3 {
            guard let parsedPatch = Int(parts[2]), parsedPatch >= 0 else { return nil }
            pat = parsedPatch
        } else {
            pat = 0
        }

        self.major = maj
        self.minor = min
        self.patch = pat
    }

    public var versionString: String {
        "\(major).\(minor).\(patch)"
    }

    public var tagString: String {
        "v\(major).\(minor).\(patch)"
    }

    public var description: String {
        tagString
    }

    public static func < (lhs: SemanticVersion, rhs: SemanticVersion) -> Bool {
        if lhs.major != rhs.major { return lhs.major < rhs.major }
        if lhs.minor != rhs.minor { return lhs.minor < rhs.minor }
        return lhs.patch < rhs.patch
    }
}

/// Classifies an available update to separate silent bug-fix patches from user-prompted feature/major releases.
public enum AppUpdateKind: Equatable, Hashable, Sendable {
    case upToDate
    /// Same `MAJOR.MINOR`, strictly newer `PATCH` (e.g., `1.3.0 -> 1.3.1`). Eligible for silent auto-install when idle.
    case patchUpdate
    /// Newer `MAJOR` or `MINOR` (e.g., `1.3.1 -> 1.4.0` or `2.0.0`). Always prompts with an Update Available banner.
    case featureOrMajorUpdate
}

public struct GitHubReleaseCandidate: Equatable, Hashable, Sendable {
    public let tagName: String
    public let version: SemanticVersion
    public let dmgDownloadURL: URL
    public let releasePageURL: URL
    public let releaseNotes: String
    public let kind: AppUpdateKind

    public init(
        tagName: String,
        version: SemanticVersion,
        dmgDownloadURL: URL,
        releasePageURL: URL,
        releaseNotes: String,
        kind: AppUpdateKind
    ) {
        self.tagName = tagName
        self.version = version
        self.dmgDownloadURL = dmgDownloadURL
        self.releasePageURL = releasePageURL
        self.releaseNotes = releaseNotes
        self.kind = kind
    }
}

/// Pure, platform-agnostic GitHub Release update selection and silent-vs-prompt policy.
public enum AppUpdatePolicy {
    public static let releasesEndpointURL = URL(
        string: "https://api.github.com/repos/Malachite-Ore/backbuffer/releases?per_page=15"
    )!
    public static let expectedDMGAssetName = "Backbuffer-Universal.dmg"

    public static func classifyUpdate(
        current: SemanticVersion,
        latest: SemanticVersion
    ) -> AppUpdateKind {
        guard latest > current else {
            return .upToDate
        }
        if latest.major == current.major && latest.minor == current.minor {
            return .patchUpdate
        }
        return .featureOrMajorUpdate
    }

    /// Parses a GitHub `/releases` JSON array (or single `/releases/latest` JSON object) and selects the
    /// highest stable macOS `v*` release newer than `currentVersionString` that carries `Backbuffer-Universal.dmg`.
    public static func selectMacOSRelease(
        fromJSON data: Data,
        currentVersionString: String
    ) -> GitHubReleaseCandidate? {
        guard let currentVersion = SemanticVersion(parsing: currentVersionString) else {
            return nil
        }

        let decoder = JSONDecoder()
        let rawReleases: [GitHubReleaseDTO]
        if let list = try? decoder.decode([GitHubReleaseDTO].self, from: data) {
            rawReleases = list
        } else if let single = try? decoder.decode(GitHubReleaseDTO.self, from: data) {
            rawReleases = [single]
        } else {
            return nil
        }

        var bestCandidate: GitHubReleaseCandidate?

        for item in rawReleases {
            if item.draft || item.prerelease {
                continue
            }
            guard item.tagName.hasPrefix("v"),
                  let version = SemanticVersion(parsing: item.tagName) else {
                continue
            }

            let kind = classifyUpdate(current: currentVersion, latest: version)
            guard kind != .upToDate else { continue }

            guard let dmgAsset = item.assets.first(where: { $0.name == expectedDMGAssetName })
                    ?? item.assets.first(where: { $0.name.lowercased().hasSuffix(".dmg") }),
                  let dmgURL = URL(string: dmgAsset.browserDownloadURL),
                  let pageURL = URL(string: item.htmlURL) else {
                continue
            }

            let notes = (item.body ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            let candidate = GitHubReleaseCandidate(
                tagName: item.tagName,
                version: version,
                dmgDownloadURL: dmgURL,
                releasePageURL: pageURL,
                releaseNotes: notes,
                kind: kind
            )

            if let existing = bestCandidate {
                if candidate.version > existing.version {
                    bestCandidate = candidate
                }
            } else {
                bestCandidate = candidate
            }
        }

        return bestCandidate
    }

    /// Determines whether an update should install silently in the background without waiting for a click.
    /// Guarantees:
    /// - Only `.patchUpdate` (`MAJOR.MINOR` unchanged) can auto-install silently; `.featureOrMajorUpdate` always prompts.
    /// - Never auto-installs if the toggle is OFF, while recording/saving, when running from DMG/AppTranslocation,
    ///   or if we already attempted to auto-install this exact version (anti-loop guard).
    public static func shouldAutoInstallSilently(
        candidate: GitHubReleaseCandidate,
        autoInstallPatchUpdates: Bool,
        isRecordingOrSaving: Bool,
        installIssue: AppInstallLocationIssue,
        lastAttemptedAutoUpdateVersion: String?
    ) -> Bool {
        guard autoInstallPatchUpdates else { return false }
        guard candidate.kind == .patchUpdate else { return false }
        guard !isRecordingOrSaving else { return false }
        guard installIssue == .none else { return false }
        if let lastAttempted = lastAttemptedAutoUpdateVersion,
           lastAttempted == candidate.version.versionString {
            return false
        }
        return true
    }

    private struct GitHubReleaseDTO: Decodable {
        let tagName: String
        let draft: Bool
        let prerelease: Bool
        let htmlURL: String
        let body: String?
        let assets: [GitHubAssetDTO]

        enum CodingKeys: String, CodingKey {
            case tagName = "tag_name"
            case draft
            case prerelease
            case htmlURL = "html_url"
            case body
            case assets
        }
    }

    private struct GitHubAssetDTO: Decodable {
        let name: String
        let browserDownloadURL: String

        enum CodingKeys: String, CodingKey {
            case name
            case browserDownloadURL = "browser_download_url"
        }
    }
}
