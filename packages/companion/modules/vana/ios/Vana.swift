import BackgroundTasks
import ExactAppModules
import struct ExactModules.CallContext
import Foundation
import Security
import UIKit
import VanaCore

typealias Object = [String: Any]

enum Secrets {
    static func query(_ name: String) -> Object {
        let account = name == "vana.rider" ? RiderSession.previewHost.map { name + "." + $0 } ?? name : name
        return [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: "computer.cycling.vana", kSecAttrAccount as String: account]
    }

    static func read(_ key: String) throws -> String? {
        var q = query(key), value: CFTypeRef?
        q[kSecReturnData as String] = true
        let status = SecItemCopyMatching(q as CFDictionary, &value)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let bytes = value as? Data,
              let text = String(data: bytes, encoding: .utf8) else { throw CocoaError(.fileReadNoPermission) }
        return text
    }

    static func load() throws -> Object {
        var secrets = Object()
        for key in ["vana.bond", "vana.rider"] {
            if let value = try read(key) { secrets[key] = value }
        }
        return secrets
    }

    static func delete(_ key: String) throws {
        let status = SecItemDelete(query(key) as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw CocoaError(.fileWriteNoPermission)
        }
    }

    static func save(_ writes: Object) throws {
        for (key, value) in writes {
            let q = query(key)
            var status: OSStatus
            if let encoded = value as? String, let bytes = Data(base64Encoded: encoded) {
                let set: Object = [kSecValueData as String: bytes,
                                   kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly]
                status = SecItemUpdate(q as CFDictionary, set as CFDictionary)
                if status == errSecItemNotFound {
                    status = SecItemAdd(q.merging(set) { _, v in v } as CFDictionary, nil)
                }
            } else if value is NSNull {
                try delete(key)
                continue
            } else { throw CocoaError(.coderInvalidValue) }
            guard status == errSecSuccess else { throw CocoaError(.fileWriteNoPermission) }
        }
    }
}

// iOS can start us for Bluetooth or a refresh before Exact creates a view.
// All sessions share the one central, URLSession and writer of sync.json.
@_cdecl("vana_launch")
@MainActor public func launchVana() {
    Phone.shared.launch()
}

@MainActor final class Phone {
    static let shared = Phone()
    private let refresh = "computer.cycling.vana.rides"
    weak var view: VanaModule?
    private let link = Link()
    private var core: OpaquePointer?
    private var pendingSecrets: Object?
    private var tasks = [String: Task<Data, Error>]()
    private lazy var transfers = Transfers(owner: self)
    private init() {
        link.owner = self
        link.start()
        transfers.start()
    }

    func launch() {
        let scheduler = BGTaskScheduler.shared
        scheduler.register(forTaskWithIdentifier: refresh, using: .main) { task in
            MainActor.assumeIsolated {
                self.schedule()
                let work = Task {
                    let synced = try? await self.run("pass", ["refresh"])
                    guard !Task.isCancelled else { return }
                    task.expirationHandler = nil
                    task.setTaskCompleted(success: synced != nil)
                    self.changed()
                }
                task.expirationHandler = {
                    Task { @MainActor in
                        guard task.expirationHandler != nil else { return }
                        task.expirationHandler = nil
                        work.cancel()
                        task.setTaskCompleted(success: false)
                    }
                }
            }
        }
        schedule()
        Task { _ = try? await run("device", [TimeZone.current.secondsFromGMT() / 60]) }
    }

    private func schedule() {
        let request = BGAppRefreshTaskRequest(identifier: refresh)
        request.earliestBeginDate = Date(timeIntervalSinceNow: 900)
        try? BGTaskScheduler.shared.submit(request)
    }

    func changed() { view?.changed() }

    func device() async throws -> Device {
        let data = try await run("device", [TimeZone.current.secondsFromGMT() / 60])
        return try JSONDecoder().decode(Device.self, from: data)
    }

    func setAccount(_ account: String) async throws -> Device {
        let data = try await run("account", [account], cancelWithCaller: false)
        await transfers.cancelPreviousLogins()
        changed()
        return try JSONDecoder().decode(Device.self, from: data)
    }

