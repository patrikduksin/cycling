import CoreBluetooth
import Foundation
import Security
import UIKit

final class VanaLink: ExactModule {
    private lazy var link = Link(context: context)
    /// The central starts with the module, so a relaunch iOS made for the
    /// bike computer finds its restored state, and a paired one reconnects.
    required init(context: ExactModuleContext) {
        super.init(context: context)
        link.start()
    }
    override func call(_ request: [String: Any]) throws -> [String: Any] { link.status() }
    override func later(_ request: [String: Any], reply: ExactReply) { link.later(request, reply: reply) }
    override func destroy() { link.close() }
}

/// A pipe to the paired bike computer: it finds the device whose advertisement
/// carries the paired id, opens the L2CAP channel and moves frames. The data
/// module owns the handshake, the encryption and HTTP.
///
/// Once a connect has found the device, the pipe keeps a standing connect to
/// it (no timeout: iOS completes it whenever the device comes near, with the
/// app in the background or relaunched for it), and each channel it opens
/// that way raises `sync` as a wake, which runs the data module's pass.
final class Link: NSObject, CBCentralManagerDelegate, CBPeripheralDelegate, StreamDelegate {
    private let context: ExactModuleContext
    init(context: ExactModuleContext) { self.context = context }

    static let service = CBUUID(string: "56414E41-0001-4C69-6E6B-C606C606C606")
    static let psmCharacteristic = CBUUID(string: "56414E41-0002-4C69-6E6B-C606C606C606")
    static let restore = "computer.cycling.vana.link"
    private static let idKey = "vana.link.id", peripheralKey = "vana.link.peripheral"

    private var central: CBCentralManager?
    private var peripheral: CBPeripheral?
    private var channel: CBL2CAPChannel?
    private var state = "idle", detail = "", name = "", psm = 0
    private var wanted = Data()
    private var connecting: ExactReply?, connectStart = Date()
    private var connectTimeout: DispatchWorkItem?
    /// Nothing was sent on the channel yet, so a handshake can start on it.
    private var fresh = false
    /// Background time while the device is connected.
    private var background = UIBackgroundTaskIdentifier.invalid
    /// The pass on this channel finished; the wakes raised for it so far.
    private var passDone = false, raised = 0
    private var watchdog: DispatchWorkItem?

    /// One write and the frames that answer it: one frame (`frame`), or up to
    /// the 16-byte frame of an empty plaintext (`end`). Exchanges run one at a
    /// time in the order they came, each no sooner than `due`.
    private struct Exchange { let send: Data; let untilEnd: Bool; let due: Date; let timeout: Double; let reply: ExactReply }
    private var queue: [Exchange] = []
    private var current: Exchange?, currentTimeout: DispatchWorkItem?
    private var outbox: [UInt8] = [], inbox: [UInt8] = [], collected: [UInt8] = []
    /// Frames the device sent since the channel opened; `at` is the first of the current reply's.
    private var received = 0, at = 0

    func status() -> [String: Any] {
        ["state": state, "detail": detail, "name": name, "psm": psm]
    }

    /// Make the central with its restore identifier; once Bluetooth is on,
    /// the device a connect found before gets a standing connect.
    func start() {
        DispatchQueue.main.async { [self] in
            if let hex = UserDefaults.standard.string(forKey: Self.idKey), let id = hexBytes(hex) { wanted = id }
            if central == nil {
                central = CBCentralManager(delegate: self, queue: .main, options: [CBCentralManagerOptionRestoreIdentifierKey: Self.restore])
            }
        }
    }

    func later(_ request: [String: Any], reply: ExactReply) {
        DispatchQueue.main.async { [self] in
            switch request["op"] as? String {
            case "status": reply.send(status())
            case "connect": connect(request, reply)
            case "exchange": exchange(request, reply)
            case "done":
                watchdog?.cancel()
                if request["more"] as? Bool == true, channel != nil, raised < 6 {
                    DispatchQueue.main.asyncAfter(deadline: .now() + 3) { [weak self] in self?.raiseSync() }
                } else {
                    passDone = true
                    endBackground()
                }
                reply.send(["ok": true])
            case "disconnect":
                closeChannel()
                // Forgotten, re-paired or refused: no standing connect until a connect finds the device again.
                UserDefaults.standard.removeObject(forKey: Self.peripheralKey)
                if let p = peripheral { central?.cancelPeripheralConnection(p) }
                peripheral = nil
                set("idle", "")
                reply.send(["ok": true])
            default: reply.fail("unknown op")
            }
        }
    }

