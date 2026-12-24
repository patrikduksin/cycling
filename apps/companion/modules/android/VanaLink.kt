package computer.cycling.vana

/**
 * The Android half of the VANA link. The simulator in
 * tools/simulator/src/android_link.rs runs these steps before an APK is
 * built. The system pairing dialog is the bond; this module does not scan
 * in the background.
 */
object VanaLink {
    const val SERVICE = "56414e41-0001-4c69-6e6b-c606c606c606"
    const val PSM = "56414e41-0002-4c69-6e6b-c606c606c606"
    const val REVISION = "56414e41-0003-4c69-6e6b-c606c606c606"
    const val ACK = "56414e41-0004-4c69-6e6b-c606c606c606"

    /** The orders the shared sync core already sends the iPhone module. */
    val orders = listOf("look", "rest", "offer", "remove", "open", "close", "ack")
}
