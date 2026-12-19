import AccessorySetupKit
import CoreBluetooth
import Foundation
import UIKit

final class VanaLink: ExactModule {
    private lazy var link = Link(context: context)
    /// The central starts with the module, so a relaunch iOS made for the
    /// bike computer finds its restored state.
    required init(context: ExactModuleContext) {
        super.init(context: context)
        link.start()
    }
    override func call(_ request: [String: Any]) throws -> [String: Any] { [:] }
    override func later(_ request: [String: Any], reply: ExactReply) { link.later(request, reply: reply) }
    override func destroy() { link.close() }
}

/// iOS keeps a pending connect until the device is in range, and the
/// supervision timeout alone decides that a link went. The sync
/// characteristics and the channel need a bond, so the first read on a new
/// link makes iOS pair.
///
/// The data module owns the pairing: this module reports what iOS says as
/// events and carries out the orders a request brings in `do` (look, rest,
/// offer, remove) before its op. It keeps only the peripheral that
/// CoreBluetooth restores.
final class Link: NSObject, CBCentralManagerDelegate, CBPeripheralDelegate, StreamDelegate {
    private let context: ExactModuleContext
    init(context: ExactModuleContext) { self.context = context }

    static let service = CBUUID(string: "56414E41-0001-4C69-6E6B-C606C606C606")
    static let psmCharacteristic = CBUUID(string: "56414E41-0002-4C69-6E6B-C606C606C606")
    /// About 3 s of asking again for a PSM a closing channel still holds.
    static let reopenLimit = 10, reopenAfter = 0.3
    /// The device's sync revision, u32 LE: read on connect, notified when it moves.
    static let revisionCharacteristic = CBUUID(string: "56414E41-0003-4C69-6E6B-C606C606C606")
    /// The revision the phone did all it can for, u32 LE, written back.
    static let ackCharacteristic = CBUUID(string: "56414E41-0004-4C69-6E6B-C606C606C606")
    static let readUnderBond: Set<CBUUID> = [psmCharacteristic, revisionCharacteristic]
    static let restore = "computer.cycling.vana.link"
    /// The bonded peripheral's identifier, which CoreBluetooth's restore needs.
    private static let peripheralKey = "vana.link.bonded"
    private static let topic = "vana.link"
    private static let peerClosed = "closed by the bike computer"

    private var central: CBCentralManager?
    /// How the bike computer is found, chosen once as the module starts.
    private lazy var discovery: Discovery = Link.choose(for: self)
    /// The data module's last order was look. A launch looks for the peripheral it kept.
    private var looking = UserDefaults.standard.string(forKey: Link.peripheralKey) != nil
    private var peripheral: CBPeripheral?
    private var ack: CBCharacteristic?
    private var channel: CBL2CAPChannel?
    private var psm: Int?
    /// The device's sync revision on this link, as last read or notified.
    private var revision: UInt32?
    private var events: [[String: Any]] = []
    private var scanning = false
    private var linked = false
    private var bonded = false
    /// This link asked for a read that needs the bond.
    private var askedUnderBond = false
    /// Links in a row to the bonded bike computer that ended with such a read
    /// unanswered. iOS encrypts with the keys it holds; a bike computer that
    /// forgot them ends the link, and iOS's error for that is not one code.
    private var unencrypted = 0
    /// One such link can be a reboot or the edge of range; a false forget costs
    /// the rider a Pair Again. A second, half a second later, is the bike
    /// computer refusing the keys.
    static let forgottenAfter = 2
    private var stale: [CBPeripheral] = []
    private var channels = 0
    /// `open` waits for the channel; `ack` for the write's response.
    private var opening: [ExactReply] = [], acking: [ExactReply] = []
    /// Opens asked again for the waiting `open`: a channel it replaced goes on
    /// closing below CoreBluetooth, which refuses the PSM until it has gone
    /// and says nothing when it has.
    private var reopens = 0
    /// Links this module has lost: a reopen asked under an earlier one is dropped.
    private var losses = 0
    /// This link's sync service has no PSM characteristic: no open can succeed on it.
    private var noChannel = false
    /// Run time while a channel is open: iOS ending it closes the channel,
    /// so the device is never left holding one for a suspended app.
    private var background = UIBackgroundTaskIdentifier.invalid

    private struct Exchange { let send: Data; let due: Date; let timeout: Double; let reply: ExactReply }
    private var queue: [Exchange] = []
    private var current: Exchange?, currentTimeout: DispatchWorkItem?
    private var outbox: [UInt8] = [], inbox: [UInt8] = [], collected: [UInt8] = []