    func close() { closeChannel() }

    private func set(_ s: String, _ d: String) {
        state = s; detail = d
        context.changed("vana.link")
    }

    private func connect(_ request: [String: Any], _ reply: ExactReply) {
        guard let hex = request["id"] as? String, let id = hexBytes(hex), id.count == 4 else { return reply.fail("no paired id") }
        UserDefaults.standard.set(hex, forKey: Self.idKey)
        connecting?.fail("superseded")
        // The data module's session runs on this channel: keep it.
        if channel != nil, !fresh, request["keep"] as? Bool == true, id == wanted {
            return reply.send(["kept": true])
        }
        // The standing connect opened a channel nothing has used yet: shake hands on it.
        if channel != nil, fresh, id == wanted {
            fresh = false
            return reply.send(opened())
        }
        connecting = reply; connectStart = Date(); wanted = id
        closeChannel()
        let timeout = DispatchWorkItem { [weak self] in self?.failConnect("Bike computer not found. Is it on and not recording?") }
        connectTimeout?.cancel(); connectTimeout = timeout
        DispatchQueue.main.asyncAfter(deadline: .now() + 20, execute: timeout)
        if central == nil {
            start()
        } else {
            scan()
        }
    }

    private func hexBytes(_ hex: String) -> Data? {
        var out = Data()
        var i = hex.startIndex
        while i < hex.endIndex {
            guard let j = hex.index(i, offsetBy: 2, limitedBy: hex.endIndex), let b = UInt8(hex[i..<j], radix: 16) else { return nil }
            out.append(b); i = j
        }
        return out
    }

    private func scan() {
        guard let central, central.state == .poweredOn else { return }
        if let p = peripheral, p.state == .connected { return didConnect(p) }
        if let known = central.retrieveConnectedPeripherals(withServices: [Self.service]).first ?? remembered() {
            use(known)
            return
        }
        set("scanning", "")
        central.scanForPeripherals(withServices: nil)
    }

    /// The device a connect found before, by the identifier iOS gave it.
    private func remembered() -> CBPeripheral? {
        guard let text = UserDefaults.standard.string(forKey: Self.peripheralKey), let uuid = UUID(uuidString: text) else { return nil }
        return central?.retrievePeripherals(withIdentifiers: [uuid]).first
    }

    /// Connect to `p`: iOS holds the request until the device is in range.
    private func use(_ p: CBPeripheral) {
        central?.stopScan()
        peripheral = p; p.delegate = self
        name = p.name ?? "VANA"
        set("connecting", name)
        central?.connect(p)
    }

    /// The standing connect to the remembered device.
    private func standBy() {
        guard connecting == nil, channel == nil, let central, central.state == .poweredOn, let p = peripheral ?? remembered() else { return }
        peripheral = p; p.delegate = self
        name = p.name ?? "VANA"
        switch p.state {
        case .connected: didConnect(p)
        case .connecting: break
        default: central.connect(p)
        }
    }

    private func failConnect(_ why: String) {
        connectTimeout?.cancel()
        central?.stopScan()
        set("failed", why)
        connecting?.fail(why); connecting = nil
        standBy()
    }

    /// iOS relaunched the app for the central: take back the device it held.
    func centralManager(_ central: CBCentralManager, willRestoreState dict: [String: Any]) {
        guard let p = (dict[CBCentralManagerRestoredStatePeripheralsKey] as? [CBPeripheral])?.first else { return }
        peripheral = p; p.delegate = self
        name = p.name ?? "VANA"
    }

    func centralManagerDidUpdateState(_ central: CBCentralManager) {
        switch central.state {
        case .poweredOn: if connecting != nil { scan() } else { standBy() }
        case .unauthorized: failConnect("Bluetooth permission denied")
        case .poweredOff: failConnect("Bluetooth is off")
        case .unsupported: failConnect("Bluetooth LE unsupported")
        default: break
        }
    }