    func wake(_ reason: String) {
        Task {
            _ = try? await run("note", ["wake " + reason])
            _ = try? await run("pass", ["wake"])
            changed()
        }
    }

    func uploaded(_ id: String, _ status: Int) {
        Task {
            _ = try? await run("uploaded", [id, status])
            changed()
        }
    }

    // A replacement may arrive before the first call finishes. Keep completions
    // in order for each source while a hold or upload can still join a pass.
    func run(_ source: String, _ args: [Any] = [], cancelWithCaller: Bool = true) async throws -> Data {
        let previous = tasks[source]
        let task = Task {
            _ = await previous?.result
            return try await drive(source, args)
        }
        tasks[source] = task
        defer { if tasks[source] == task { tasks[source] = nil } }
        if !cancelWithCaller {
            defer { if Task.isCancelled { changed() } }
            return try await task.value
        }
        return try await withTaskCancellationHandler {
            try await task.value
        } onCancel: { task.cancel() }
    }

    private func flushSecrets() throws {
        guard let pendingSecrets else { return }
        try Secrets.save(pendingSecrets)
        self.pendingSecrets = nil
    }

    private func drive(_ source: String, _ args: [Any]) async throws -> Data {
        func json(_ object: Object) throws -> String {
            String(decoding: try JSONSerialization.data(withJSONObject: object), as: UTF8.self)
        }
        var input: Object = ["source": source, "args": args]
        while true {
            try Task.checkCancellation()
            try flushSecrets()
            if core == nil {
                try Secrets.delete("vana.cloud")
                core = vana_open(try json(Secrets.load()))
            }
            guard let core, let text = vana_step(core, try json(input)),
                  let step = try JSONSerialization.jsonObject(with: Data(bytes: text, count: strlen(text))) as? Object
            else { throw CocoaError(.coderReadCorrupt) }
            pendingSecrets = step["secrets"] as? Object
            try flushSecrets()
            if let result = step["result"] as? String { return Data(result.utf8) }
            if let error = step["error"] as? String {
                throw NSError(domain: "VANA", code: 1, userInfo: [NSLocalizedDescriptionKey: error])
            }
            do { input["reply"] = try await perform(step) }
            catch { input["reply"] = ["error": error.localizedDescription] }
        }
    }

    private func perform(_ step: Object) async throws -> Object {
        if let storage = step["storage"] as? Object, let args = storage["args"] as? Object {
            let url = try Self.file(args["path"])
            if storage["op"] as? String == "fs.readFile" {
                do { return ["storage": ["base64": try Data(contentsOf: url).base64EncodedString()]] }
                catch CocoaError.fileReadNoSuchFile { return ["storage": ["error": "ENOENT"]] }
            }
            guard let encoded = args["bytes"] as? String, let bytes = Data(base64Encoded: encoded) else {
                throw CocoaError(.coderReadCorrupt)
            }
            try bytes.write(to: url, options: .atomic)
            return ["storage": NSNull()]
        }
        if let http = step["http"] as? Object {
            var request = try Self.request(http)
            for pair in http["headers"] as? [[String]] ?? [] where pair.count == 2 {
                request.setValue(pair[1], forHTTPHeaderField: pair[0])
            }
            let (_, response) = try await RiderSession.network.upload(for: request, fromFile: Self.file(http["bodyFrom"]))
            guard let status = response as? HTTPURLResponse else { throw URLError(.badServerResponse) }
            return ["status": status.statusCode, "base64": ""]
        }
        guard let native = step["native"] as? Object else { throw CocoaError(.coderReadCorrupt) }
        if let args = native["args"] as? Object, let id = args["id"] as? String {
            try await transfers.apply(id, request: (args["requests"] as? [Object])?.first)
            return ["native": ["id": id]]
        }
        return try await withCheckedThrowingContinuation { continuation in
            link.later(native, reply: ExactReply { reply in
                switch reply {
                case .success(let fields): continuation.resume(returning: ["native": fields])
                case .failure(let error): continuation.resume(throwing: error)
                }
            })
        }
    }

