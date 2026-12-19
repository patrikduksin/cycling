// How Exact runs this module on Android (.exact/checkout/host/android, ExactModule.kt and Extensions.kt):
// - Gradle compiles every .kt in modules/android into the APK, and each session makes one `exact.app.Module`
//   by reflection (R8 keeps it). `Request::native(json)` from data/src/lib.rs reaches `later(JSONObject,
//   ExactReply)` on the main thread, as on iOS.
// - `reply.send(json)` answers status 200 with the JSON. `reply.fail(words)` answers 500 with
//   `{"error":"Error","message":words}` where iOS sends the words alone; the data module reads either.
// - `context.changed(topic)` asks the topic's readers again. The module context has no `wake`: iOS's is
//   `changed("exact-wake:" + {extension, event, args, id})`, which `Link.wake` sends itself.
// - The `device.bluetooth` grant declares BLUETOOTH_CONNECT and the companion_device_setup feature, and no scan
//   or location permission (the manifest's allow-list refuses runtime permissions outside grants). The bike
//   computer is found through CompanionDeviceManager, Android's accessory sheet, so the data module hears mode
//   `sheet`; this module asks for BLUETOOTH_CONNECT itself once an association exists.
// - Android keeps no Bluetooth state across a relaunch for the app and Exact runs no service for it: the link
//   lives while the process does, and the module does not scan in the background.
package exact.app

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.app.ActivityManager
import android.app.Application
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothGatt
import android.bluetooth.BluetoothGattCallback
import android.bluetooth.BluetoothGattCharacteristic
import android.bluetooth.BluetoothGattDescriptor
import android.bluetooth.BluetoothManager
import android.bluetooth.BluetoothProfile
import android.bluetooth.BluetoothSocket
import android.bluetooth.BluetoothStatusCodes
import android.bluetooth.le.ScanFilter
import android.companion.AssociationInfo
import android.companion.AssociationRequest
import android.companion.BluetoothLeDeviceFilter
import android.companion.CompanionDeviceManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.IntentSender
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.ParcelUuid
import android.os.SystemClock
import android.util.Base64
import android.util.Log
import dev.exact.canvas.ExactModule
import dev.exact.canvas.ExactModuleContext
import dev.exact.canvas.ExactReply
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.util.TimeZone
import java.util.UUID
import java.util.concurrent.Executors

/**
 * The Android half of the VANA link. The simulator in tools/simulator/src/android_link.rs runs these steps
 * before an APK is built: the system pairing dialog is the bond, then the PSM and revision reads, the L2CAP
 * channel, framed exchanges and the revision written back.
 */
object VanaLink {
    const val SERVICE = "56414e41-0001-4c69-6e6b-c606c606c606"
    const val PSM = "56414e41-0002-4c69-6e6b-c606c606c606"
    const val REVISION = "56414e41-0003-4c69-6e6b-c606c606c606"
    const val ACK = "56414e41-0004-4c69-6e6b-c606c606c606"

    /** The orders and ops the shared sync core sends, as it sends the iPhone module. */
    val orders = listOf("look", "rest", "offer", "remove", "open", "close", "ack")
}

class Module : ExactModule() {
    private val link = Link(context)

    init { link.start() }

    override fun call(request: JSONObject): JSONObject = JSONObject()
    override fun later(request: JSONObject, reply: ExactReply) = link.later(request, reply)
    override fun destroy() = link.close()
}

/**
 * A connect to a bonded device with autoConnect stays pending until it is in range. The sync characteristics and
 * the channel need an authenticated bond, so the first connect to a new bike computer asks Android to pair, and
 * Android shows the numeric comparison.
 *
 * The data module owns the pairing: this module reports what Android says as events and carries out the orders a
 * request brings in `do` (look, rest, offer, remove) before its op. It keeps only the bike computer's address.
 */
@SuppressLint("MissingPermission")
class Link(private val context: ExactModuleContext) {
    companion object {
        val service: UUID = UUID.fromString(VanaLink.SERVICE)
        val psmCharacteristic: UUID = UUID.fromString(VanaLink.PSM)
        /** The device's sync revision, u32 LE: read on connect, notified when it moves. */
        val revisionCharacteristic: UUID = UUID.fromString(VanaLink.REVISION)
        /** The revision the phone did all it can for, u32 LE, written back. */
        val ackCharacteristic: UUID = UUID.fromString(VanaLink.ACK)
        val readUnderBond = setOf(psmCharacteristic, revisionCharacteristic)
        private val notifications: UUID = UUID.fromString("00002902-0000-1000-8000-00805f9b34fb")
        /** About 3 s of asking again for a PSM a closing channel still holds. */
        private const val REOPEN_LIMIT = 10
        private const val REOPEN_AFTER_MS = 300L
        /** One link that ends unencrypted can be a reboot or the edge of range; a second is the bike computer
         *  refusing the keys. */
        private const val FORGOTTEN_AFTER = 2
        /** A pending connect that failed at once is asked again after this, not in a loop. */
        private const val CONNECT_AGAIN_MS = 500L
        private const val TOPIC = "vana.link"
        private const val PEER_CLOSED = "closed by the bike computer"
        private const val PREFERENCES = "vana.link"
        /** The bonded bike computer's address, which a launch connects to. */
        private const val KEPT = "bonded"
        private const val ASK_SHEET = 0x5641
        private const val ASK_CONNECT = 0x5642
        private const val TAG = "VanaLink"
        /** HCI reasons a link ends with. */
        private const val HCI_KEY_MISSING = 0x06
        private const val HCI_TIMEOUT = 0x08
        private const val GATT_AUTH_FAIL = 0x89
    }

