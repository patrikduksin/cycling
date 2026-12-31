import AuthenticationServices
import CryptoKit
import ExactAppModules
import struct ExactModules.CallContext
import Foundation
import UIKit

private final class NoRedirect: NSObject, URLSessionTaskDelegate {
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping @Sendable (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}

struct RiderSession: Codable {
    let id: String
    let name: String
    let token: String
    let loginID: String
    var uploadPrefix: String { "domain:" + loginID + ":" }

    enum CodingKeys: String, CodingKey {
        case id, name, token
        case loginID = "login"
    }

    static let previewHost: String? = {
        guard Bundle.main.object(forInfoDictionaryKey: "VanaPreviewBuild") != nil else { return nil }
        return Bundle.main.object(forInfoDictionaryKey: "VanaPreviewHost") as? String
    }()
    static let origin = "https://" + (previewHost ?? "cycling.computer")

    static let network: URLSession = {
        let config = URLSessionConfiguration.ephemeral
        config.httpCookieStorage = nil
        config.urlCache = nil
        config.timeoutIntervalForRequest = 20
        return URLSession(configuration: config, delegate: NoRedirect(), delegateQueue: nil)
    }()

    static func current() throws -> Self? {
        guard let json = try Secrets.read("vana.rider") else { return nil }
        return try JSONDecoder().decode(Self.self, from: Data(json.utf8))
    }

    static func exchange(code: String, verifier: String) async throws -> Self {
        var request = URLRequest(url: URL(string: Self.origin + "/api/auth/phone/exchange")!)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONEncoder().encode(["code": code, "code_verifier": verifier])
        let (data, response) = try await network.data(for: request)
        guard let http = response as? HTTPURLResponse, http.statusCode == 200,
              let token = http.value(forHTTPHeaderField: "set-auth-token"), !token.isEmpty else {
            throw URLError(.userAuthenticationRequired)
        }
        struct Profile: Decodable { let id: String; let name: String }
        let profile = try JSONDecoder().decode(Profile.self, from: data)
        return Self(id: profile.id, name: profile.name.isEmpty ? "Rider" : profile.name,
                    token: token, loginID: UUID().uuidString)
    }

    func revoke() async {
        var request = URLRequest(url: URL(string: Self.origin + "/api/auth/sign-out")!)
        request.httpMethod = "POST"
        request.setValue("Bearer " + token, forHTTPHeaderField: "Authorization")
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = Data("{}".utf8)
        _ = try? await Self.network.data(for: request)
    }
}

@MainActor private final class Anchor: NSObject, ASWebAuthenticationPresentationContextProviding {
    let window: UIWindow
    init(_ window: UIWindow) { self.window = window }
    func presentationAnchor(for session: ASWebAuthenticationSession) -> ASPresentationAnchor { window }
}

extension VanaModule {
    func signIn(context: CallContext, args: LocalVana_SignInArgs) async throws -> Device {
        let state = UUID().uuidString
        let verifier = UUID().uuidString + UUID().uuidString
        let challenge = Data(SHA256.hash(data: Data(verifier.utf8))).base64EncodedString()
            .replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
        let start = URL(string: RiderSession.origin + "/oauth/phone?state=\(state)&code_challenge=\(challenge)")!
        let scheme = "computer.cycling.vana"
        let callback: URL? = try await self.context.present(context) { presenter, reply in
            guard let window = presenter.view.window else { throw URLError(.cannotLoadFromNetwork) }
            let anchor = Anchor(window)
            let browser = ASWebAuthenticationSession(url: start, callbackURLScheme: scheme) { url, error in
                Task { @MainActor in
                    if let error, (error as? ASWebAuthenticationSessionError)?.code != .canceledLogin {
                        reply.fail(error)
                    } else { reply.send(url) }
                }
            }
            browser.prefersEphemeralWebBrowserSession = true
            browser.presentationContextProvider = anchor
            guard browser.start() else { throw URLError(.cannotLoadFromNetwork) }
            return { [anchor] in withExtendedLifetime(anchor) { browser.cancel() } }
        }
        guard let callback else {
            return try await Phone.shared.device()
        }
        guard let parts = URLComponents(url: callback, resolvingAgainstBaseURL: false),
              parts.scheme == scheme, parts.host == nil, parts.path == "/signin", parts.fragment == nil,
              let query = parts.queryItems, query.count == 2,
              query.first(where: { $0.name == "state" })?.value == state,
              let code = query.first(where: { $0.name == "code" })?.value, UUID(uuidString: code) != nil
        else { throw URLError(.badServerResponse) }
        let rider = try await RiderSession.exchange(code: code, verifier: verifier)
        let json = String(decoding: try JSONEncoder().encode(rider), as: UTF8.self)
        return try await Phone.shared.setAccount(json)
    }

    func signOut(context: CallContext, args: LocalVana_SignOutArgs) async throws -> Device {
        let rider = try RiderSession.current()
        let device = try await Phone.shared.setAccount("")
        if let rider { Task { await rider.revoke() } }
        return device
    }
}