    static func request(_ fields: Object) throws -> URLRequest {
        guard let address = fields["url"] as? String,
              address == "https://cycling.computer/api/phone/rides", fields["method"] as? String == "POST",
              let url = URL(string: RiderSession.origin + "/api/phone/rides") else { throw URLError(.badURL) }
        var request = URLRequest(url: url)
        request.httpMethod = "POST"
        request.httpShouldHandleCookies = false
        if let ms = fields["timeout"] as? Double { request.timeoutInterval = ms / 1000 }
        return request
    }

    static func file(_ path: Any?) throws -> URL {
        guard let path = path as? String else { throw CocoaError(.fileReadInvalidFileName) }
        let parts = path.split(separator: "/", omittingEmptySubsequences: false)
        guard parts.count == 3, parts[0] == "app:", ["data", "cache"].contains(parts[1]),
              !parts[2].isEmpty, parts[2] != ".", parts[2] != ".." else { throw CocoaError(.fileReadInvalidFileName) }
        var directory = parts[1] == "data"
            ? URL.applicationSupportDirectory.appending(path: "exact/computer.cycling.vana/data")
            : URL.cachesDirectory
        if let host = RiderSession.previewHost { directory = directory.appending(component: host) }
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        return directory.appending(component: String(parts[2]))
    }

}

final class VanaModule: ExactModule {
    private var revision = 0.0
    private var stream: AsyncStream<Double>.Continuation?

    func changes(context: CallContext) -> AsyncStream<Double> {
        Phone.shared.view = self
        return AsyncStream(bufferingPolicy: .bufferingNewest(1)) { output in
            stream?.finish()
            stream = output
            output.yield(revision)
        }
    }

    func changed() {
        revision += 1
        stream?.yield(revision)
    }

    override func destroy() {
        stream?.finish()
        if Phone.shared.view === self { Phone.shared.view = nil }
    }

    private func call<T: Decodable>(_ name: String, _ args: [Any] = []) async throws -> T {
        let syncing = name == "pass" || name == "hold" || name == "upload"
        let data = try await Phone.shared.run(name, args, cancelWithCaller: !syncing)
        return try JSONDecoder().decode(T.self, from: data)
    }

    func readDevice(context: CallContext, args: LocalVana_ReadDeviceArgs) async throws -> Device { try await call("device", [args.offset]) }
    func readRides(context: CallContext, args: LocalVana_ReadRidesArgs) async throws -> Rides { try await call("rides", [args.offset]) }
    func readWorkout(context: CallContext, args: LocalVana_ReadWorkoutArgs) async throws -> Today { try await call("today") }
    func readWifi(context: CallContext, args: LocalVana_ReadWifiArgs) async throws -> Wifi { try await call("wifi") }
    func look(context: CallContext, args: LocalVana_LookArgs) async throws -> Device { try await call("look") }
    func unpair(context: CallContext, args: LocalVana_UnpairArgs) async throws -> Device { try await call("unpair") }
    func pass(context: CallContext, args: LocalVana_PassArgs) async throws -> Device { try await call("pass", [args.why]) }
    func hold(context: CallContext, args: LocalVana_HoldArgs) async throws -> Device { try await call("hold", [args.active]) }
    func upload(context: CallContext, args: LocalVana_UploadArgs) async throws -> Device { try await call("upload") }
    func scan(context: CallContext, args: LocalVana_ScanArgs) async throws -> Outcome { try await call("scan") }
    func joinNetwork(context: CallContext, args: LocalVana_JoinNetworkArgs) async throws -> Joined { try await call("join", [args.ssid, args.password]) }
    func forget(context: CallContext, args: LocalVana_ForgetArgs) async throws -> Outcome { try await call("forget") }

    func downloadFit(context: CallContext, args: LocalVana_DownloadFitArgs) async throws -> Fit {
        let fit: Fit = try await call("fit", [args.id, args.file])
        return try await self.context.present(context) { presenter, reply in
            let sheet = UIActivityViewController(activityItems: [try Phone.file(fit.path)], applicationActivities: nil)
            sheet.completionWithItemsHandler = { _, _, _, error in
                if let error { reply.fail(error) } else { reply.send(fit) }
            }
            presenter.present(sheet, animated: true)
            return { sheet.dismiss(animated: false) }
        }
    }
}
