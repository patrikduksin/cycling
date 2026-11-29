// VANA's launch part. iOS relaunches the app in the background when the bike
// computer it kept a connect for comes near, with no scene, and Exact boots
// a session only for a view or a wake it knows. This boots it for that
// relaunch, so VanaLink's central restores and the sync pass runs.
import ExactKit
import Foundation
#if os(iOS)
import UIKit
#endif

public enum VanaWake: ExactLaunchPart {
    public static let module = "vanawake"

    public static func launch(_ context: ExactLaunchContext) {
        #if os(iOS)
        _ = NotificationCenter.default.addObserver(forName: UIApplication.didFinishLaunchingNotification, object: nil, queue: .main) { note in
            guard note.userInfo?[UIApplication.LaunchOptionsKey.bluetoothCentrals] != nil else { return }
            ExactApp.shared.sessions.first?.bootForWake()
        }
        #endif
    }
}