    private static func choose(for link: Link) -> Discovery {
        if #available(iOS 18.0, *), SheetDiscovery.declared { return SheetDiscovery(link) }
        return ScanDiscovery()
    }

    /// Choosing the discovery activates the sheet's session, when it is the sheet.
    func start() {
        DispatchQueue.main.async { [self] in
            if discovery.allowsCentral { makeCentral() }
        }
    }

    fileprivate func makeCentral() {
        guard central == nil, discovery.allowsCentral else { return }
        central = CBCentralManager(delegate: self, queue: .main, options: [CBCentralManagerOptionRestoreIdentifierKey: Self.restore])
    }

    /// iOS refuses the accessory sheet while a central holds the app-wide
    /// Bluetooth permission (ASErrorDomain 550), so the sheet drops it first.
    fileprivate func dropCentral() {
        guard let c = central else { return }
        if scanning { c.stopScan(); scanning = false }
        if let p = peripheral, p.state != .disconnected { c.cancelPeripheralConnection(p) }
        peripheral = nil
        disconnected("the sheet shows")
        c.delegate = nil
        central = nil
    }

    func later(_ request: [String: Any], reply: ExactReply) {
        DispatchQueue.main.async { [self] in
            if request["fresh"] as? Bool == true { introduce() }
            for order in request["do"] as? [String] ?? [] { obey(order) }
            switch request["op"] as? String {
            case "events": send(reply, [:])
            case "open": open(reply)
            case "close":
                closeChannel("channel closed")
                send(reply, [:])
            case "ack": writeAck(request, reply)
            case "exchange": exchange(request, reply)
            default: reply.fail("unknown op")
            }
        }
    }

    /// What the data module's pairing asks for.
    private func obey(_ order: String) {
        switch order {
        case "look": look()
        case "rest": rest()
        case "offer": discovery.offer()
        case "remove": discovery.remove()
        default: NSLog("VanaLink: unknown order \(order)")
        }
    }

    /// The module is going: its channel ends; the link stays for the next one.
    func close() {
        DispatchQueue.main.async { [self] in
            closeChannel("the module closed")
            if scanning { central?.stopScan(); scanning = false }
            peripheral?.delegate = nil
            central?.delegate = nil
        }
    }

    /// A data module that has heard nothing from this one says `fresh`: the
    /// first after launch, or a new one that a dev client's Open Project or
    /// an update of the data module brought while this module and its link
    /// stayed. The events held for the one before go, and it hears where the
    /// link stands.
    private func introduce() {
        events = []
        emit(["mode": discovery.mode])
        discovery.introduce()
        if let central, let powered = powered(central.state) { emit(["powered": powered]) }
        guard linked, let p = peripheral else { return }
        emit(["connected": p.name ?? "VANA"])
        if bonded { emit(["bonded": true]) }
        if let revision { emit(["revision": revision]) }
    }

    private static func said(_ state: CBManagerState) -> String? {
        switch state {
        case .poweredOn: "on"
        case .poweredOff: "off"
        case .unauthorized: "unauthorized"
        case .unsupported: "unsupported"
        default: nil
        }
    }

    /// The radio's state as the data module hears it. Through the sheet, iOS
    /// keeps the central off until an accessory is set up, which says
    /// nothing about the radio.
    private func powered(_ state: CBManagerState) -> String? {
        guard let said = Self.said(state) else { return nil }
        return said != "on" && !discovery.allowsCentral ? nil : said
    }

    private func send(_ reply: ExactReply, _ fields: [String: Any]) {
        var body = fields
        body["events"] = events
        body["unix_ms"] = Date().timeIntervalSince1970 * 1000
        body["utc_offset_min"] = TimeZone.current.secondsFromGMT() / 60
        events = []
        reply.send(body)
    }

    fileprivate func emit(_ event: [String: Any]) {
        events.append(event)
        context.changed(Self.topic)
    }

    /// The data module's pass hears what moved, in a wake of
    /// `@exact/background`'s `sync`, which the app's root hears.
    private func wake(_ why: String) {
        context.wake("background", "sync", ["vanalink", ["tag": "vanalink", "lastChance": false]],
                     id: "vanalink \(why) \(Int(Date().timeIntervalSince1970 * 1000))")
    }

    /// Connect to the bike computer, and keep a pending connect while it is away.
    private func look() {
        let was = looking
        looking = true
        if !was || peripheral == nil { standBy() }
    }