    /// The paired bike computer puts its id in the sync service's data.
    func centralManager(_ central: CBCentralManager, didDiscover p: CBPeripheral, advertisementData: [String: Any], rssi: NSNumber) {
        guard connecting != nil, let data = advertisementData[CBAdvertisementDataServiceDataKey] as? [CBUUID: Data],
              data.values.contains(where: { $0.range(of: wanted) != nil }) else { return }
        use(p)
    }

    func centralManager(_ central: CBCentralManager, didConnect p: CBPeripheral) {
        didConnect(p)
    }

    private func didConnect(_ p: CBPeripheral) {
        UserDefaults.standard.set(p.identifier.uuidString, forKey: Self.peripheralKey)
        beginBackground()
        set("discovering", name)
        p.discoverServices([Self.service])
    }

    func centralManager(_ central: CBCentralManager, didFailToConnect p: CBPeripheral, error: Error?) {
        if connecting != nil { failConnect("connect failed: \(error?.localizedDescription ?? "unknown")") } else { standBy() }
    }

    func centralManager(_ central: CBCentralManager, didDisconnectPeripheral p: CBPeripheral, error: Error?) {
        guard p == peripheral else { return }
        closeChannel()
        if connecting != nil {
            failConnect("disconnected")
        } else {
            set("idle", "disconnected")
            standBy()
        }
    }

    func peripheral(_ p: CBPeripheral, didDiscoverServices error: Error?) {
        guard let s = p.services?.first(where: { $0.uuid == Self.service }) else { return failConnect("no sync service") }
        p.discoverCharacteristics([Self.psmCharacteristic], for: s)
    }

    func peripheral(_ p: CBPeripheral, didDiscoverCharacteristicsFor s: CBService, error: Error?) {
        guard let c = s.characteristics?.first(where: { $0.uuid == Self.psmCharacteristic }) else { return failConnect("no PSM characteristic") }
        p.readValue(for: c)
    }

    func peripheral(_ p: CBPeripheral, didUpdateValueFor c: CBCharacteristic, error: Error?) {
        guard let v = c.value, v.count >= 2 else { return failConnect("bad PSM") }
        psm = Int(v[0]) | Int(v[1]) << 8
        set("opening", "PSM \(psm)")
        p.openL2CAPChannel(CBL2CAPPSM(psm))
    }

    func peripheral(_ p: CBPeripheral, didOpen ch: CBL2CAPChannel?, error: Error?) {
        guard let ch, error == nil else { return failConnect("L2CAP open failed: \(error?.localizedDescription ?? "nil")") }
        channel = ch; received = 0
        for s in [ch.inputStream as Stream, ch.outputStream as Stream] {
            s.delegate = self
            s.schedule(in: .main, forMode: .default)
            s.open()
        }
        connectTimeout?.cancel()
        passDone = false; raised = 0
        set("open", "\(name), PSM \(psm)")
        if let reply = connecting {
            connecting = nil; fresh = false
            return reply.send(opened())
        }
        // The standing connect opened it: the data module's pass shakes hands.
        fresh = true
        raiseSync()
    }

    /// What `connect` answers on an open channel: the phone's nonce for the handshake.
    private func opened() -> [String: Any] {
        var random = [UInt8](repeating: 0, count: 16)
        _ = SecRandomCopyBytes(kSecRandomDefault, random.count, &random)
        let ms = Int(Date().timeIntervalSince(connectStart) * 1000)
        return ["ok": true, "name": name, "psm": psm, "ms": ms, "random": Data(random).base64EncodedString()]
    }

    /// Run the data module's sync pass as a wake of `@exact/background`'s
    /// `sync` event, which the app's root hears. A wake has 30 s: when one
    /// ends with no word from the pass, the next is raised.
    private func raiseSync() {
        guard channel != nil, !passDone, raised < 12 else { return }
        raised += 1
        context.wake("background", "sync", ["vanalink", ["tag": "vanalink", "lastChance": false]],
                     id: "vanalink \(Int(Date().timeIntervalSince1970)) \(raised)")
        let again = DispatchWorkItem { [weak self] in self?.raiseSync() }
        watchdog?.cancel(); watchdog = again
        DispatchQueue.main.asyncAfter(deadline: .now() + 35, execute: again)
    }

    private func beginBackground() {
        guard background == .invalid else { return }
        background = UIApplication.shared.beginBackgroundTask(withName: "VANA sync") { [weak self] in self?.endBackground() }
    }