    private enum class Offer { NONE, PENDING, SHOWN }

    private val app: Context = context.application
    private val main = Handler(Looper.getMainLooper())
    private val preferences = app.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE)
    /** Under the agent the module opens no device and asks Android for nothing. */
    private val inert = context.agent
    private val adapter: BluetoothAdapter? =
        if (inert) null else app.getSystemService(BluetoothManager::class.java)?.adapter
    private val companionDevices: CompanionDeviceManager? =
        if (inert || !app.packageManager.hasSystemFeature(PackageManager.FEATURE_COMPANION_DEVICE_SETUP)) null
        else app.getSystemService(CompanionDeviceManager::class.java)
    /** How the bike computer is found: Android's companion sheet, or a device the rider paired in Settings. */
    private val sheet get() = companionDevices != null
    private val mode get() = if (sheet) "sheet" else "scan"

    private var started = false
    private var closed = false
    /** The data module's last order was look. A launch looks for the device it kept. */
    private var looking = preferences.getString(KEPT, null) != null
    private var device: BluetoothDevice? = null
    private var gatt: BluetoothGatt? = null
    /** The first connect of a look is direct; after it, connects wait for the device to come in range. */
    private var direct = true
    private var psmValue: BluetoothGattCharacteristic? = null
    private var revisionValue: BluetoothGattCharacteristic? = null
    private var ack: BluetoothGattCharacteristic? = null
    private var channel: BluetoothSocket? = null
    private var psm: Int? = null
    /** The device's sync revision on this link, as last read or notified. */
    private var revision: Long? = null
    private val events = ArrayList<JSONObject>()
    private var linked = false
    /** The sync service was found on this link. */
    private var found = false
    private var bonded = false
    /** This link asked for a read that needs the bond. */
    private var askedUnderBond = false
    /** Links in a row to the bonded bike computer that ended with such a read unanswered. */
    private var unencrypted = 0
    private var channels = 0
    /** `open` waits for the channel; `ack` for the write's response. */
    private val opening = ArrayList<ExactReply>()
    private val acking = ArrayList<ExactReply>()
    /** Opens asked again for the waiting `open`: a channel it replaced may still hold the PSM while it closes. */
    private var reopens = 0
    /** Links this module has lost: a reopen asked under an earlier one is dropped. */
    private var losses = 0
    /** This link's sync service has no PSM characteristic: no open can succeed on it. */
    private var noChannel = false

    /** Android runs one GATT operation at a time; each starts when the one before has answered. */
    private val operations = ArrayDeque<() -> Boolean>()
    private var operating = false

    /** Whether an association with the bike computer exists, as last told. */
    private var accessory = false
    private var associatedDevice: BluetoothDevice? = null
    private var offer = Offer.NONE
    /** The radio as last said: on, off, unauthorized, unsupported, or null while BLUETOOTH_CONNECT is not asked. */
    private var said: String? = null
    private var asking = false
    private var refused = false
    private var front = false
    private val startedActivities = HashSet<Int>()

    private class Exchange(val send: ByteArray, val due: Long, val timeoutMs: Long, val reply: ExactReply)
    private val queue = ArrayDeque<Exchange>()
    private var current: Exchange? = null
    private var currentTimeout: Runnable? = null
    /** Bytes read from the channel and not yet framed: `inbox[inboxStart until inboxEnd]`. */
    private var inbox = ByteArray(4096)
    private var inboxStart = 0
    private var inboxEnd = 0
    private val collected = ByteArrayOutputStream()
    private val opener = Executors.newSingleThreadExecutor()
    private val writer = Executors.newSingleThreadExecutor()

    fun start() {
        main.post { begin() }
    }

    private fun begin() {
        if (started || closed) return
        started = true
        if (inert) return
        val filter = IntentFilter().apply {
            addAction(BluetoothAdapter.ACTION_STATE_CHANGED)
            addAction(BluetoothDevice.ACTION_BOND_STATE_CHANGED)
        }
        if (Build.VERSION.SDK_INT >= 33) app.registerReceiver(receiver, filter, Context.RECEIVER_EXPORTED)
        else app.registerReceiver(receiver, filter)
        (app as? Application)?.registerActivityLifecycleCallbacks(lifecycle)
        front = ActivityManager.RunningAppProcessInfo().also { ActivityManager.getMyMemoryState(it) }.importance ==
            ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND
        accessory = associated() != null
        said = radio()
        // A launch looks for the bonded bike computer at once.
        standBy()
    }

    fun later(request: JSONObject, reply: ExactReply) {
        main.post {
            begin()
            if (request.optBoolean("fresh")) introduce()
            request.optJSONArray("do")?.let { orders -> for (i in 0 until orders.length()) obey(orders.optString(i)) }
            when (request.optString("op")) {
                "events" -> send(reply)
                "open" -> open(reply)
                "close" -> {
                    closeChannel("channel closed")
                    send(reply)
                }
                "ack" -> writeAck(request, reply)
                "exchange" -> exchange(request, reply)
                else -> reply.fail("unknown op")
            }
        }
    }

    /** What the data module's pairing asks for. */
    private fun obey(order: String) {
        when (order) {
            "look" -> look()
            "rest" -> rest()
            "offer" -> if (sheet) offer()
            "remove" -> if (sheet) remove()
            else -> Log.w(TAG, "unknown order $order")
        }
    }

    /** The module is going: its channel and link end; the next module connects again. */
    fun close() {
        main.post {
            if (closed) return@post
            closed = true
            closeChannel("the module closed")
            dropGatt()
            for (reply in opening + acking) reply.fail("the module closed")
            opening.clear(); acking.clear()
            if (started && !inert) {
                try { app.unregisterReceiver(receiver) } catch (_: IllegalArgumentException) {}
                (app as? Application)?.unregisterActivityLifecycleCallbacks(lifecycle)
            }
            opener.shutdown()
            writer.shutdown()
        }
    }

    /**
     * A data module that has heard nothing from this one says `fresh`: the first after launch, or a new one that
     * a dev client's Open Project or an update of the data module brought while this module stayed. The events
     * held for the one before go, and it hears where the link stands.
     */
    private fun introduce() {
        events.clear()
        emit(JSONObject().put("mode", mode))
        if (sheet) {
            accessory = associated() != null
            emit(JSONObject().put("accessory", accessory))
            if (front) emit(JSONObject().put("foreground", true))
        }
        said = radio()
        powered(said)?.let { emit(JSONObject().put("powered", it)) }
        if (!linked || gatt == null) return
        emit(JSONObject().put("connected", name()))
        if (bonded) emit(JSONObject().put("bonded", true))
        revision?.let { emit(JSONObject().put("revision", it)) }
    }

    /** May this module connect now: through the sheet, only to a bike computer it set up. */
    private val allowsCentral get() = !sheet || accessory

    private fun permitted(): Boolean =
        Build.VERSION.SDK_INT < 31 || app.checkSelfPermission(Manifest.permission.BLUETOOTH_CONNECT) == PackageManager.PERMISSION_GRANTED

    private fun radio(): String? {
        val a = adapter ?: return "unsupported"
        if (!a.isEnabled) return "off"
        if (!permitted()) return if (refused) "unauthorized" else null
        return "on"
    }

    /** The radio's state as the data module hears it. Through the sheet, a radio that is not on says nothing
     *  until a bike computer is set up. */
    private fun powered(said: String?): String? {
        said ?: return null
        return if (said != "on" && !allowsCentral) null else said
    }

    /** The radio, the permission or the association moved. */
    private fun radioChanged() {
        val now = radio()
        if (now == said) return
        said = now
        val powered = powered(now) ?: return
        if (powered == "on") {
            emit(JSONObject().put("powered", "on"))
            return standBy()
        }
        dropGatt()
        disconnected("Bluetooth $powered")
        emit(JSONObject().put("powered", powered))
    }

    /** The central is usable: the radio is on and the rider allowed BLUETOOTH_CONNECT, which is asked here. */
    private fun central(): Boolean {
        if (!allowsCentral) return false
        val a = adapter ?: return false
        if (!permitted()) {
            ask()
            return false
        }
        return a.isEnabled
    }

    private fun ask() {
        if (asking || refused || Build.VERSION.SDK_INT < 31) return
        val activity = context.activity ?: return
        asking = true
        activity.requestPermissions(arrayOf(Manifest.permission.BLUETOOTH_CONNECT), ASK_CONNECT)
    }

    private fun send(reply: ExactReply, fields: JSONObject = JSONObject()) {
        fields.put("events", JSONArray(events.toList()))
        val now = System.currentTimeMillis()
        fields.put("unix_ms", now.toDouble())
        fields.put("utc_offset_min", TimeZone.getDefault().getOffset(now) / 60_000)
        events.clear()
        reply.send(fields)
    }

    /** Under the agent the events go out only in replies: a topic change would ask the drive's answered sources
     *  again. */
    private fun emit(event: JSONObject) {
        events.add(event)
        if (!inert) context.changed(TOPIC)
    }

    /** The data module's pass hears what moved, in a wake of `@exact/background`'s `sync`, which the app's root
     *  hears: the wake iOS's `context.wake` raises, through the channel it raises it on. */
    private fun wake(why: String) {
        val args = JSONArray().put("vanalink").put(JSONObject().put("tag", "vanalink").put("lastChance", false))
        val wake = JSONObject().put("extension", "background").put("event", "sync").put("args", args)
            .put("id", "vanalink $why ${System.currentTimeMillis()}")
        context.changed("exact-wake:$wake")
    }

    private fun name(): String = (try { device?.name } catch (_: SecurityException) { null }) ?: "VANA"

    /** Connect to the bike computer, and keep a pending connect while it is away. */
    private fun look() {
        val was = looking
        looking = true
        if (!was) direct = true
        if (!was || device == null) standBy()
    }

    /** Let the bike computer go: no connect, and no address kept for a launch. */
    private fun rest() {
        looking = false
        closeChannel("let go")
        preferences.edit().remove(KEPT).apply()
        dropGatt()
        device = null
        disconnected("let go")
    }

    private fun standBy() {
        if (!looking || closed || !central() || gatt != null) return
        val d = device ?: kept() ?: discovered() ?: return
        use(d)
    }

    private fun kept(): BluetoothDevice? = preferences.getString(KEPT, null)?.let(::remote)

    /** The bike computer this mode knows of, when none is kept. */
    private fun discovered(): BluetoothDevice? {
        if (sheet) return associatedDevice ?: associated()?.let(::remote)
        return try {
            adapter?.bondedDevices?.firstOrNull { d -> d.uuids?.any { it.uuid == service } == true }
        } catch (_: SecurityException) { null }
    }

    /** The bike computer's identity address is random static. */
    private fun remote(address: String): BluetoothDevice? {
        val a = adapter ?: return null
        return try {
            a.bondedDevices?.firstOrNull { it.address == address }
                ?: if (Build.VERSION.SDK_INT >= 33) a.getRemoteLeDevice(address, BluetoothDevice.ADDRESS_TYPE_RANDOM)
                else a.getRemoteDevice(address)
        } catch (_: IllegalArgumentException) { null } catch (_: SecurityException) { null }
    }

    /** Connect to `d`: with autoConnect Android holds the request until the device is in range. */
    private fun use(d: BluetoothDevice) {
        device = d
        gatt = d.connectGatt(app, !direct, callback, BluetoothDevice.TRANSPORT_LE)
    }

    private fun dropGatt() {
        operations.clear()
        operating = false
        gatt?.let { g ->
            g.disconnect()
            g.close()
        }
        gatt = null
    }

    private fun connected(g: BluetoothGatt) {
        if (!linked) {
            linked = true
            emit(JSONObject().put("connected", name()))
        }
        g.discoverServices()
    }

    private fun disconnected(why: String) {
        losses += 1
        noChannel = false
        found = false
        bonded = false
        askedUnderBond = false
        closeChannel("not connected")
        psm = null; ack = null; psmValue = null; revisionValue = null; revision = null
        for (reply in opening + acking) reply.fail("not connected")
        opening.clear(); acking.clear()
        if (linked) {
            linked = false
            emit(JSONObject().put("disconnected", why))
        }
    }

    /** A read's status that says the bond failed. */
    private fun unbonded(status: Int): String? = when (status) {
        BluetoothGatt.GATT_INSUFFICIENT_AUTHENTICATION, BluetoothGatt.GATT_INSUFFICIENT_ENCRYPTION, GATT_AUTH_FAIL -> "refused"
        else -> null
    }

    /**
     * A link to the bonded bike computer ended before it encrypted: `removed` at once when the controller says the
     * peer had no key, or once `FORGOTTEN_AFTER` did in a row. A supervision timeout is range, not a refusal, and
     * counts neither way.
     */
    private fun keysRefused(status: Int): String? {
        val kept = device?.address != null && device?.address == preferences.getString(KEPT, null)
        if (status == HCI_KEY_MISSING && kept && !bonded) return "removed"
        if (!askedUnderBond || bonded || status == HCI_TIMEOUT || !kept) return null
        unencrypted += 1
        return if (unencrypted >= FORGOTTEN_AFTER) "removed" else null
    }

    /** A disconnect as the data module logs it, so a reason not yet known is evidence. */
    private fun lost(status: Int): String {
        val words = when (status) {
            0 -> return if (askedUnderBond && !bonded) "disconnected (not encrypted)" else "disconnected"
            0x05 -> "authentication failed"
            HCI_KEY_MISSING -> "the bike computer has no key for this phone"
            HCI_TIMEOUT -> "the connection timed out"
            0x13 -> "the bike computer ended the link"
            0x16 -> "this phone ended the link"
            0x22 -> "the link layer timed out"
            0x3D -> "the link failed its integrity check"
            0x3E -> "the connection was not established"
            BluetoothGatt.GATT_FAILURE, 133 -> "GATT error"
            else -> "status $status"
        }
        val said = "BluetoothGatt $status: $words"
        return if (askedUnderBond && !bonded) "$said (not encrypted)" else said
    }

    /** The link failed for its bond. It stops looking until the data module says look, woken to hear it. */
    private fun unbond(why: String) {
        looking = false
        unencrypted = 0
        emit(JSONObject().put("unbonded", why))
        wake("unbonded $why")
    }

    private val callback = object : BluetoothGattCallback() {
        override fun onConnectionStateChange(g: BluetoothGatt, status: Int, newState: Int) {
            main.post { stateChanged(g, status, newState) }
        }

        override fun onServicesDiscovered(g: BluetoothGatt, status: Int) {
            main.post { if (g === gatt) servicesFound(g, status) }
        }

        override fun onCharacteristicRead(g: BluetoothGatt, c: BluetoothGattCharacteristic, value: ByteArray, status: Int) {
            val v = value.copyOf()
            main.post { if (g === gatt) { done(); value(c, v, status) } }
        }

        @Deprecated("Android 13 calls the form with the value")
        override fun onCharacteristicRead(g: BluetoothGatt, c: BluetoothGattCharacteristic, status: Int) {
            if (Build.VERSION.SDK_INT >= 33) return
            @Suppress("DEPRECATION") val v = c.value?.copyOf() ?: ByteArray(0)
            main.post { if (g === gatt) { done(); value(c, v, status) } }
        }

        override fun onCharacteristicChanged(g: BluetoothGatt, c: BluetoothGattCharacteristic, value: ByteArray) {
            val v = value.copyOf()
            main.post { if (g === gatt) value(c, v, BluetoothGatt.GATT_SUCCESS) }
        }

        @Deprecated("Android 13 calls the form with the value")
        override fun onCharacteristicChanged(g: BluetoothGatt, c: BluetoothGattCharacteristic) {
            if (Build.VERSION.SDK_INT >= 33) return
            @Suppress("DEPRECATION") val v = c.value?.copyOf() ?: ByteArray(0)
            main.post { if (g === gatt) value(c, v, BluetoothGatt.GATT_SUCCESS) }
        }

        override fun onCharacteristicWrite(g: BluetoothGatt, c: BluetoothGattCharacteristic, status: Int) {
            main.post { if (g === gatt) { done(); wrote(c, status) } }
        }

        override fun onDescriptorWrite(g: BluetoothGatt, d: BluetoothGattDescriptor, status: Int) {
            main.post { if (g === gatt) done() }
        }
    }

    private fun stateChanged(g: BluetoothGatt, status: Int, newState: Int) {
        if (g !== gatt) {
            if (newState == BluetoothProfile.STATE_DISCONNECTED) g.close()
            return
        }
        if (newState == BluetoothProfile.STATE_CONNECTED) {
            direct = false
            return connected(g)
        }
        if (newState != BluetoothProfile.STATE_DISCONNECTED) return
        val said = lost(status)
        keysRefused(status)?.let(::unbond)
        operations.clear()
        operating = false
        g.close()
        gatt = null
        direct = false
        disconnected(said)
        // Ask again: the pending connect is what finds the device when it comes back.
        if (looking) main.postDelayed({ standBy() }, CONNECT_AGAIN_MS)
    }

    private fun servicesFound(g: BluetoothGatt, status: Int) {
        val s = g.getService(service).takeIf { status == BluetoothGatt.GATT_SUCCESS }
        if (s == null) {
            // A failed discovery leaves the link up with nothing to read: drop it so the pending connect finds the device again.
            for (reply in opening) reply.fail("the bike computer's services were not found")
            opening.clear()
            g.disconnect()
            return
        }
        val uuids = s.characteristics.map { it.uuid }.toSet()
        val missing = listOf("psm" to psmCharacteristic, "revision" to revisionCharacteristic, "ack" to ackCharacteristic)
            .filter { it.second !in uuids }.map { it.first }
        if (missing.isNotEmpty()) emit(JSONObject().put("missing", missing.joinToString(", ")))
        noChannel = "psm" in missing
        if (noChannel) {
            for (reply in opening) reply.fail("the bike computer offers no channel")
            opening.clear()
        }
        psmValue = s.getCharacteristic(psmCharacteristic)
        revisionValue = s.getCharacteristic(revisionCharacteristic)
        ack = s.getCharacteristic(ackCharacteristic)
        found = true
        underBond()
    }

    /** The reads need the bond: one Android holds is used; without one Android pairs, and shows the code. */
    private fun underBond() {
        val d = device ?: return
        when (d.bondState) {
            BluetoothDevice.BOND_BONDED -> readUnderBond()
            BluetoothDevice.BOND_NONE -> if (!d.createBond()) Log.w(TAG, "the bond did not start")
            else -> {}
        }
    }

    private fun bondChanged(state: Int, previous: Int) {
        if (!linked || gatt == null) return
        when (state) {
            BluetoothDevice.BOND_BONDED -> if (found && !askedUnderBond) readUnderBond()
            BluetoothDevice.BOND_NONE -> if (previous == BluetoothDevice.BOND_BONDING) unbond("refused")
        }
    }

    private fun readUnderBond() {
        val g = gatt ?: return
        askedUnderBond = true
        psmValue?.let { c -> enqueue { g.readCharacteristic(c) } }
        revisionValue?.let { c ->
            enqueue { g.readCharacteristic(c) }
            enqueue { subscribe(g, c) }
        }
    }

    private fun subscribe(g: BluetoothGatt, c: BluetoothGattCharacteristic): Boolean {
        if (!g.setCharacteristicNotification(c, true)) return false
        val d = c.getDescriptor(notifications) ?: return false
        val on = BluetoothGattDescriptor.ENABLE_NOTIFICATION_VALUE
        if (Build.VERSION.SDK_INT >= 33) return g.writeDescriptor(d, on) == BluetoothStatusCodes.SUCCESS
        @Suppress("DEPRECATION")
        d.value = on
        @Suppress("DEPRECATION")
        return g.writeDescriptor(d)
    }

    private fun enqueue(operation: () -> Boolean) {
        operations.addLast(operation)
        pump()
    }

    private fun pump() {
        while (!operating && operations.isNotEmpty()) operating = operations.removeFirst()()
    }

    private fun done() {
        operating = false
        pump()
    }

    private fun value(c: BluetoothGattCharacteristic, v: ByteArray, status: Int) {
        unbonded(status)?.let { return unbond(it) }
        if (status != BluetoothGatt.GATT_SUCCESS) return
        if (!bonded && c.uuid in readUnderBond) {
            bonded = true
            unencrypted = 0
            device?.address?.let { preferences.edit().putString(KEPT, it).apply() }
            emit(JSONObject().put("bonded", true))
        }
        when (c.uuid) {
            psmCharacteristic -> if (v.size >= 2) {
                val n = (v[0].toInt() and 0xff) or ((v[1].toInt() and 0xff) shl 8)
                psm = n
                if (opening.isNotEmpty()) openChannel(n)
            }
            revisionCharacteristic -> if (v.size >= 4) {
                val n = (0 until 4).fold(0L) { acc, i -> acc or ((v[i].toLong() and 0xff) shl (8 * i)) }
                revision = n
                emit(JSONObject().put("revision", n))
                // The data module's pass decides what the revision asks for.
                wake("$n")
            }
        }
    }

    private fun wrote(c: BluetoothGattCharacteristic, status: Int) {
        if (c.uuid != ackCharacteristic || acking.isEmpty()) return
        val reply = acking.removeAt(0)
        if (status != BluetoothGatt.GATT_SUCCESS) reply.fail("ack: GATT status $status") else send(reply)
    }

    private fun writeAck(request: JSONObject, reply: ExactReply) {
        val g = gatt
        val c = ack
        if (g == null || !linked || c == null) return reply.fail("not connected")
        val n = (request.opt("revision") as? Number)?.toLong() ?: return reply.fail("bad revision")
        val bytes = ByteArray(4) { i -> ((n shr (8 * i)) and 0xff).toByte() }
        acking.add(reply)
        enqueue {
            val started = if (Build.VERSION.SDK_INT >= 33) {
                g.writeCharacteristic(c, bytes, BluetoothGattCharacteristic.WRITE_TYPE_DEFAULT) == BluetoothStatusCodes.SUCCESS
            } else {
                c.writeType = BluetoothGattCharacteristic.WRITE_TYPE_DEFAULT
                @Suppress("DEPRECATION")
                c.value = bytes
                @Suppress("DEPRECATION")
                g.writeCharacteristic(c)
            }
            if (!started && acking.remove(reply)) reply.fail("ack: the write did not start")
            started
        }
    }

    /** A fresh channel: one still open is replaced, as the device does. */
    private fun open(reply: ExactReply) {
        if (gatt == null || !linked) return reply.fail("not connected")
        if (noChannel) return reply.fail("the bike computer offers no channel")
        closeChannel("channel replaced")
        if (opening.isEmpty()) reopens = 0
        opening.add(reply)
        val n = psm
        if (opening.size == 1 && n != null) openChannel(n)
    }

    /** The device accepts the channel only on an authenticated link, which the reads under the bond made. */
    private fun openChannel(n: Int) {
        val d = device ?: return
        val link = losses
        opener.execute {
            var socket: BluetoothSocket? = null
            var error: String? = null
            try {
                val s = d.createInsecureL2capChannel(n)
                socket = s
                s.connect()
            } catch (e: IOException) {
                error = e.message ?: e.javaClass.simpleName
                try { socket?.close() } catch (_: IOException) {}
                socket = null
            } catch (e: SecurityException) {
                error = e.message ?: e.javaClass.simpleName
                try { socket?.close() } catch (_: IOException) {}
                socket = null
            }
            val opened = socket
            main.post { didOpen(opened, error, link) }
        }
    }

    private fun didOpen(socket: BluetoothSocket?, error: String?, link: Int) {
        if (link != losses || closed) {
            try { socket?.close() } catch (_: IOException) {}
            return
        }
        val n = psm
        if (socket == null && opening.isNotEmpty() && linked && n != null && reopens < REOPEN_LIMIT) {
            reopens += 1
            main.postDelayed({
                if (losses == link && opening.isNotEmpty() && linked && !closed) openChannel(n)
            }, REOPEN_AFTER_MS)
            return
        }
        val waiting = opening.toList()
        opening.clear()
        if (socket == null) {
            for (reply in waiting) reply.fail("L2CAP open failed: ${error ?: "nil"}")
            return
        }
        channel = socket
        read(socket)
        channels += 1
        emit(JSONObject().put("opened", psm ?: 0).put("channel", channels))
        for (reply in waiting) send(reply)
    }

    private fun read(socket: BluetoothSocket) {
        Thread({
            val buffer = ByteArray(4096)
            try {
                val input = socket.inputStream
                while (true) {
                    val n = input.read(buffer)
                    if (n < 0) break
                    if (n == 0) continue
                    val bytes = buffer.copyOf(n)
                    main.post { if (channel === socket) receive(bytes) }
                }
            } catch (_: IOException) {}
            main.post { if (channel === socket) closeChannel(PEER_CLOSED) }
        }, "VanaLink channel").start()
    }

    private fun exchange(request: JSONObject, reply: ExactReply) {
        val asked = request.opt("channel") as? Number
        if (channel == null || asked?.toInt() != channels) return reply.fail("channel closed")
        val send = try { Base64.decode(request.optString("send", ""), Base64.DEFAULT) } catch (_: IllegalArgumentException) {
            return reply.fail("bad frames")
        }
        val after = ((request.opt("after_ms") as? Number)?.toDouble() ?: 0.0).toLong()
        val timeout = ((request.opt("timeout_ms") as? Number)?.toDouble() ?: 15_000.0).toLong()
        queue.addLast(Exchange(send, SystemClock.uptimeMillis() + after, timeout, reply))
        nextExchange()
    }

    private fun nextExchange() {
        if (current != null) return
        val exchange = queue.firstOrNull() ?: return
        val wait = exchange.due - SystemClock.uptimeMillis()
        if (wait > 0) {
            main.postDelayed({ nextExchange() }, wait)
            return
        }
        queue.removeFirst()
        current = exchange
        collected.reset()
        // A late reply would be read as the next one's, so a timeout ends the channel; the link stays.
        val timeout = Runnable { closeChannel("timed out") }
        currentTimeout = timeout
        main.postDelayed(timeout, exchange.timeoutMs)
        channel?.let { write(it, exchange.send) }
        receive(ByteArray(0))
    }

    /** One write per frame: the device takes one frame per SDU. */
    private fun write(socket: BluetoothSocket, bytes: ByteArray) {
        writer.execute {
            try {
                val out = socket.outputStream
                var at = 0
                while (at < bytes.size) {
                    val length = if (at + 2 <= bytes.size) 2 + ((bytes[at].toInt() and 0xff) or ((bytes[at + 1].toInt() and 0xff) shl 8)) else bytes.size - at
                    val end = minOf(at + length, bytes.size)
                    out.write(bytes, at, end - at)
                    at = end
                }
                out.flush()
            } catch (_: IOException) {
                main.post { if (channel === socket) closeChannel(PEER_CLOSED) }
            }
        }
    }

    private fun receive(bytes: ByteArray) {
        hold(bytes)
        while (inboxEnd - inboxStart >= 2) {
            val length = (inbox[inboxStart].toInt() and 0xff) or ((inbox[inboxStart + 1].toInt() and 0xff) shl 8)
            if (inboxEnd - inboxStart < 2 + length) return
            val frameAt = inboxStart
            inboxStart += 2 + length
            if (current == null) continue
            collected.write(inbox, frameAt, 2 + length)
            if (length == 0) finishExchange()
        }
    }

    private fun hold(bytes: ByteArray) {
        if (bytes.isEmpty()) return
        val held = inboxEnd - inboxStart
        if (inboxEnd + bytes.size > inbox.size) {
            val grown = if (held + bytes.size > inbox.size) inbox.copyOf(maxOf(inbox.size * 2, held + bytes.size)) else inbox
            System.arraycopy(inbox, inboxStart, grown, 0, held)
            inbox = grown
            inboxStart = 0
            inboxEnd = held
        }
        System.arraycopy(bytes, 0, inbox, inboxEnd, bytes.size)
        inboxEnd += bytes.size
    }

    private fun finishExchange() {
        currentTimeout?.let(main::removeCallbacks)
        currentTimeout = null
        val exchange = current
        current = null
        exchange?.let { send(it.reply, JSONObject().put("frames", Base64.encodeToString(collected.toByteArray(), Base64.NO_WRAP))) }
        collected.reset()
        context.changed(TOPIC)
        nextExchange()
    }

    private fun failExchanges(why: String) {
        currentTimeout?.let(main::removeCallbacks)
        currentTimeout = null
        current?.reply?.fail(why)
        current = null
        for (exchange in queue) exchange.reply.fail(why)
        queue.clear()
        inboxStart = 0
        inboxEnd = 0
        collected.reset()
    }

    /** End the channel, not the link; exchanges in flight fail with `why`. */
    private fun closeChannel(why: String) {
        failExchanges(why)
        channel?.let { socket ->
            channel = null
            try { socket.close() } catch (_: IOException) {}
            emit(JSONObject().put("closed", channels))
        }
    }

    private val receiver = object : BroadcastReceiver() {
        override fun onReceive(c: Context, intent: Intent) {
            when (intent.action) {
                BluetoothAdapter.ACTION_STATE_CHANGED -> radioChanged()
                BluetoothDevice.ACTION_BOND_STATE_CHANGED -> {
                    val d = if (Build.VERSION.SDK_INT >= 33) intent.getParcelableExtra(BluetoothDevice.EXTRA_DEVICE, BluetoothDevice::class.java)
                    else @Suppress("DEPRECATION") intent.getParcelableExtra<BluetoothDevice>(BluetoothDevice.EXTRA_DEVICE)
                    if (d == null || d.address != device?.address) return
                    bondChanged(
                        intent.getIntExtra(BluetoothDevice.EXTRA_BOND_STATE, BluetoothDevice.BOND_NONE),
                        intent.getIntExtra(BluetoothDevice.EXTRA_PREVIOUS_BOND_STATE, BluetoothDevice.BOND_NONE),
                    )
                }
            }
        }
    }

    /** Coming to the front, the sheet closing and the permission dialog's answer. */
    private val lifecycle = object : Application.ActivityLifecycleCallbacks {
        override fun onActivityStarted(a: Activity) {
            startedActivities.add(System.identityHashCode(a))
            if (front) return
            front = true
            // Unpaired, the data module offers the sheet each time VANA comes to the front.
            if (sheet && offer != Offer.SHOWN) emit(JSONObject().put("foreground", true))
        }

        override fun onActivityStopped(a: Activity) {
            startedActivities.remove(System.identityHashCode(a))
            if (startedActivities.isEmpty() && !a.isChangingConfigurations) front = false
        }

        override fun onActivityResumed(a: Activity) {
            if (offer == Offer.SHOWN) {
                offer = Offer.NONE
                emit(JSONObject().put("sheet", "closed"))
                refreshAccessory()
            }
            if (asking) {
                asking = false
                refused = !permitted()
            } else if (refused && permitted()) {
                refused = false
            }
            radioChanged()
            // A permission a launch could not ask for, with no activity yet, is asked now.
            standBy()
        }

        override fun onActivityCreated(a: Activity, state: Bundle?) {}
        override fun onActivityPaused(a: Activity) {}
        override fun onActivitySaveInstanceState(a: Activity, state: Bundle) {}
        override fun onActivityDestroyed(a: Activity) {}
    }

    /** The address of the bike computer the sheet set up, if one is. */
    private fun associated(): String? {
        val cdm = companionDevices ?: return null
        return try {
            if (Build.VERSION.SDK_INT >= 33) cdm.myAssociations.firstNotNullOfOrNull { it.deviceMacAddress?.toString()?.uppercase() }
            else @Suppress("DEPRECATION") cdm.associations.firstOrNull()?.uppercase()
        } catch (e: RuntimeException) {
            Log.w(TAG, "reading the associations failed: ${e.javaClass.simpleName}")
            null
        }
    }

    private fun refreshAccessory() {
        val now = associated() != null
        if (!now) associatedDevice = null
        if (now == accessory) return
        accessory = now
        emit(JSONObject().put("accessory", now))
        // A central may exist now, or no longer: the data module hears the radio again.
        said = null
        radioChanged()
    }

    private val sheetCallback = object : CompanionDeviceManager.Callback() {
        @Deprecated("Android 13 calls onAssociationPending")
        override fun onDeviceFound(sender: IntentSender) = present(sender)
        override fun onAssociationPending(sender: IntentSender) = present(sender)
        override fun onAssociationCreated(info: AssociationInfo) = associatedWith(info)
        override fun onFailure(error: CharSequence?) = failed(error)
    }

    /** Android's companion sheet: the bike computer's name and Allow, which associates it. */
    private fun offer() {
        val cdm = companionDevices ?: return
        if (offer != Offer.NONE) return
        val filter = BluetoothLeDeviceFilter.Builder()
            .setScanFilter(ScanFilter.Builder().setServiceUuid(ParcelUuid(service)).build())
            .build()
        // The chooser shows at once, with Cancel; a single-device request dims the app unseen while it scans.
        val request = AssociationRequest.Builder().addDeviceFilter(filter).setSingleDevice(false).build()
        offer = Offer.PENDING
        try {
            @Suppress("DEPRECATION")
            cdm.associate(request, sheetCallback, main)
        } catch (e: RuntimeException) {
            Log.w(TAG, "the sheet was refused: ${e.javaClass.simpleName}")
            offer = Offer.NONE
            sheetFailed(0)
        }
    }

    private fun present(sender: IntentSender) {
        if (offer != Offer.PENDING) return
        val activity = context.activity
        if (activity == null) {
            offer = Offer.NONE
            return sheetFailed(1)
        }
        try {
            activity.startIntentSenderForResult(sender, ASK_SHEET, null, 0, 0, 0)
            offer = Offer.SHOWN
            emit(JSONObject().put("sheet", "shown"))
        } catch (_: IntentSender.SendIntentException) {
            offer = Offer.NONE
            sheetFailed(2)
        }
    }

    private fun associatedWith(info: AssociationInfo) {
        if (Build.VERSION.SDK_INT >= 34) info.associatedDevice?.bleDevice?.device?.let { associatedDevice = it }
        direct = true
        refreshAccessory()
    }

    /** Before the sheet shows, no bike computer was found or Android refused; once it shows, its end is a close. */
    private fun failed(error: CharSequence?) {
        if (offer != Offer.PENDING) return
        offer = Offer.NONE
        Log.w(TAG, "the sheet failed: $error")
        sheetFailed(0)
    }

    private fun sheetFailed(code: Int) {
        emit(JSONObject().put("sheet", "failed").put("domain", "CompanionDeviceManager").put("code", code))
    }

    /** Android forgets the association, and the bond with it where it lets an app remove one. */
    private fun remove() {
        val cdm = companionDevices ?: return
        val address = associated()
        val d = associatedDevice ?: address?.let(::remote)
        try {
            if (Build.VERSION.SDK_INT >= 33) cdm.myAssociations.forEach { cdm.disassociate(it.id) }
            else @Suppress("DEPRECATION") cdm.associations.forEach { cdm.disassociate(it) }
        } catch (e: RuntimeException) {
            Log.w(TAG, "removing the association failed: ${e.javaClass.simpleName}")
        }
        if (d != null) {
            try {
                if (d.bondState != BluetoothDevice.BOND_NONE) d.javaClass.getMethod("removeBond").invoke(d)
            } catch (e: Exception) {
                Log.w(TAG, "removing the bond failed: ${e.javaClass.simpleName}")
            }
        }
        associatedDevice = null
        refreshAccessory()
    }
}