    /// Let the bike computer go: no connect, and no peripheral kept for a restore.
    private func rest() {
        looking = false
        closeChannel("let go")
        if scanning { central?.stopScan(); scanning = false }
        UserDefaults.standard.removeObject(forKey: Self.peripheralKey)
        if let p = peripheral, p.state != .disconnected { central?.cancelPeripheralConnection(p) }
        peripheral = nil
        disconnected("let go")
    }

    /// A peripheral already connected, as iOS restores one, is adopted as a
    /// fresh connect is: its services found again, the data module told.
    fileprivate func standBy() {
        guard looking else { return }
        makeCentral()
        guard let central, central.state == .poweredOn else { return }
        if let p = peripheral, p.state != .disconnected { return use(p) }
        if let p = central.retrieveConnectedPeripherals(withServices: [Self.service]).first(where: { $0.identifier.uuidString == UserDefaults.standard.string(forKey: Self.peripheralKey) })
            ?? peripheral ?? remembered() ?? discovery.found(central) {
            return use(p)
        }
        guard discovery.scans, !scanning else { return }
        scanning = true
        central.scanForPeripherals(withServices: [Self.service])
    }

    private func remembered() -> CBPeripheral? {
        guard let text = UserDefaults.standard.string(forKey: Self.peripheralKey), let uuid = UUID(uuidString: text) else { return nil }
        return central?.retrievePeripherals(withIdentifiers: [uuid]).first
    }

    /// Connect to `p`: iOS holds the request until the device is in range.
    private func use(_ p: CBPeripheral) {
        if scanning { central?.stopScan(); scanning = false }
        peripheral = p; p.delegate = self
        switch p.state {
        case .connected: connected(p)
        case .connecting: break
        default: central?.connect(p)
        }
    }

    private func connected(_ p: CBPeripheral) {
        if !linked { linked = true; emit(["connected": p.name ?? "VANA"]) }
        p.discoverServices([Self.service])
    }

    private func disconnected(_ why: String) {
        losses += 1
        noChannel = false
        bonded = false
        askedUnderBond = false
        closeChannel("not connected")
        psm = nil; ack = nil; revision = nil
        for reply in opening + acking { reply.fail("not connected") }
        opening = []; acking = []
        if linked { linked = false; emit(["disconnected": why]) }
    }

    /// iOS relaunched the app for the central: take back the device it held.
    /// `standBy` adopts it once the central is powered on.
    func centralManager(_ central: CBCentralManager, willRestoreState dict: [String: Any]) {
        for p in dict[CBCentralManagerRestoredStatePeripheralsKey] as? [CBPeripheral] ?? [] {
            if p.identifier.uuidString == UserDefaults.standard.string(forKey: Self.peripheralKey) {
                peripheral = p; p.delegate = self
            } else {
                stale.append(p)
            }
        }
    }

    func centralManagerDidUpdateState(_ central: CBCentralManager) {
        guard let powered = powered(central.state) else { return }
        if powered == "on" {
            for p in stale { central.cancelPeripheralConnection(p) }
            stale = []
            emit(["powered": "on"])
            return standBy()
        }
        scanning = false
        disconnected("Bluetooth \(powered)")
        emit(["powered": powered])
    }

    func centralManager(_ central: CBCentralManager, didDiscover p: CBPeripheral, advertisementData: [String: Any], rssi: NSNumber) {
        guard scanning else { return }
        use(p)
    }

    private static func unbonded(_ error: Error?) -> String? {
        guard let e = error as NSError? else { return nil }
        switch (e.domain, e.code) {
        case (CBErrorDomain, CBError.peerRemovedPairingInformation.rawValue): return "removed"
        case (CBErrorDomain, CBError.encryptionTimedOut.rawValue),
             (CBATTErrorDomain, CBATTError.insufficientAuthentication.rawValue),
             (CBATTErrorDomain, CBATTError.insufficientEncryption.rawValue): return "refused"
        default: return nil
        }
    }

    /// A link to the bonded bike computer ended before it encrypted:
    /// `removed` once `forgottenAfter` did in a row. A supervision timeout is
    /// range, not a refusal, and counts neither way.
    private func keysRefused(_ p: CBPeripheral, _ error: Error?) -> String? {
        let e = error as NSError?
        let range = e?.domain == CBErrorDomain && e?.code == CBError.connectionTimeout.rawValue
        let kept = p.identifier.uuidString == UserDefaults.standard.string(forKey: Self.peripheralKey)
        guard askedUnderBond, !bonded, !range, kept else { return nil }
        unencrypted += 1
        return unencrypted >= Self.forgottenAfter ? "removed" : nil
    }