    private func endBackground() {
        guard background != .invalid else { return }
        UIApplication.shared.endBackgroundTask(background)
        background = .invalid
    }

    private func exchange(_ request: [String: Any], _ reply: ExactReply) {
        guard channel != nil else { return reply.fail("not connected") }
        guard let send = Data(base64Encoded: request["send"] as? String ?? "") else { return reply.fail("bad frames") }
        fresh = false
        let after = (request["after_ms"] as? Double ?? 0) / 1000
        queue.append(Exchange(
            send: send, untilEnd: request["until"] as? String == "end", due: Date().addingTimeInterval(after),
            timeout: (request["timeout_ms"] as? Double ?? 15_000) / 1000, reply: reply))
        nextExchange()
    }

    private func nextExchange() {
        guard current == nil, let exchange = queue.first else { return }
        let wait = exchange.due.timeIntervalSinceNow
        if wait > 0 {
            DispatchQueue.main.asyncAfter(deadline: .now() + wait) { [weak self] in self?.nextExchange() }
            return
        }
        queue.removeFirst()
        current = exchange
        outbox = Array(exchange.send); collected = []; at = received
        // A late reply would be read as the next one's, so a timeout ends the channel.
        let timeout = DispatchWorkItem { [weak self] in self?.channelClosed("request timed out") }
        currentTimeout = timeout
        DispatchQueue.main.asyncAfter(deadline: .now() + exchange.timeout, execute: timeout)
        flush()
        receive()
    }

    private func flush() {
        guard let out = channel?.outputStream else { return }
        while !outbox.isEmpty, out.hasSpaceAvailable {
            let n = outbox.withUnsafeBufferPointer { out.write($0.baseAddress!, maxLength: $0.count) }
            if n <= 0 { break }
            outbox.removeFirst(n)
        }
    }

    /// Frames are a u16 LE length and that many bytes; each one counts, read or not.
    private func receive() {
        guard let input = channel?.inputStream else { return }
        var buffer = [UInt8](repeating: 0, count: 4096)
        while input.hasBytesAvailable {
            let n = input.read(&buffer, maxLength: buffer.count)
            if n <= 0 { break }
            inbox.append(contentsOf: buffer[0..<n])
        }
        while inbox.count >= 2 {
            let length = Int(inbox[0]) | Int(inbox[1]) << 8
            guard inbox.count >= 2 + length else { return }
            let frame = inbox[0..<(2 + length)]
            inbox.removeFirst(2 + length)
            received += 1
            guard let exchange = current else { continue }
            collected.append(contentsOf: frame)
            if !exchange.untilEnd || length == 16 { finishExchange() }
        }
    }

    private func finishExchange() {
        currentTimeout?.cancel(); currentTimeout = nil
        let exchange = current; current = nil
        exchange?.reply.send(["at": at, "frames": Data(collected).base64EncodedString(), "unix_ms": Date().timeIntervalSince1970 * 1000])
        collected = []
        nextExchange()
    }

    private func failExchanges(_ why: String) {
        currentTimeout?.cancel(); currentTimeout = nil
        current?.reply.fail(why); current = nil
        for exchange in queue { exchange.reply.fail(why) }
        queue = []; outbox = []; inbox = []; collected = []
    }

    /// The channel broke while the device stayed connected: drop the link, so
    /// the standing connect brings up a whole new one.
    private func channelClosed(_ why: String) {
        closeChannel()
        set("failed", why)
        if let p = peripheral, p.state == .connected { central?.cancelPeripheralConnection(p) }
    }

    private func closeChannel() {
        failExchanges("channel closed")
        fresh = false
        watchdog?.cancel()
        endBackground()
        if let ch = channel {
            for s in [ch.inputStream as Stream, ch.outputStream as Stream] { s.close(); s.remove(from: .main, forMode: .default) }
        }
        channel = nil
    }

    func stream(_ s: Stream, handle event: Stream.Event) {
        switch event {
        case .hasBytesAvailable: receive()
        case .hasSpaceAvailable: flush()
        case .errorOccurred, .endEncountered: channelClosed("channel closed")
        default: break
        }
    }
}
let exactModule: ExactModule.Type = VanaLink.self
