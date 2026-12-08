import AppKit
import Sparkle

private var updaterController: SPUStandardUpdaterController?

private func hasUpdaterConfiguration() -> Bool {
    guard
        let feedURL = Bundle.main.object(forInfoDictionaryKey: "SUFeedURL") as? String,
        URL(string: feedURL) != nil,
        let publicKey = Bundle.main.object(forInfoDictionaryKey: "SUPublicEDKey") as? String,
        !publicKey.isEmpty
    else {
        return false
    }
    return true
}

@_cdecl("schoolview_sparkle_start")
public func schoolviewSparkleStart() -> Int32 {
    guard hasUpdaterConfiguration() else { return 0 }
    guard Thread.isMainThread else { return 0 }

    updaterController = SPUStandardUpdaterController(
        startingUpdater: true,
        updaterDelegate: nil,
        userDriverDelegate: nil
    )
    return 1
}

@_cdecl("schoolview_sparkle_check_for_updates")
public func schoolviewSparkleCheckForUpdates() {
    DispatchQueue.main.async {
        updaterController?.checkForUpdates(nil)
    }
}