    /// A disconnect as the data module logs it, so an error not yet known is evidence.
    private func lost(_ error: Error?) -> String {
        let said = (error as NSError?).map { "\($0.domain) \($0.code): \($0.localizedDescription)" } ?? "disconnected"
        return askedUnderBond && !bonded ? "\(said) (not encrypted)" : said
    }

    /// The link failed for its bond. It stops looking until the data module
    /// says look: a connect to a bond that failed only fails again, and the
    /// data module says what comes of it, woken to hear it, as the app may
    /// be in the background.
    private func unbond(_ why: String) {
        looking = false
        unencrypted = 0
        emit(["unbonded": why])
        wake("unbonded \(why)")
    }

    func centralManager(_ central: CBCentralManager, didConnect p: CBPeripheral) {
        guard p == peripheral else { return }
        connected(p)
    }

    /// Ask again at once: the pending connect is what finds the device when it comes back.
    func centralManager(_ central: CBCentralManager, didFailToConnect p: CBPeripheral, error: Error?) {
        guard p == peripheral else { return }
        if let why = Self.unbonded(error) { unbond(why) }
        if looking { central.connect(p) }
    }

    func centralManager(_ central: CBCentralManager, didDisconnectPeripheral p: CBPeripheral, error: Error?) {
        guard p == peripheral else { return }
        let said = lost(error)
        if let why = Self.unbonded(error) ?? keysRefused(p, error) { unbond(why) }
        disconnected(said)
        if looking { central.connect(p) }
    }

    func peripheral(_ p: CBPeripheral, didDiscoverServices error: Error?) {
        guard let s = p.services?.first(where: { $0.uuid == Self.service }) else { return }
        p.discoverCharacteristics([Self.psmCharacteristic, Self.revisionCharacteristic, Self.ackCharacteristic], for: s)
    }

    func peripheral(_ p: CBPeripheral, didDiscoverCharacteristicsFor s: CBService, error: Error?) {
        let found = Set((s.characteristics ?? []).map(\.uuid))
        let missing = [("psm", Self.psmCharacteristic), ("revision", Self.revisionCharacteristic), ("ack", Self.ackCharacteristic)]
            .filter { !found.contains($0.1) }.map(\.0)
        if !missing.isEmpty { emit(["missing": missing.joined(separator: ", ")]) }
        noChannel = missing.contains("psm")
        if noChannel {
            for reply in opening { reply.fail("the bike computer offers no channel") }
            opening = []
        }
        for c in s.characteristics ?? [] {
            switch c.uuid {
            case Self.psmCharacteristic:
                askedUnderBond = true
                p.readValue(for: c)
            case Self.revisionCharacteristic:
                askedUnderBond = true
                p.readValue(for: c)
                p.setNotifyValue(true, for: c)
            case Self.ackCharacteristic: ack = c
            default: break
            }
        }
    }

    func peripheral(_ p: CBPeripheral, didUpdateValueFor c: CBCharacteristic, error: Error?) {
        if let why = Self.unbonded(error) { return unbond(why) }
        guard error == nil, let v = c.value else { return }
        if !bonded, Self.readUnderBond.contains(c.uuid) {
            bonded = true
            unencrypted = 0
            UserDefaults.standard.set(p.identifier.uuidString, forKey: Self.peripheralKey)
            emit(["bonded": true])
        }
        switch c.uuid {
        case Self.psmCharacteristic where v.count >= 2:
            psm = Int(v[0]) | Int(v[1]) << 8
            if !opening.isEmpty { p.openL2CAPChannel(CBL2CAPPSM(psm!)) }
        case Self.revisionCharacteristic where v.count >= 4:
            let revision = UInt32(v[0]) | UInt32(v[1]) << 8 | UInt32(v[2]) << 16 | UInt32(v[3]) << 24
            self.revision = revision
            emit(["revision": revision])
            // The data module's pass decides what the revision asks for.
            wake("\(revision)")
        default: break
        }
    }

    func peripheral(_ p: CBPeripheral, didWriteValueFor c: CBCharacteristic, error: Error?) {
        guard c.uuid == Self.ackCharacteristic, !acking.isEmpty else { return }
        let reply = acking.removeFirst()
        if let error { reply.fail("ack: \(error.localizedDescription)") } else { send(reply, [:]) }
    }

