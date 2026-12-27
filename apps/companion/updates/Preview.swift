import UIKit

@_cdecl("vana_preview")
@MainActor func startPreview() {
    Preview.shared.start()
}

@MainActor private final class Preview {
    static let shared = Preview()
    private let folder = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0]
        .appendingPathComponent("VanaPreview", isDirectory: true)
    private var watch: DispatchSourceFileSystemObject?
    private var previewApp: UnsafeMutableRawPointer?

    func start() {
        if watch == nil {
            do {
                try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
                let fd = open(folder.path, O_EVTONLY)
                guard fd >= 0 else { throw CocoaError(.fileReadNoPermission) }
                let source = DispatchSource.makeFileSystemObjectSource(
                    fileDescriptor: fd, eventMask: .write, queue: .main)
                source.setEventHandler { self.receive() }
                source.setCancelHandler { close(fd) }
                source.resume()
                watch = source
            } catch {
                NSLog("VANA preview could not start: %@", error.localizedDescription)
                return
            }
        }
        receive()
    }

    private struct Request: Decodable {
        let id: String
        let build: String
        let plan: Data?
        let vectors: Data?
        let path: String?
        let update: Data?
        let unhealthy: Bool?
    }

    private func receive() {
        guard UIApplication.shared.applicationState == .active else { return }
        let file = folder.appendingPathComponent("request")
        guard let data = try? Data(contentsOf: file) else { return }
        do {
            try FileManager.default.removeItem(at: file)
            let request = try PropertyListDecoder().decode(Request.self, from: data)
            guard request.build == Bundle.main.infoDictionary?["VanaPreviewBuild"] as? String else {
                return reply(request, "Install the VANA Dev build for this checkout")
            }
            guard let delegate = UIApplication.shared.delegate as? AppDelegate,
                  let delivery = DeliveryHost.attached(to: delegate) else {
                return reply(request, "No Exact delivery host")
            }
            do {
                if request.unhealthy == true {
                    _ = try delivery.reportUnhealthy("VANA Dev recovery test",
                        nowMs: DispatchTime.now().uptimeNanoseconds / 1_000_000)
                } else if let update = request.update {
                    try delivery.applyUpdate(bundleJSON: update,
                                             nowUnixSeconds: UInt64(Date().timeIntervalSince1970))
                } else if let plan = request.plan {
                    return refresh(request, delegate, plan)
                }
                reply(request)
            } catch {
                reply(request, String(describing: error))
            }
        } catch {
            NSLog("VANA preview request refused: %@", error.localizedDescription)
        }
    }

    private func refresh(_ request: Request, _ delegate: AppDelegate, _ plan: Data) {
        let scene = UIApplication.shared.connectedScenes.first { $0.activationState == .foregroundActive }
        guard let screen = (scene?.delegate as? SceneDelegate)?.window?.rootViewController as? ScreenController,
              let old = screen.soleSession, screen.presentedViewController == nil else {
            return reply(request, "Bring VANA Dev to the foreground and dismiss any sheet")
        }
        guard let bytes = request.vectors, let vectors = try? VectorCatalogue(bytes) else {
            return reply(request, "Invalid Exact drawing catalogue")
        }
        if let why = deliverySessionRefusal(plan) { return reply(request, why) }
        guard let app = plan.withUnsafeBytes({
            exact_app_create($0.bindMemory(to: UInt8.self).baseAddress, $0.count)
        }) else { return reply(request, "Exact refused this plan") }

        let current = old.session.map { session in stringBytes { exact_session_url(session, $0) } }
        let next = SessionView(frame: old.frame, identity: delegate.allocateSessionId(),
                               openAtCreation: false, exactApp: app)
        next.vectorCatalogue = vectors
        screen.sessions = [next]
        screen.view.addSubview(next)
        installAppTransport(screen, next)
        followPage(screen, next)
        next.open(request.path ?? current ?? screen.location, launching: true)
        if let refusal = next.failure {
            screen.sessions = [old]
            next.dispose()
            next.removeFromSuperview()
            exact_app_destroy(app)
            return reply(request, refusal.text ?? "Exact refused the opening frame")
        }
        old.dispose()
        old.removeFromSuperview()
        if let previous = previewApp { exact_app_destroy(previous) }
        previewApp = app
        afterFrameCommit { self.reply(request) }
    }

    private func reply(_ request: Request, _ error: String? = nil) {
        var result = ["id": request.id]
        result["error"] = error
        if let delegate = UIApplication.shared.delegate as? AppDelegate,
           let delivery = DeliveryHost.attached(to: delegate),
           let status = try? delivery.statusJSON() {
            result["delivery"] = String(decoding: status, as: UTF8.self)
        }
        do {
            let bytes = try JSONEncoder().encode(result)
            try bytes.write(to: folder.appendingPathComponent("reply"), options: .atomic)
        } catch {
            NSLog("VANA preview reply failed: %@", error.localizedDescription)
        }
    }
}
