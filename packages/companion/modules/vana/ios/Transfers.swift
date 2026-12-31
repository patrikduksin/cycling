import Foundation

/// A task description is the Rust manifest's upload id. Reattach to outstanding
/// work on launch, including a PUT that finished while the app was suspended.
@MainActor final class Transfers: NSObject, URLSessionTaskDelegate {
    private weak var owner: Phone?
    private lazy var session = URLSession(configuration: .background(withIdentifier: "computer.cycling.vana.uploads"),
                                          delegate: self, delegateQueue: .main)

    init(owner: Phone) { self.owner = owner }
    func start() { _ = session }

    func apply(_ id: String, request fields: Object?) async throws {
        let pending = await session.allTasks.filter { $0.taskDescription == id }
        guard let fields else {
            for task in pending { task.cancel() }
            return
        }
        guard pending.isEmpty else { return }
        var request = try Phone.request(fields)
        for header in fields["headers"] as? [[String: String]] ?? [] {
            if let name = header["name"] { request.setValue(header["value"], forHTTPHeaderField: name) }
        }
        let task = session.uploadTask(with: request, fromFile: try Phone.file(fields["bodyFrom"]))
        task.taskDescription = id
        task.resume()
    }

    nonisolated func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        guard let id = task.taskDescription, (error as? URLError)?.code != .cancelled else { return }
        let status = error == nil ? (task.response as? HTTPURLResponse)?.statusCode : nil
        Task { @MainActor in owner?.uploaded(id, status ?? 0) }
    }
}