    private func writeAck(_ request: [String: Any], _ reply: ExactReply) {
        guard let p = peripheral, p.state == .connected, let ack else { return reply.fail("not connected") }
        guard let n = (request["revision"] as? NSNumber)?.uint32Value else { return reply.fail("bad revision") }
        acking.append(reply)
        p.writeValue(withUnsafeBytes(of: n.littleEndian) { Data($0) }, for: ack, type: .withResponse)
    }

    /// A fresh channel: one still open is replaced, as the device does.
    private func open(_ reply: ExactReply) {
        guard let p = peripheral, p.state == .connected else { return reply.fail("not connected") }
        if noChannel { return reply.fail("the bike computer offers no channel") }
        closeChannel("channel replaced")
        if opening.isEmpty { reopens = 0 }
        opening.append(reply)
        if opening.count == 1, let psm { p.openL2CAPChannel(CBL2CAPPSM(psm)) }
    }

    func peripheral(_ p: CBPeripheral, didOpen ch: CBL2CAPChannel?, error: Error?) {
        if ch == nil, !opening.isEmpty, p.state == .connected, let psm, reopens < Self.reopenLimit {
            reopens += 1
            let link = losses
            DispatchQueue.main.asyncAfter(deadline: .now() + Self.reopenAfter) { [weak self] in
                guard let self, self.losses == link, !self.opening.isEmpty, let p = self.peripheral, p.state == .connected else { return }
                p.openL2CAPChannel(CBL2CAPPSM(psm))
            }
            return
        }
        let waiting = opening
        opening = []
        guard let ch, error == nil else {
            for reply in waiting { reply.fail("L2CAP open failed: \(error?.localizedDescription ?? "nil")") }
            return
        }
        channel = ch
        for s in [ch.inputStream as Stream, ch.outputStream as Stream] {
            s.delegate = self
            s.schedule(in: .main, forMode: .default)
            s.open()
        }
        channels += 1
        if background == .invalid {
            background = UIApplication.shared.beginBackgroundTask(withName: "VANA channel") { [weak self] in self?.closeChannel("the app's background time ended") }
        }
        emit(["opened": psm ?? 0, "channel": channels])
        for reply in waiting { send(reply, [:]) }
    }

    private func exchange(_ request: [String: Any], _ reply: ExactReply) {
        guard channel != nil, (request["channel"] as? NSNumber)?.intValue == channels else { return reply.fail("channel closed") }
        guard let send = Data(base64Encoded: request["send"] as? String ?? "") else { return reply.fail("bad frames") }
        let after = (request["after_ms"] as? Double ?? 0) / 1000
        queue.append(Exchange(
            send: send, due: Date().addingTimeInterval(after),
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
        outbox = Array(exchange.send); collected = []
        // A late reply would be read as the next one's, so a timeout ends the channel; the link stays.
        let timeout = DispatchWorkItem { [weak self] in self?.closeChannel("timed out") }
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
            guard current != nil else { continue }
            collected.append(contentsOf: frame)
            if length == 0 { finishExchange() }
        }
    }

    private func finishExchange() {
        currentTimeout?.cancel(); currentTimeout = nil
        let exchange = current; current = nil
        if let exchange { send(exchange.reply, ["frames": Data(collected).base64EncodedString()]) }
        collected = []
        context.changed(Self.topic)
        nextExchange()
    }

    private func failExchanges(_ why: String) {
        currentTimeout?.cancel(); currentTimeout = nil
        current?.reply.fail(why); current = nil
        for exchange in queue { exchange.reply.fail(why) }
        queue = []; outbox = []; inbox = []; collected = []
    }

    /// End the channel, not the link; exchanges in flight fail with `why`.
    private func closeChannel(_ why: String) {
        failExchanges(why)
        if let ch = channel {
            for s in [ch.inputStream as Stream, ch.outputStream as Stream] { s.close(); s.remove(from: .main, forMode: .default) }
            channel = nil
            emit(["closed": channels])
        }
        if background != .invalid {
            UIApplication.shared.endBackgroundTask(background)
            background = .invalid
        }
    }

    func stream(_ s: Stream, handle event: Stream.Event) {
        guard let ch = channel, s === ch.inputStream || s === ch.outputStream else { return }
        switch event {
        case .hasBytesAvailable: receive()
        case .hasSpaceAvailable: flush()
        case .errorOccurred, .endEncountered: closeChannel(Self.peerClosed)
        default: break
        }
    }
}


/// How the link finds the bike computer, chosen once as the module starts.
protocol Discovery: AnyObject {
    /// The mode, as the data module hears it.
    var mode: String { get }
    /// A central may exist now: iOS refuses the accessory sheet while one
    /// holds the app-wide Bluetooth permission (ASErrorDomain 550).
    var allowsCentral: Bool { get }
    /// With no peripheral connected or remembered, scan for the sync service.
    var scans: Bool { get }
    /// The bike computer this mode knows of, when none is remembered.
    func found(_ central: CBCentralManager) -> CBPeripheral?
    /// What a fresh data module hears of this mode.
    func introduce()
    func offer()
    func remove()
}

/// Core Bluetooth scans for the sync service; iOS pairs on the first read.
final class ScanDiscovery: Discovery {
    let mode = "scan", allowsCentral = true, scans = true
    func found(_ central: CBCentralManager) -> CBPeripheral? { nil }
    func introduce() {}
    func offer() {}
    func remove() {}
}

/// iOS's accessory sheet: the card with the bike computer's picture and a
/// Set Up button, which pairs it. The app may show it only when the bundle
/// declares the sync service under `NSAccessorySetupKitSupports` (the dev
/// client's `ios-plist.json`); without the keys the picker crashes the app,
/// so the link scans instead. A scan through the sheet finds only the
/// accessories it set up, so this mode never scans.
@available(iOS 18.0, *)
final class SheetDiscovery: Discovery {
    static var declared: Bool {
        (Bundle.main.object(forInfoDictionaryKey: "NSAccessorySetupKitSupports") as? [String])?.contains("Bluetooth") == true
    }

    let mode = "sheet", scans = false
    private weak var link: Link?
    private let session = ASAccessorySession()
    private var activated = false
    private var foreground: NSObjectProtocol?

    init(_ link: Link) {
        self.link = link
        session.activate(on: .main) { [weak self] event in self?.handle(event) }
        foreground = NotificationCenter.default.addObserver(forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main) { [weak self] _ in
            if self?.activated == true { self?.link?.emit(["foreground": true]) }
        }
    }

    deinit {
        if let foreground { NotificationCenter.default.removeObserver(foreground) }
    }

    /// The Bluetooth identifier of the bike computer the sheet set up.
    private var accessory: UUID? { session.accessories.lazy.compactMap(\.bluetoothIdentifier).first }

    var allowsCentral: Bool { accessory != nil }

    func found(_ central: CBCentralManager) -> CBPeripheral? {
        accessory.flatMap { central.retrievePeripherals(withIdentifiers: [$0]).first }
    }

    func introduce() {
        guard activated else { return }
        link?.emit(["accessory": accessory != nil])
        if UIApplication.shared.applicationState == .active { link?.emit(["foreground": true]) }
    }

    private func handle(_ event: ASAccessoryEvent) {
        switch event.eventType {
        case .activated:
            activated = true
            introduce()
            // A launch looks for the bonded accessory at once: CoreBluetooth's restore needs its central.
            link?.standBy()
        case .accessoryAdded, .accessoryRemoved:
            link?.emit(["accessory": accessory != nil])
        case .pickerDidPresent:
            link?.emit(["sheet": "shown"])
        case .pickerDidDismiss:
            link?.emit(["sheet": "closed"])
        default: break
        }
    }

    func offer() {
        link?.dropCentral()
        let descriptor = ASDiscoveryDescriptor()
        descriptor.bluetoothServiceUUID = Link.service
        descriptor.bluetoothRange = .immediate
        descriptor.supportedOptions = .bluetoothPairingLE
        let picture = Bundle.main.url(forResource: "c606", withExtension: "png", subdirectory: "assets")
            .flatMap { try? Data(contentsOf: $0) }.flatMap { UIImage(data: $0, scale: 2.4) } ?? UIImage()
        session.showPicker(for: [ASPickerDisplayItem(name: "VANA C606", productImage: picture, descriptor: descriptor)]) { [weak self] error in
            guard let e = error as NSError? else { return }
            self?.link?.emit(["sheet": "failed", "domain": e.domain, "code": e.code])
        }
    }

    /// iOS forgets the accessory, and its bond with it.
    func remove() {
        for accessory in session.accessories {
            session.removeAccessory(accessory) { error in
                if let error { NSLog("VanaLink: removing the accessory failed: \(error)") }
            }
        }
    }
}

let exactModule: ExactModule.Type = VanaLink.self
